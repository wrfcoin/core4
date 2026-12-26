//! Deterministic, fuel-metered WRFCoin Virtual Machine (`wasmi`) prototype.
//!
//! Hybrid execution architecture (Refs #375, #365, #360, #372):
//! - Layer 1 (native Rust `core4`): consensus, BFT, emission, station rewards, PQ crypto.
//! - Layer 2 (`wvm/`, this crate): sandboxed WASM smart contracts with zero floats,
//!   zero SIMD, strict fuel & memory caps, atomic rollback, cross-contract calls with
//!   reentrancy locking (`active_contracts`), and native host calls:
//!   - `wrf::storage_get_i64` / `wrf::storage_put_i64`
//!   - `wrf::read_attested_wind_cm_s` (block-height freshness)
//!   - `wrf::score_crps_i128` (exact Forecast Mining v3 integer CRPS)
//!   - `wrf::verify_pq_sig` (real portable FIPS 204 ML-DSA-65/87 + FIPS 205 SLH-DSA-192s)
//!   - `wrf::charge_pq_verify` (fuel-cost helper)
//!   - `wrf::transfer_escrow`
//!   - `wrf::call_contract` (nested call with `MAX_CALL_DEPTH` & `active_contracts` lock)
//! - Layer 3 (optional future `revm` L2): external Solidity liquidity bridged via
//!   `OracleExportBundle` proofs (#363).

use std::collections::{BTreeMap, BTreeSet};

use libcrux_ml_dsa::{ml_dsa_65, ml_dsa_87};
use slh_dsa::{Sha2_192s, Signature as SlhSig, VerifyingKey as SlhVk, signature::Verifier};
use wasmi::{Caller, Config, Engine, Error, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

pub const MAX_MEMORY_BYTES: usize = 16 * 1024 * 1024; // 16 MiB
pub const MAX_CALL_DEPTH: usize = 16;
pub const MAX_GUEST_MSG_BYTES: usize = 64 * 1024; // 64 KiB
pub const MAX_REGISTRY_MODULES: usize = 16;
pub const MAX_MODULE_BYTES: usize = 256 * 1024; // 256 KiB

pub const WRFCOIN_MLDSA_CONTEXT: &[u8] = b"wrfcoin.mldsa.v1";
pub const WRFCOIN_SLHDSA_CONTEXT: &[u8] = b"wrfcoin.slhdsa.v1|";

pub const SUITE_MLDSA65: i32 = 0x12;
pub const SUITE_MLDSA87: i32 = 0x13;
// Experimental pure FIPS 205 SLH-DSA-SHA2-192s tag — DISTINCT from canonical core
// hybrid tag 0x14 (HybridEd25519SlhDsa192s, 80 B pk / 16,288 B sig).
pub const SUITE_SLHDSA192S: i32 = 0xF4;

pub const FUEL_STORAGE_GET: u64 = 20;
pub const FUEL_STORAGE_PUT: u64 = 50;
pub const FUEL_GET_HEIGHT: u64 = 5;
pub const FUEL_READ_OBS: u64 = 100;
pub const FUEL_SCORE_CRPS: u64 = 40;
pub const FUEL_TRANSFER_ESCROW: u64 = 80;
pub const FUEL_CALL_CONTRACT_BASE: u64 = 100;
// Aligned with native verify-cost units (provisional pending benchmark calibration).
pub const FUEL_PQ_MLDSA65: u64 = 600;
pub const FUEL_PQ_MLDSA87: u64 = 900;
pub const FUEL_PQ_SLHDSA192S: u64 = 20_100;

/// One consensus-attested weather observation readable by contracts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttestedObs {
    pub station_id: i64,
    pub height: u64,
    pub wind_cm_s: i64,
    pub temp_c_x100: i64,
}

/// Deterministic contract-visible chain state. Uses `BTreeMap`/`BTreeSet` for
/// canonical iteration order across platforms.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChainWorld {
    pub height: u64,
    pub balances: BTreeMap<i64, i64>,
    pub storage: BTreeMap<(i64, i64), i64>,
    pub observations: BTreeMap<i64, AttestedObs>,
}

/// Per-execution store context holding the mutable world, deployed modules for
/// cross-contract calls, reentrancy lock set, call depth, and memory limiter.
pub struct HostContext {
    pub world: ChainWorld,
    pub engine: Engine,
    pub modules: BTreeMap<i64, Module>,
    pub contract_id: i64,
    pub active_contracts: BTreeSet<i64>,
    pub call_depth: usize,
    pub limits: StoreLimits,
}

/// Execution outcome returned by [`WvmEngine::execute_call`].
#[derive(Debug, PartialEq, Eq)]
pub struct CallOutcome {
    pub succeeded: bool,
    pub return_value: Option<i64>,
    pub fuel_used: u64,
    pub error: Option<String>,
}

/// Pure post-quantum suite fuel price table shared by `charge_pq_verify` and
/// `verify_pq_sig`. Native hybrid tags (`0x10`, `0x11`, `0x14`) are excluded so
/// neither import advertises or prices a hybrid suite as pure WVM verification.
fn pure_pq_verify_cost(suite_tag: i32) -> Option<u64> {
    match suite_tag {
        SUITE_MLDSA65 => Some(FUEL_PQ_MLDSA65),
        SUITE_MLDSA87 => Some(FUEL_PQ_MLDSA87),
        SUITE_SLHDSA192S => Some(FUEL_PQ_SLHDSA192S),
        _ => None,
    }
}

/// Verify a real portable PURE post-quantum signature: FIPS 204 ML-DSA-65 (`0x12`),
/// ML-DSA-87 (`0x13`), or experimental pure FIPS 205 SLH-DSA-SHA2-192s (`0xF4`).
/// Hybrid tags (`0x10`, `0x11`, `0x14`) are explicitly REJECTED here because both
/// classical and PQ halves must verify together — never accept a PQ-only check under a hybrid tag.
pub fn verify_pq_signature(
    suite_tag: i32,
    pk: &[u8],
    msg: &[u8],
    sig: &[u8],
) -> Result<bool, &'static str> {
    match suite_tag {
        SUITE_MLDSA65 => {
            let pk_arr: [u8; 1_952] = pk.try_into().map_err(|_| "invalid ML-DSA-65 pubkey len")?;
            let sig_arr: [u8; 3_309] = sig.try_into().map_err(|_| "invalid ML-DSA-65 sig len")?;
            let vk = ml_dsa_65::MLDSA65VerificationKey::new(pk_arr);
            let s = ml_dsa_65::MLDSA65Signature::new(sig_arr);
            Ok(ml_dsa_65::portable::verify(&vk, msg, WRFCOIN_MLDSA_CONTEXT, &s).is_ok())
        }
        SUITE_MLDSA87 => {
            let pk_arr: [u8; 2_592] = pk.try_into().map_err(|_| "invalid ML-DSA-87 pubkey len")?;
            let sig_arr: [u8; 4_627] = sig.try_into().map_err(|_| "invalid ML-DSA-87 sig len")?;
            let vk = ml_dsa_87::MLDSA87VerificationKey::new(pk_arr);
            let s = ml_dsa_87::MLDSA87Signature::new(sig_arr);
            Ok(ml_dsa_87::portable::verify(&vk, msg, WRFCOIN_MLDSA_CONTEXT, &s).is_ok())
        }
        SUITE_SLHDSA192S => {
            let pk_arr: [u8; 48] = pk.try_into().map_err(|_| "invalid SLH-DSA-192s pubkey len")?;
            let sig_arr: [u8; 16_224] = sig.try_into().map_err(|_| "invalid SLH-DSA-192s sig len")?;
            let vk = SlhVk::<Sha2_192s>::try_from(pk_arr.as_slice())
                .map_err(|_| "malformed SLH-DSA-192s pubkey")?;
            let s = SlhSig::<Sha2_192s>::try_from(sig_arr.as_slice())
                .map_err(|_| "malformed SLH-DSA-192s sig")?;
            let mut framed = Vec::with_capacity(WRFCOIN_SLHDSA_CONTEXT.len() + msg.len());
            framed.extend_from_slice(WRFCOIN_SLHDSA_CONTEXT);
            framed.extend_from_slice(msg);
            Ok(vk.verify(&framed, &s).is_ok())
        }
        0x10 | 0x11 | 0x14 => Err("hybrid suite tags require dual verification (not pure-PQ verify_pq_sig)"),
        _ => Err("unsupported or classical suite tag"),
    }
}

fn read_guest_bytes(
    caller: &Caller<'_, HostContext>,
    ptr: i32,
    len: i32,
    max_len: usize,
) -> Result<Vec<u8>, Error> {
    if ptr < 0 || len < 0 {
        return Err(Error::new("negative guest memory pointer or length"));
    }
    let start = ptr as usize;
    let size = len as usize;
    if size > max_len {
        return Err(Error::new("guest slice exceeds maximum allowed size"));
    }
    let end = start
        .checked_add(size)
        .ok_or_else(|| Error::new("guest slice bounds overflow"))?;
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| Error::new("guest module must export linear memory named 'memory'"))?;
    let data = mem.data(caller);
    let slice = data
        .get(start..end)
        .ok_or_else(|| Error::new("guest slice out of bounds"))?;
    Ok(slice.to_vec())
}

/// Hardened deterministic `wasmi` engine configured for consensus execution.
pub struct WvmEngine {
    engine: Engine,
}

impl Default for WvmEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl WvmEngine {
    pub fn new() -> Self {
        let mut config = Config::default();
        config.consume_fuel(true);
        config.floats(false);
        config.wasm_multi_memory(false);
        Self {
            engine: Engine::new(&config),
        }
    }

    pub fn compile(&self, wasm_bytes: &[u8]) -> Result<Module, Error> {
        Module::new(&self.engine, wasm_bytes)
    }

    /// Execute `export_name()` inside `wasm_bytes` atomically against `world`.
    pub fn execute_call(
        &self,
        world: &mut ChainWorld,
        contract_id: i64,
        wasm_bytes: &[u8],
        export_name: &str,
        fuel_limit: u64,
    ) -> CallOutcome {
        self.execute_call_with_registry(
            world,
            &BTreeMap::new(),
            contract_id,
            wasm_bytes,
            export_name,
            fuel_limit,
        )
    }

    /// Execute `export_name()` with a registry of deployed contract modules
    /// available to `wrf::call_contract`. Enforces `MAX_CALL_DEPTH`, the
    /// `active_contracts` reentrancy lock, fuel forwarding, and atomic rollback.
    pub fn execute_call_with_registry(
        &self,
        world: &mut ChainWorld,
        registry: &BTreeMap<i64, Vec<u8>>,
        contract_id: i64,
        wasm_bytes: &[u8],
        export_name: &str,
        fuel_limit: u64,
    ) -> CallOutcome {
        if registry.len() > MAX_REGISTRY_MODULES {
            return CallOutcome {
                succeeded: false,
                return_value: None,
                fuel_used: 0,
                error: Some("registry exceeds MAX_REGISTRY_MODULES".into()),
            };
        }
        if wasm_bytes.len() > MAX_MODULE_BYTES {
            return CallOutcome {
                succeeded: false,
                return_value: None,
                fuel_used: 0,
                error: Some("module exceeds MAX_MODULE_BYTES".into()),
            };
        }
        let mut remaining_fuel = fuel_limit;
        let mut compiled = BTreeMap::new();
        for (id, bytes) in registry {
            if bytes.len() > MAX_MODULE_BYTES {
                return CallOutcome {
                    succeeded: false,
                    return_value: None,
                    fuel_used: fuel_limit.saturating_sub(remaining_fuel),
                    error: Some(format!("registry module {id} exceeds MAX_MODULE_BYTES")),
                };
            }
            let compile_cost = (bytes.len() as u64).max(1);
            remaining_fuel = match remaining_fuel.checked_sub(compile_cost) {
                Some(f) => f,
                None => {
                    return CallOutcome {
                        succeeded: false,
                        return_value: None,
                        fuel_used: fuel_limit,
                        error: Some("out of fuel compiling registry module".into()),
                    };
                }
            };
            match self.compile(bytes) {
                Ok(m) => {
                    compiled.insert(*id, m);
                }
                Err(e) => {
                    return CallOutcome {
                        succeeded: false,
                        return_value: None,
                        fuel_used: fuel_limit.saturating_sub(remaining_fuel),
                        error: Some(format!("registry module {id} invalid: {e}")),
                    };
                }
            }
        }
        // Charge root-module compilation BEFORE validating/compiling it.
        let root_compile_cost = (wasm_bytes.len() as u64).max(1);
        remaining_fuel = match remaining_fuel.checked_sub(root_compile_cost) {
            Some(f) => f,
            None => {
                return CallOutcome {
                    succeeded: false,
                    return_value: None,
                    fuel_used: fuel_limit,
                    error: Some("out of fuel compiling root module".into()),
                };
            }
        };
        let module = match self.compile(wasm_bytes) {
            Ok(m) => m,
            Err(e) => {
                return CallOutcome {
                    succeeded: false,
                    return_value: None,
                    fuel_used: fuel_limit.saturating_sub(remaining_fuel),
                    error: Some(format!("module validation failed: {e}")),
                };
            }
        };
        compiled.entry(contract_id).or_insert_with(|| module.clone());
        // Meter proportional whole-world snapshot cloning BEFORE cloning state.
        let world_entries = (world.balances.len() + world.storage.len() + world.observations.len()) as u64;
        let clone_cost = world_entries.max(1);
        remaining_fuel = match remaining_fuel.checked_sub(clone_cost) {
            Some(f) => f,
            None => {
                return CallOutcome {
                    succeeded: false,
                    return_value: None,
                    fuel_used: fuel_limit,
                    error: Some("out of fuel snapshotting world state".into()),
                };
            }
        };
        let compile_fuel_used = fuel_limit.saturating_sub(remaining_fuel);

        let snapshot_balances = world.balances.clone();
        let snapshot_storage = world.storage.clone();
        let mut active = BTreeSet::new();
        active.insert(contract_id);

        let result = Self::run_module_nested(
            &self.engine,
            world.clone(),
            compiled,
            contract_id,
            &module,
            export_name,
            remaining_fuel,
            active,
            1,
        );

        match result {
            Ok((val, updated_world, exec_fuel_used)) => {
                *world = updated_world;
                CallOutcome {
                    succeeded: true,
                    return_value: Some(val),
                    fuel_used: compile_fuel_used.saturating_add(exec_fuel_used),
                    error: None,
                }
            }
            Err((err, exec_fuel_used)) => {
                world.balances = snapshot_balances;
                world.storage = snapshot_storage;
                CallOutcome {
                    succeeded: false,
                    return_value: None,
                    fuel_used: compile_fuel_used.saturating_add(exec_fuel_used),
                    error: Some(err.to_string()),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_module_nested(
        engine: &Engine,
        world: ChainWorld,
        modules: BTreeMap<i64, Module>,
        contract_id: i64,
        module: &Module,
        export_name: &str,
        fuel_limit: u64,
        active_contracts: BTreeSet<i64>,
        call_depth: usize,
    ) -> Result<(i64, ChainWorld, u64), (Error, u64)> {
        let limits = StoreLimitsBuilder::new()
            .memory_size(MAX_MEMORY_BYTES)
            .instances(1)
            .tables(2)
            .table_elements(1_024)
            .build();
        let ctx = HostContext {
            world,
            engine: engine.clone(),
            modules,
            contract_id,
            active_contracts,
            call_depth,
            limits,
        };
        let mut store = Store::new(engine, ctx);
        store.limiter(|c| &mut c.limits);
        if let Err(e) = store.set_fuel(fuel_limit) {
            return Err((e, 0));
        }
        let mut linker = Linker::<HostContext>::new(engine);
        Self::register_host_functions(&mut linker);

        let call_res: Result<i64, Error> = (|| {
            let instance = linker.instantiate_and_start(&mut store, module)?;
            let func = instance.get_typed_func::<(), i64>(&store, export_name)?;
            func.call(&mut store, ())
        })();

        let fuel_remaining = store.get_fuel().unwrap_or(0);
        let fuel_used = fuel_limit.saturating_sub(fuel_remaining);
        match call_res {
            Ok(val) => Ok((val, store.into_data().world, fuel_used)),
            Err(e) => Err((e, fuel_used)),
        }
    }

    fn charge_host_fuel(caller: &mut Caller<'_, HostContext>, cost: u64) -> Result<(), Error> {
        let remaining = caller.get_fuel()?;
        let next = remaining
            .checked_sub(cost)
            .ok_or_else(|| Error::new(format!("out of fuel (need {cost}, have {remaining})")))?;
        caller.set_fuel(next)?;
        Ok(())
    }

    fn register_host_functions(linker: &mut Linker<HostContext>) {
        linker
            .func_wrap("wrf", "storage_get_i64", |mut caller: Caller<'_, HostContext>, key: i64| -> Result<i64, Error> {
                Self::charge_host_fuel(&mut caller, FUEL_STORAGE_GET)?;
                let cid = caller.data().contract_id;
                Ok(*caller.data().world.storage.get(&(cid, key)).unwrap_or(&0))
            })
            .expect("register storage_get_i64");

        linker
            .func_wrap("wrf", "storage_put_i64", |mut caller: Caller<'_, HostContext>, key: i64, val: i64| -> Result<i32, Error> {
                Self::charge_host_fuel(&mut caller, FUEL_STORAGE_PUT)?;
                let cid = caller.data().contract_id;
                caller.data_mut().world.storage.insert((cid, key), val);
                Ok(1)
            })
            .expect("register storage_put_i64");

        linker
            .func_wrap("wrf", "get_block_height", |mut caller: Caller<'_, HostContext>| -> Result<i64, Error> {
                Self::charge_host_fuel(&mut caller, FUEL_GET_HEIGHT)?;
                i64::try_from(caller.data().world.height).map_err(|_| Error::new("height overflow"))
            })
            .expect("register get_block_height");

        linker
            .func_wrap(
                "wrf",
                "read_attested_temp_c_x100",
                |mut caller: Caller<'_, HostContext>, station_id: i64, max_age_blocks: i64| -> Result<i64, Error> {
                    Self::charge_host_fuel(&mut caller, FUEL_READ_OBS)?;
                    if max_age_blocks < 0 {
                        return Err(Error::new("negative max_age_blocks"));
                    }
                    let world = &caller.data().world;
                    let obs = world
                        .observations
                        .get(&station_id)
                        .ok_or_else(|| Error::new("missing attested observation"))?;
                    if obs.height > world.height {
                        return Err(Error::new("future attested observation rejected"));
                    }
                    if world.height.saturating_sub(obs.height) > max_age_blocks as u64 {
                        return Err(Error::new("stale attested observation"));
                    }
                    Ok(obs.temp_c_x100)
                },
            )
            .expect("register read_attested_temp_c_x100");

        linker
            .func_wrap(
                "wrf",
                "read_attested_temp_at_height_c_x100",
                |mut caller: Caller<'_, HostContext>, station_id: i64, target_height: i64| -> Result<i64, Error> {
                    Self::charge_host_fuel(&mut caller, FUEL_READ_OBS)?;
                    if target_height < 0 {
                        return Err(Error::new("negative target_height"));
                    }
                    let world = &caller.data().world;
                    let obs = world
                        .observations
                        .get(&station_id)
                        .ok_or_else(|| Error::new("missing attested observation"))?;
                    if obs.station_id != station_id {
                        return Err(Error::new("observation station mismatch"));
                    }
                    if obs.height > world.height {
                        return Err(Error::new("future attested observation rejected"));
                    }
                    if obs.height != target_height as u64 {
                        return Err(Error::new("observation height mismatch"));
                    }
                    Ok(obs.temp_c_x100)
                },
            )
            .expect("register read_attested_temp_at_height_c_x100");

        // Multi-station median quorum read: requires >= 3 stations, charges fuel per station,
        // checks block-height freshness on every single station, returns exact deterministic median.
        linker
            .func_wrap(
                "wrf",
                "read_attested_median_wind_cm_s",
                |mut caller: Caller<'_, HostContext>, ids_ptr: i32, count: i32, max_age_blocks: i64| -> Result<i64, Error> {
                    if !(3..=32).contains(&count) {
                        return Err(Error::new("median quorum requires 3..=32 stations"));
                    }
                    if max_age_blocks < 0 {
                        return Err(Error::new("negative max_age_blocks"));
                    }
                    let cost = FUEL_READ_OBS
                        .checked_mul(count as u64)
                        .ok_or_else(|| Error::new("fuel overflow"))?;
                    Self::charge_host_fuel(&mut caller, cost)?;
                    let byte_len = count
                        .checked_mul(8)
                        .ok_or_else(|| Error::new("station id slice overflow"))?;
                    let raw = read_guest_bytes(&caller, ids_ptr, byte_len, 32 * 8)?;
                    let world = &caller.data().world;
                    let mut values = Vec::with_capacity(count as usize);
                    let mut seen = BTreeSet::new();
                    for chunk in raw.chunks_exact(8) {
                        let sid = i64::from_le_bytes(chunk.try_into().expect("8 bytes"));
                        if !seen.insert(sid) {
                            return Err(Error::new("duplicate station id in quorum read"));
                        }
                        let obs = world
                            .observations
                            .get(&sid)
                            .ok_or_else(|| Error::new("missing attested observation in quorum"))?;
                        if obs.height > world.height {
                            return Err(Error::new("future attested observation in quorum"));
                        }
                        if world.height.saturating_sub(obs.height) > max_age_blocks as u64 {
                            return Err(Error::new("stale attested observation in quorum"));
                        }
                        values.push(obs.wind_cm_s);
                    }
                    values.sort_unstable();
                    Ok(values[values.len() / 2])
                },
            )
            .expect("register read_attested_median_wind_cm_s");

        linker
            .func_wrap(
                "wrf",
                "read_attested_wind_cm_s",
                |mut caller: Caller<'_, HostContext>, station_id: i64, max_age_blocks: i64| -> Result<i64, Error> {
                    Self::charge_host_fuel(&mut caller, FUEL_READ_OBS)?;
                    if max_age_blocks < 0 {
                        return Err(Error::new("negative max_age_blocks"));
                    }
                    let world = &caller.data().world;
                    let obs = world
                        .observations
                        .get(&station_id)
                        .ok_or_else(|| Error::new("missing attested observation"))?;
                    if obs.height > world.height {
                        return Err(Error::new("future attested observation rejected"));
                    }
                    if world.height.saturating_sub(obs.height) > max_age_blocks as u64 {
                        return Err(Error::new("stale attested observation"));
                    }
                    Ok(obs.wind_cm_s)
                },
            )
            .expect("register read_attested_wind_cm_s");

        linker
            .func_wrap(
                "wrf",
                "read_attested_wind_at_height_cm_s",
                |mut caller: Caller<'_, HostContext>, station_id: i64, target_height: i64| -> Result<i64, Error> {
                    Self::charge_host_fuel(&mut caller, FUEL_READ_OBS)?;
                    if target_height < 0 {
                        return Err(Error::new("negative target_height"));
                    }
                    let world = &caller.data().world;
                    let obs = world
                        .observations
                        .get(&station_id)
                        .ok_or_else(|| Error::new("missing attested observation"))?;
                    if obs.station_id != station_id {
                        return Err(Error::new("observation station mismatch"));
                    }
                    if obs.height > world.height {
                        return Err(Error::new("future attested observation rejected"));
                    }
                    if obs.height != target_height as u64 {
                        return Err(Error::new("observation height mismatch"));
                    }
                    Ok(obs.wind_cm_s)
                },
            )
            .expect("register read_attested_wind_at_height_cm_s");

        linker
            .func_wrap(
                "wrf",
                "score_crps_i128",
                |mut caller: Caller<'_, HostContext>, obs: i64, p10: i64, p50: i64, p90: i64| -> Result<i64, Error> {
                    Self::charge_host_fuel(&mut caller, FUEL_SCORE_CRPS)?;
                    if !(p10 <= p50 && p50 <= p90) {
                        return Err(Error::new("quantile ordering violated"));
                    }
                    let pinball = |q: i64, tau: i128| -> i128 {
                        let d = (obs as i128) - (q as i128);
                        if d >= 0 { d * tau } else { -d * (10_000 - tau) }
                    };
                    let crps = (pinball(p10, 1_000) + pinball(p50, 5_000) + pinball(p90, 9_000)) / 3;
                    i64::try_from(crps).map_err(|_| Error::new("crps overflow"))
                },
            )
            .expect("register score_crps_i128");

        linker
            .func_wrap("wrf", "charge_pq_verify", |mut caller: Caller<'_, HostContext>, suite_tag: i32| -> Result<i32, Error> {
                let cost = pure_pq_verify_cost(suite_tag)
                    .ok_or_else(|| Error::new("unsupported, classical, or hybrid suite tag"))?;
                Self::charge_host_fuel(&mut caller, cost)?;
                Ok(cost as i32)
            })
            .expect("register charge_pq_verify");

        // Real FIPS 204 / FIPS 205 signature verification reading guest memory slices.
        // Returns 1 if valid, 0 if invalid; traps on bad suite, OOB memory, or OOF.
        linker
            .func_wrap(
                "wrf",
                "verify_pq_sig",
                |mut caller: Caller<'_, HostContext>,
                 suite_tag: i32,
                 pk_ptr: i32,
                 pk_len: i32,
                 msg_ptr: i32,
                 msg_len: i32,
                 sig_ptr: i32,
                 sig_len: i32|
                 -> Result<i32, Error> {
                    let cost = pure_pq_verify_cost(suite_tag)
                        .ok_or_else(|| Error::new("unsupported, classical, or hybrid suite tag"))?;
                    // Charge BEFORE reading/verifying so malformed inputs still cost fuel.
                    Self::charge_host_fuel(&mut caller, cost)?;
                    let pk = read_guest_bytes(&caller, pk_ptr, pk_len, 4_096)?;
                    let msg = read_guest_bytes(&caller, msg_ptr, msg_len, MAX_GUEST_MSG_BYTES)?;
                    let sig = read_guest_bytes(&caller, sig_ptr, sig_len, 20_000)?;
                    match verify_pq_signature(suite_tag, &pk, &msg, &sig) {
                        Ok(true) => Ok(1),
                        Ok(false) => Ok(0),
                        Err(reason) => Err(Error::new(reason)),
                    }
                },
            )
            .expect("register verify_pq_sig");

        linker
            .func_wrap(
                "wrf",
                "transfer_escrow",
                |mut caller: Caller<'_, HostContext>, to_id: i64, amount: i64| -> Result<i32, Error> {
                    Self::charge_host_fuel(&mut caller, FUEL_TRANSFER_ESCROW)?;
                    if amount <= 0 {
                        return Err(Error::new("transfer amount must be positive"));
                    }
                    let cid = caller.data().contract_id;
                    if cid == to_id {
                        return Err(Error::new("self-transfer not allowed"));
                    }
                    let bal = *caller.data().world.balances.get(&cid).unwrap_or(&0);
                    if bal < amount {
                        return Err(Error::new("insufficient contract escrow"));
                    }
                    let to_bal = *caller.data().world.balances.get(&to_id).unwrap_or(&0);
                    let next_to = to_bal
                        .checked_add(amount)
                        .ok_or_else(|| Error::new("balance overflow"))?;
                    caller.data_mut().world.balances.insert(cid, bal - amount);
                    caller.data_mut().world.balances.insert(to_id, next_to);
                    Ok(1)
                },
            )
            .expect("register transfer_escrow");

        // Cross-contract call with MAX_CALL_DEPTH + active_contracts reentrancy lock.
        linker
            .func_wrap(
                "wrf",
                "call_contract",
                |mut caller: Caller<'_, HostContext>,
                 target_id: i64,
                 export_ptr: i32,
                 export_len: i32,
                 fuel_cap: i64|
                 -> Result<i64, Error> {
                    Self::charge_host_fuel(&mut caller, FUEL_CALL_CONTRACT_BASE)?;
                    if fuel_cap <= 0 {
                        return Err(Error::new("fuel_cap must be positive"));
                    }
                    let export_bytes = read_guest_bytes(&caller, export_ptr, export_len, 128)?;
                    let export_name = std::str::from_utf8(&export_bytes)
                        .map_err(|_| Error::new("export name must be valid UTF-8"))?
                        .to_string();

                    let next_depth = caller.data().call_depth + 1;
                    if next_depth > MAX_CALL_DEPTH {
                        return Err(Error::new("max call depth exceeded"));
                    }
                    if caller.data().active_contracts.contains(&target_id) {
                        return Err(Error::new(format!("reentrancy blocked on contract {target_id}")));
                    }
                    let target_module = caller
                        .data()
                        .modules
                        .get(&target_id)
                        .cloned()
                        .ok_or_else(|| Error::new(format!("unknown target contract {target_id}")))?;

                    // Charge proportional world-clone fuel BEFORE cloning child world state
                    // so repeated nested calls cannot clone large state for a flat fee.
                    let child_clone_cost = {
                        let w = &caller.data().world;
                        ((w.balances.len() + w.storage.len() + w.observations.len()) as u64).max(1)
                    };
                    Self::charge_host_fuel(&mut caller, child_clone_cost)?;

                    let available = caller.get_fuel()?;
                    let sub_fuel = available.min(fuel_cap as u64);
                    let mut sub_active = caller.data().active_contracts.clone();
                    sub_active.insert(target_id);
                    let engine = caller.data().engine.clone();
                    let modules = caller.data().modules.clone();
                    let sub_world = caller.data().world.clone();

                    match Self::run_module_nested(
                        &engine,
                        sub_world,
                        modules,
                        target_id,
                        &target_module,
                        &export_name,
                        sub_fuel,
                        sub_active,
                        next_depth,
                    ) {
                        Ok((val, updated_world, used)) => {
                            caller.set_fuel(available.saturating_sub(used))?;
                            caller.data_mut().world = updated_world;
                            Ok(val)
                        }
                        Err((e, used)) => {
                            let _ = caller.set_fuel(available.saturating_sub(used));
                            Err(e)
                        }
                    }
                },
            )
            .expect("register call_contract");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand_core::RngCore;
    use slh_dsa::{SigningKey as SlhSk, signature::{Keypair as SlhKeypair, Signer as SlhSigner}};

    const WIND_POLICY_WAT: &str = r#"
        (module
            (import "wrf" "storage_get_i64" (func $sget (param i64) (result i64)))
            (import "wrf" "storage_put_i64" (func $sput (param i64 i64) (result i32)))
            (import "wrf" "read_attested_wind_cm_s" (func $obs (param i64 i64) (result i64)))
            (import "wrf" "transfer_escrow" (func $xfer (param i64 i64) (result i32)))
            (func (export "settle") (result i64)
                (if (i64.eq (call $sget (i64.const 1)) (i64.const 1))
                    (then (return (i64.const 2)))
                )
                (if (i64.lt_s (call $obs (i64.const 101) (i64.const 10)) (i64.const 2500))
                    (then (return (i64.const 0)))
                )
                (drop (call $sput (i64.const 1) (i64.const 1)))
                (drop (call $xfer (i64.const 2) (i64.const 5000)))
                (i64.const 1)
            )
        )
    "#;

    fn sample_world() -> ChainWorld {
        let mut world = ChainWorld {
            height: 500,
            ..Default::default()
        };
        world.balances.insert(1, 10_000);
        world.balances.insert(2, 0);
        world.observations.insert(
            101,
            AttestedObs {
                station_id: 101,
                height: 495,
                wind_cm_s: 2_600,
                temp_c_x100: 1_900,
            },
        );
        world
    }

    #[test]
    fn parametric_wind_policy_executes_in_wasmi_and_pays_once() {
        let vm = WvmEngine::new();
        let mut world = sample_world();
        let out1 = vm.execute_call(&mut world, 1, WIND_POLICY_WAT.as_bytes(), "settle", 5_000);
        assert!(out1.succeeded, "{:?}", out1.error);
        assert_eq!(out1.return_value, Some(1));
        assert_eq!(world.balances.get(&2), Some(&5_000));
        let out2 = vm.execute_call(&mut world, 1, WIND_POLICY_WAT.as_bytes(), "settle", 5_000);
        assert!(out2.succeeded);
        assert_eq!(out2.return_value, Some(2));
        assert_eq!(world.balances.get(&2), Some(&5_000));
    }

    #[test]
    fn out_of_fuel_rolls_back_storage_and_escrow_atomically() {
        let vm = WvmEngine::new();
        let mut world = sample_world();
        // `wasmi` charges 343 fuel to enter `settle()`, plus host calls:
        // storage_get (20) + read_attested_obs (100) + storage_put (50) = 170
        // => 540 executes storage_put MUTATION and leaves < 80 for transfer_escrow!
        let compile_cost = WIND_POLICY_WAT.len() as u64;
        let out = vm.execute_call(&mut world, 1, WIND_POLICY_WAT.as_bytes(), "settle", compile_cost + 540);
        assert!(!out.succeeded);
        let err = out.error.unwrap_or_default();
        assert!(err.contains("out of fuel (need 80,"), "expected trap inside transfer_escrow after storage_put, got: {err}");
        assert!(out.fuel_used > compile_cost, "expected execution past compile stage (used={})", out.fuel_used);
        assert_eq!(world.storage.get(&(1, 1)), None);
        assert_eq!(world.balances.get(&1), Some(&10_000));
        assert_eq!(world.balances.get(&2), Some(&0));
    }

    #[test]
    fn stale_observation_traps_and_rejects_floats() {
        let vm = WvmEngine::new();
        let mut world = sample_world();
        world.height = 600;
        let out = vm.execute_call(&mut world, 1, WIND_POLICY_WAT.as_bytes(), "settle", 5_000);
        assert!(!out.succeeded);
        let float_wat = r#"(module (func (export "bad") (result i64) (i64.trunc_f64_s (f64.const 1.5))))"#;
        let bad = vm.execute_call(&mut world, 1, float_wat.as_bytes(), "bad", 1_000);
        assert!(!bad.succeeded);
    }

    #[test]
    fn real_pq_verify_host_call_mldsa65_mldsa87_and_slhdsa192s() {
        let wat = r#"
            (module
                (import "wrf" "verify_pq_sig" (func $vpq (param i32 i32 i32 i32 i32 i32 i32) (result i32)))
                (memory (export "memory") 2)
                (global $suite (export "suite") (mut i32) (i32.const 0))
                (global $pk_len (export "pk_len") (mut i32) (i32.const 0))
                (global $msg_len (export "msg_len") (mut i32) (i32.const 0))
                (global $sig_len (export "sig_len") (mut i32) (i32.const 0))
                (func (export "check") (result i64)
                    (i64.extend_i32_s (call $vpq
                        (global.get $suite)
                        (i32.const 0) (global.get $pk_len)
                        (i32.const 4096) (global.get $msg_len)
                        (i32.const 8192) (global.get $sig_len)
                    ))
                )
            )
        "#;
        let vm = WvmEngine::new();
        let engine = &vm.engine;
        let module = vm.compile(wat.as_bytes()).unwrap();
        let msg = b"wrfcoin-wvm-real-pq-test";

        // 1. Real ML-DSA-65 (0x12)
        let mut seed65 = [0u8; 32];
        rand_core::OsRng.fill_bytes(&mut seed65);
        let kp65 = ml_dsa_65::portable::generate_key_pair(seed65);
        let sig65 = ml_dsa_65::portable::sign(&kp65.signing_key, msg, WRFCOIN_MLDSA_CONTEXT, [0u8; 32]).unwrap();
        assert_eq!(run_pq_guest(engine, &module, SUITE_MLDSA65, kp65.verification_key.as_slice(), msg, sig65.as_slice()), Ok(1));
        assert_eq!(run_pq_guest(engine, &module, SUITE_MLDSA65, kp65.verification_key.as_slice(), b"tampered", sig65.as_slice()), Ok(0));

        // 2. Real ML-DSA-87 (0x13)
        let mut seed87 = [0u8; 32];
        rand_core::OsRng.fill_bytes(&mut seed87);
        let kp87 = ml_dsa_87::portable::generate_key_pair(seed87);
        let sig87 = ml_dsa_87::portable::sign(&kp87.signing_key, msg, WRFCOIN_MLDSA_CONTEXT, [0u8; 32]).unwrap();
        assert_eq!(run_pq_guest(engine, &module, SUITE_MLDSA87, kp87.verification_key.as_slice(), msg, sig87.as_slice()), Ok(1));

        // 3. Real pure SLH-DSA-SHA2-192s (experimental pure tag 0xF4, distinct from hybrid 0x14)
        let mut s1 = [0u8; 24];
        let mut s2 = [0u8; 24];
        let mut s3 = [0u8; 24];
        rand_core::OsRng.fill_bytes(&mut s1);
        rand_core::OsRng.fill_bytes(&mut s2);
        rand_core::OsRng.fill_bytes(&mut s3);
        let sk_slh = SlhSk::<Sha2_192s>::slh_keygen_internal(&s1, &s2, &s3);
        let mut framed = Vec::from(WRFCOIN_SLHDSA_CONTEXT);
        framed.extend_from_slice(msg);
        let sig_slh = sk_slh.sign(&framed);
        let public_slh = sk_slh.verifying_key().to_bytes();
        assert_eq!(
            run_pq_guest(engine, &module, SUITE_SLHDSA192S, public_slh.as_slice(), msg, sig_slh.to_bytes().as_slice()),
            Ok(1)
        );
    }

    fn run_pq_guest(
        engine: &Engine,
        module: &Module,
        suite: i32,
        pk: &[u8],
        msg: &[u8],
        sig: &[u8],
    ) -> Result<i64, String> {
        let mut active = BTreeSet::new();
        active.insert(1);
        let ctx = HostContext {
            world: sample_world(),
            engine: engine.clone(),
            modules: BTreeMap::new(),
            contract_id: 1,
            active_contracts: active,
            call_depth: 1,
            limits: StoreLimitsBuilder::new().memory_size(MAX_MEMORY_BYTES).build(),
        };
        let mut store = Store::new(engine, ctx);
        store.limiter(|c| &mut c.limits);
        store.set_fuel(30_000).unwrap();
        let mut linker = Linker::<HostContext>::new(engine);
        WvmEngine::register_host_functions(&mut linker);
        let inst = linker.instantiate_and_start(&mut store, module).unwrap();
        let mem = inst.get_memory(&store, "memory").unwrap();
        mem.write(&mut store, 0, pk).unwrap();
        mem.write(&mut store, 4096, msg).unwrap();
        mem.write(&mut store, 8192, sig).unwrap();
        inst.get_global(&store, "suite").unwrap().set(&mut store, wasmi::Val::I32(suite)).unwrap();
        inst.get_global(&store, "pk_len").unwrap().set(&mut store, wasmi::Val::I32(pk.len() as i32)).unwrap();
        inst.get_global(&store, "msg_len").unwrap().set(&mut store, wasmi::Val::I32(msg.len() as i32)).unwrap();
        inst.get_global(&store, "sig_len").unwrap().set(&mut store, wasmi::Val::I32(sig.len() as i32)).unwrap();
        inst.get_typed_func::<(), i64>(&store, "check")
            .unwrap()
            .call(&mut store, ())
            .map_err(|e| e.to_string())
    }

    #[test]
    fn cross_contract_call_succeeds_and_blocks_reentrancy() {
        let caller_wat = r#"
            (module
                (import "wrf" "call_contract" (func $cc (param i64 i32 i32 i64) (result i64)))
                (memory (export "memory") 1)
                (data (i32.const 0) "run")
                (func (export "start") (result i64)
                    (call $cc (i64.const 20) (i32.const 0) (i32.const 3) (i64.const 1000))
                )
            )
        "#;
        let callee_ok_wat = r#"
            (module
                (import "wrf" "score_crps_i128" (func $crps (param i64 i64 i64 i64) (result i64)))
                (func (export "run") (result i64)
                    (call $crps (i64.const 1500) (i64.const 1200) (i64.const 1500) (i64.const 1800))
                )
            )
        "#;
        // Malicious callee tries to re-enter caller contract 10 (A -> B -> A)!
        let callee_reentrant_wat = r#"
            (module
                (import "wrf" "call_contract" (func $cc (param i64 i32 i32 i64) (result i64)))
                (memory (export "memory") 1)
                (data (i32.const 0) "start")
                (func (export "run") (result i64)
                    (call $cc (i64.const 10) (i32.const 0) (i32.const 5) (i64.const 500))
                )
            )
        "#;
        let vm = WvmEngine::new();
        let mut world = sample_world();

        let mut reg_ok = BTreeMap::new();
        reg_ok.insert(20, callee_ok_wat.as_bytes().to_vec());
        let ok = vm.execute_call_with_registry(&mut world, &reg_ok, 10, caller_wat.as_bytes(), "start", 5_000);
        assert!(ok.succeeded, "{:?}", ok.error);
        assert_eq!(ok.return_value, Some(200_000));

        let mut reg_bad = BTreeMap::new();
        reg_bad.insert(20, callee_reentrant_wat.as_bytes().to_vec());
        let bad = vm.execute_call_with_registry(&mut world, &reg_bad, 10, caller_wat.as_bytes(), "start", 5_000);
        assert!(!bad.succeeded);
        assert!(bad.error.unwrap_or_default().contains("reentrancy blocked on contract 10"));
    }

    #[test]
    fn executes_compiled_rust_wasm32_guest_contract() {
        let wasm_path = std::path::Path::new(
            "guest-wind-bounty/target/wasm32-unknown-unknown/release/wrfcoin_guest_wind_bounty.wasm",
        );
        if !wasm_path.exists() {
            if std::env::var("WVM_REQUIRE_GUEST_WASM").as_deref() == Ok("1") {
                panic!("required guest wasm missing: {}", wasm_path.display());
            }
            return;
        }
        let wasm_bytes = std::fs::read(wasm_path).expect("read compiled rust wasm32 guest");
        let vm = WvmEngine::new();
        let mut world = sample_world();
        let out = vm.execute_call(&mut world, 1, &wasm_bytes, "settle_bounty", 5_000);
        assert!(out.succeeded, "{:?}", out.error);
        assert_eq!(out.return_value, Some(1));
        assert_eq!(world.balances.get(&2), Some(&5_000));
        // Stored integer CRPS for obs=2600 vs (2200, 2500, 2800):
        // pinball(2200,1000)=400_000 + pinball(2500,5000)=500_000 + pinball(2800,9000)=200_000 = 1_100_000 / 3 = 366_666
        assert_eq!(world.storage.get(&(1, 2)), Some(&366_666));
        // Replay returns ALREADY_PAID (2) without double-pay.
        let out2 = vm.execute_call(&mut world, 1, &wasm_bytes, "settle_bounty", 5_000);
        assert!(out2.succeeded);
        assert_eq!(out2.return_value, Some(2));
        assert_eq!(world.balances.get(&2), Some(&5_000));
    }

    #[test]
    fn executes_all_six_compiled_rust_contracts() {
        let base = std::path::Path::new("contracts");
        if !base.join("01-quorum-wind-insurance/target/wasm32-unknown-unknown/release/wrfcoin_contract_quorum_wind.wasm").exists() {
            if std::env::var("WVM_REQUIRE_GUEST_WASM").as_deref() == Ok("1") {
                panic!("required compiled rust wasm32 guest contracts missing");
            }
            return;
        }
        let vm = WvmEngine::new();
        let load = |rel: &str| std::fs::read(base.join(rel)).expect("read compiled contract wasm");

        // 01: 3-station median quorum (station 103 spoofed at 9000, 101=2400, 102=2600 -> median 2600 >= 2500 -> PAID)
        let mut w1 = sample_world();
        w1.observations.insert(101, AttestedObs { station_id: 101, height: 498, wind_cm_s: 2_400, temp_c_x100: 1_900 });
        w1.observations.insert(102, AttestedObs { station_id: 102, height: 498, wind_cm_s: 2_600, temp_c_x100: 1_900 });
        w1.observations.insert(103, AttestedObs { station_id: 103, height: 498, wind_cm_s: 9_000, temp_c_x100: 1_900 });
        let w1_bin = load("01-quorum-wind-insurance/target/wasm32-unknown-unknown/release/wrfcoin_contract_quorum_wind.wasm");
        let o1 = vm.execute_call(&mut w1, 1, &w1_bin, "settle", 5_000);
        assert!(o1.succeeded, "{:?}", o1.error);
        assert_eq!(o1.return_value, Some(1));
        assert_eq!(w1.storage.get(&(1, 2)), Some(&2_600)); // median ignores 9000 outlier!
        assert_eq!(w1.balances.get(&2), Some(&5_000));
        // If only 1 station spikes (101=2000, 102=2100, 103=9000 -> median 2100 < 2500), NO payout!
        let mut w1b = sample_world();
        w1b.observations.insert(101, AttestedObs { station_id: 101, height: 498, wind_cm_s: 2_000, temp_c_x100: 1_900 });
        w1b.observations.insert(102, AttestedObs { station_id: 102, height: 498, wind_cm_s: 2_100, temp_c_x100: 1_900 });
        w1b.observations.insert(103, AttestedObs { station_id: 103, height: 498, wind_cm_s: 9_000, temp_c_x100: 1_900 });
        let o1b = vm.execute_call(&mut w1b, 1, &w1_bin, "settle", 5_000);
        assert_eq!(o1b.return_value, Some(0));
        assert_eq!(w1b.balances.get(&2), Some(&0));

        // 02: Forecast tournament bounty (pinned station=101, obs height=495, settle height=500)
        let mut w2 = sample_world();
        w2.balances.insert(1, 10_000);
        let w2_bin = load("02-forecast-bounty/target/wasm32-unknown-unknown/release/wrfcoin_contract_forecast_bounty.wasm");
        // Too early (height=499 < 500) returns -2 with world unchanged.
        let mut w2_early = w2.clone();
        w2_early.height = 499;
        let w2_early_before = w2_early.clone();
        let o2_early = vm.execute_call(&mut w2_early, 1, &w2_bin, "settle_tournament", 5_000);
        assert!(o2_early.succeeded, "{:?}", o2_early.error);
        assert_eq!(o2_early.return_value, Some(-2));
        assert_eq!(w2_early, w2_early_before);
        // Wrong period (fresh height=496 != 495) traps with world unchanged.
        let mut w2_period = w2.clone();
        w2_period.observations.insert(101, AttestedObs { station_id: 101, height: 496, wind_cm_s: 2_600, temp_c_x100: 1_900 });
        let w2_period_before = w2_period.clone();
        let o2_period = vm.execute_call(&mut w2_period, 1, &w2_bin, "settle_tournament", 5_000);
        assert!(!o2_period.succeeded);
        assert!(o2_period.error.unwrap_or_default().contains("height mismatch"));
        assert_eq!(w2_period, w2_period_before);
        // Wrong embedded station (map key 101, station_id=999) traps with world unchanged.
        let mut w2_station = w2.clone();
        w2_station.observations.insert(101, AttestedObs { station_id: 999, height: 495, wind_cm_s: 2_600, temp_c_x100: 1_900 });
        let w2_station_before = w2_station.clone();
        let o2_station = vm.execute_call(&mut w2_station, 1, &w2_bin, "settle_tournament", 5_000);
        assert!(!o2_station.succeeded);
        assert!(o2_station.error.unwrap_or_default().contains("station mismatch"));
        assert_eq!(w2_station, w2_station_before);
        // Valid winner (obs wind=2600 -> Forecaster A id=10 wins 10_000) and replay (-1).
        let o2 = vm.execute_call(&mut w2, 1, &w2_bin, "settle_tournament", 5_000);
        assert!(o2.succeeded, "{:?}", o2.error);
        assert_eq!(o2.return_value, Some(10));
        assert_eq!(w2.balances.get(&10), Some(&10_000));
        let o2_replay = vm.execute_call(&mut w2, 1, &w2_bin, "settle_tournament", 5_000);
        assert!(o2_replay.succeeded);
        assert_eq!(o2_replay.return_value, Some(-1));
        assert_eq!(w2.balances.get(&10), Some(&10_000));

        // 03: Energy CDD hedge (obs temp=25.00C = 2500 -> cdd=700 -> payout=1400 to id=20)
        let mut w3 = sample_world();
        w3.observations.insert(101, AttestedObs { station_id: 101, height: 498, wind_cm_s: 1_000, temp_c_x100: 2_500 });
        let w3_bin = load("03-energy-cdd-hedge/target/wasm32-unknown-unknown/release/wrfcoin_contract_energy_cdd.wasm");
        let o3 = vm.execute_call(&mut w3, 1, &w3_bin, "settle_cdd", 5_000);
        assert!(o3.succeeded, "{:?}", o3.error);
        assert_eq!(o3.return_value, Some(1_400));
        assert_eq!(w3.balances.get(&20), Some(&1_400));

        // 04: MRV milestone escrow (height=500, temp=19.00C in [0C,40C] -> releases 3000 to id=30)
        let mut w4 = sample_world();
        let w4_bin = load("04-mrv-water-escrow/target/wasm32-unknown-unknown/release/wrfcoin_contract_mrv_escrow.wasm");
        let o4 = vm.execute_call(&mut w4, 1, &w4_bin, "release_tranche", 5_000);
        assert!(o4.succeeded, "{:?}", o4.error);
        assert_eq!(o4.return_value, Some(1));
        assert_eq!(w4.balances.get(&30), Some(&3_000));

        // 05: Station revenue split (1003 -> 401 + 401 + 201 = 1003 exact conservation!)
        let mut w5 = sample_world();
        let w5_bin = load("05-station-revenue-split/target/wasm32-unknown-unknown/release/wrfcoin_contract_revenue_split.wasm");
        let o5 = vm.execute_call(&mut w5, 1, &w5_bin, "distribute", 5_000);
        assert!(o5.succeeded, "{:?}", o5.error);
        assert_eq!(o5.return_value, Some(1_003));
        assert_eq!(
            (w5.balances.get(&40), w5.balances.get(&41), w5.balances.get(&42)),
            (Some(&401), Some(&401), Some(&201))
        );

        // 06: Weather duel (pinned station=101, obs height=495, settle height=500)
        let mut w6 = sample_world();
        let w6_bin = load("06-weather-duel/target/wasm32-unknown-unknown/release/wrfcoin_contract_weather_duel.wasm");
        // Too early (height=499 < 500) returns -2 with world unchanged.
        let mut w6_early = w6.clone();
        w6_early.height = 499;
        let w6_early_before = w6_early.clone();
        let o6_early = vm.execute_call(&mut w6_early, 1, &w6_bin, "settle_duel", 5_000);
        assert!(o6_early.succeeded, "{:?}", o6_early.error);
        assert_eq!(o6_early.return_value, Some(-2));
        assert_eq!(w6_early, w6_early_before);
        // Wrong period (fresh height=496 != 495) traps with world unchanged.
        let mut w6_period = w6.clone();
        w6_period.observations.insert(101, AttestedObs { station_id: 101, height: 496, wind_cm_s: 2_600, temp_c_x100: 1_900 });
        let w6_period_before = w6_period.clone();
        let o6_period = vm.execute_call(&mut w6_period, 1, &w6_bin, "settle_duel", 5_000);
        assert!(!o6_period.succeeded);
        assert!(o6_period.error.unwrap_or_default().contains("height mismatch"));
        assert_eq!(w6_period, w6_period_before);
        // Wrong embedded station (map key 101, station_id=999) traps with world unchanged.
        let mut w6_station = w6.clone();
        w6_station.observations.insert(101, AttestedObs { station_id: 999, height: 495, wind_cm_s: 2_600, temp_c_x100: 1_900 });
        let w6_station_before = w6_station.clone();
        let o6_station = vm.execute_call(&mut w6_station, 1, &w6_bin, "settle_duel", 5_000);
        assert!(!o6_station.succeeded);
        assert!(o6_station.error.unwrap_or_default().contains("station mismatch"));
        assert_eq!(w6_station, w6_station_before);
        // Valid winner (obs temp=19.00C -> Player A id=50 wins full 2000 pot) and replay (-1).
        let o6 = vm.execute_call(&mut w6, 1, &w6_bin, "settle_duel", 5_000);
        assert!(o6.succeeded, "{:?}", o6.error);
        assert_eq!(o6.return_value, Some(50));
        assert_eq!(w6.balances.get(&50), Some(&2_000));
        let o6_replay = vm.execute_call(&mut w6, 1, &w6_bin, "settle_duel", 5_000);
        assert!(o6_replay.succeeded);
        assert_eq!(o6_replay.return_value, Some(-1));
        assert_eq!(w6.balances.get(&50), Some(&2_000));
    }

    #[test]
    fn nested_failed_child_accounts_exact_fuel_and_rolls_back() {
        let parent_wat = r#"
            (module
                (import "wrf" "storage_put_i64" (func $sput (param i64 i64) (result i32)))
                (import "wrf" "call_contract" (func $cc (param i64 i32 i32 i64) (result i64)))
                (memory (export "memory") 1)
                (data (i32.const 0) "fail")
                (func (export "start") (result i64)
                    (drop (call $sput (i64.const 1) (i64.const 777)))
                    (call $cc (i64.const 20) (i32.const 0) (i32.const 4) (i64.const 5000))
                )
            )
        "#;
        let child_wat = r#"
            (module
                (import "wrf" "storage_put_i64" (func $sput (param i64 i64) (result i32)))
                (import "wrf" "transfer_escrow" (func $xfer (param i64 i64) (result i32)))
                (func (export "fail") (result i64)
                    (drop (call $sput (i64.const 2) (i64.const 999)))
                    (drop (call $xfer (i64.const 99) (i64.const 250)))
                    (unreachable)
                )
            )
        "#;
        let vm = WvmEngine::new();
        let mut reg = BTreeMap::new();
        reg.insert(20, child_wat.as_bytes().to_vec());

        // Measure standalone child execution fuel on the exact post-parent-write world.
        let mut world_small = sample_world();
        world_small.balances.insert(20, 1_000);
        let small_entries = (world_small.balances.len() + world_small.storage.len() + world_small.observations.len()) as u64;
        let mut child_world = world_small.clone();
        child_world.storage.insert((10, 1), 777);
        let child_compile = child_wat.len() as u64;
        let child_clone = (child_world.balances.len() + child_world.storage.len() + child_world.observations.len()) as u64;
        let child_only = vm.execute_call(&mut child_world, 20, child_wat.as_bytes(), "fail", 10_000);
        assert!(!child_only.succeeded);
        assert!(child_only.error.as_deref().unwrap_or("").contains("unreachable"));
        // Rollback verified for child standalone call too.
        assert_eq!(child_world.storage.get(&(20, 2)), None);
        assert_eq!(child_world.balances.get(&20), Some(&1_000));
        assert_eq!(child_world.balances.get(&99), None);
        let child_exec_fuel = child_only.fuel_used - child_compile - child_clone;
        assert!(
            child_exec_fuel > FUEL_STORAGE_PUT + FUEL_TRANSFER_ESCROW,
            "child must execute write and transfer before trapping (child_exec_fuel={child_exec_fuel})"
        );

        // Execute parent -> child on small world; verify full rollback and exact fuel accounting.
        let world_small_before = world_small.clone();
        let out_small = vm.execute_call_with_registry(&mut world_small, &reg, 10, parent_wat.as_bytes(), "start", 20_000);
        assert!(!out_small.succeeded);
        assert!(out_small.error.as_deref().unwrap_or("").contains("unreachable"));
        assert_eq!(world_small, world_small_before);

        // Execute parent -> child on a world with 50 extra observations to prove exact
        // proportional clone fuel at both root (+50) and child (+50) = +100 exact delta.
        let mut world_large = world_small_before.clone();
        for i in 0..50i64 {
            world_large.observations.insert(
                10_000 + i,
                AttestedObs { station_id: 10_000 + i, height: 495, wind_cm_s: 1_000, temp_c_x100: 1_500 },
            );
        }
        let world_large_before = world_large.clone();
        let out_large = vm.execute_call_with_registry(&mut world_large, &reg, 10, parent_wat.as_bytes(), "start", 20_000);
        assert!(!out_large.succeeded);
        assert_eq!(world_large, world_large_before);
        assert_eq!(
            out_large.fuel_used,
            out_small.fuel_used + 100,
            "expected exact +100 proportional clone fuel (+50 root + +50 child)"
        );

        // Measure parent Wasm toll independently using a minimal trapping child
        // whose own execution fuel is measured standalone (no shared code with `child_wat`).
        let probe_child_wat = r#"(module (func (export "fail") (result i64) (unreachable)))"#;
        let mut probe_child_world = world_small.clone();
        probe_child_world.storage.insert((10, 1), 777);
        let probe_child_compile = probe_child_wat.len() as u64;
        let probe_child_clone = (probe_child_world.balances.len() + probe_child_world.storage.len() + probe_child_world.observations.len()) as u64;
        let probe_child_only = vm.execute_call(&mut probe_child_world, 20, probe_child_wat.as_bytes(), "fail", 10_000);
        assert!(!probe_child_only.succeeded);
        let probe_child_exec_fuel = probe_child_only.fuel_used - probe_child_compile - probe_child_clone;

        let mut probe_reg = BTreeMap::new();
        probe_reg.insert(20, probe_child_wat.as_bytes().to_vec());
        let mut probe_parent_world = world_small.clone();
        let probe_parent_out = vm.execute_call_with_registry(&mut probe_parent_world, &probe_reg, 10, parent_wat.as_bytes(), "start", 20_000);
        assert!(!probe_parent_out.succeeded);
        assert_eq!(probe_parent_world, world_small);
        let parent_fixed_without_wasm = (probe_child_wat.len() as u64)
            + (parent_wat.len() as u64)
            + small_entries
            + probe_child_clone
            + FUEL_STORAGE_PUT
            + FUEL_CALL_CONTRACT_BASE
            + probe_child_exec_fuel;
        let parent_wasm_fuel = probe_parent_out
            .fuel_used
            .checked_sub(parent_fixed_without_wasm)
            .expect("parent control fuel must cover fixed costs + child");

        // Under the locked interpreter this parent executes the same instructions
        // in both runs. Pin its cost so shared changes in the nested failure
        // path cannot cancel out of the two totals.
        assert_eq!(parent_wasm_fuel, 156);

        // Verify exact equality for both small and large failed nested calls.
        let expected_small = (child_wat.len() as u64)
            + (parent_wat.len() as u64)
            + small_entries
            + child_clone
            + FUEL_STORAGE_PUT
            + FUEL_CALL_CONTRACT_BASE
            + parent_wasm_fuel
            + child_exec_fuel;
        assert_eq!(
            out_small.fuel_used, expected_small,
            "exact fuel mismatch on small failed nested call (used={}, expected={}, parent_wasm={parent_wasm_fuel}, child_exec={child_exec_fuel})",
            out_small.fuel_used, expected_small
        );
        assert_eq!(
            out_large.fuel_used,
            expected_small + 100,
            "exact fuel mismatch on large failed nested call (expected +100 clone fuel)"
        );
    }

    #[test]
    fn rejects_self_transfer_hybrid_tag_on_pure_pq_and_future_obs() {
        let vm = WvmEngine::new();
        let mut world = sample_world();

        // 1. Self-transfer must trap without minting free balance!
        let self_xfer = r#"
            (module
                (import "wrf" "transfer_escrow" (func $xfer (param i64 i64) (result i32)))
                (func (export "mint") (result i64)
                    (i64.extend_i32_s (call $xfer (i64.const 1) (i64.const 5000)))
                )
            )
        "#;
        let out = vm.execute_call(&mut world, 1, self_xfer.as_bytes(), "mint", 5_000);
        assert!(!out.succeeded);
        assert!(out.error.unwrap_or_default().contains("self-transfer"));
        assert_eq!(world.balances.get(&1), Some(&10_000));

        // 2. Hybrid tags (0x10, 0x11, 0x14) must be rejected by pure-PQ verify_pq_signature
        //    EVEN when given properly sized non-empty component payloads!
        let fake_pk_1952 = vec![0x01u8; 1_952];
        let fake_sig_3309 = vec![0x02u8; 3_309];
        let fake_pk_2592 = vec![0x01u8; 2_592];
        let fake_sig_4627 = vec![0x02u8; 4_627];
        let fake_pk_48 = vec![0x01u8; 48];
        let fake_sig_16224 = vec![0x02u8; 16_224];
        assert!(verify_pq_signature(0x10, &fake_pk_1952, b"m", &fake_sig_3309).is_err());
        assert!(verify_pq_signature(0x11, &fake_pk_2592, b"m", &fake_sig_4627).is_err());
        assert!(verify_pq_signature(0x14, &fake_pk_48, b"m", &fake_sig_16224).is_err());

        // 3. Future observation (obs.height > world.height) must trap!
        world.observations.insert(
            101,
            AttestedObs { station_id: 101, height: 999, wind_cm_s: 3_000, temp_c_x100: 2_000 },
        );
        let read_wind = r#"
            (module
                (import "wrf" "read_attested_wind_cm_s" (func $obs (param i64 i64) (result i64)))
                (func (export "go") (result i64)
                    (call $obs (i64.const 101) (i64.const 10))
                )
            )
        "#;
        let fut = vm.execute_call(&mut world, 1, read_wind.as_bytes(), "go", 5_000);
        assert!(!fut.succeeded);
        assert!(fut.error.unwrap_or_default().contains("future"));
    }

    #[test]
    fn charge_pq_verify_matches_pure_verifier_suite_table() {
        let vm = WvmEngine::new();
        let mut world = ChainWorld {
            height: 100,
            balances: BTreeMap::new(),
            storage: BTreeMap::new(),
            observations: BTreeMap::new(),
        };
        for (tag, expected_cost) in [(0x12, 600i64), (0x13, 900i64), (0xF4, 20_100i64)] {
            let wat = format!(
                r#"(module
                    (import "wrf" "charge_pq_verify" (func $c (param i32) (result i32)))
                    (func (export "go") (result i64) (i64.extend_i32_s (call $c (i32.const {tag}))))
                )"#
            );
            let out = vm.execute_call(&mut world, 1, wat.as_bytes(), "go", 25_000);
            assert!(out.succeeded, "expected tag 0x{tag:02x} to succeed: {:?}", out.error);
            assert_eq!(out.return_value, Some(expected_cost));
            assert!(
                out.fuel_used >= expected_cost as u64,
                "expected total fuel ({}) to include charge cost ({expected_cost})",
                out.fuel_used
            );
        }
        for bad_tag in [0x10, 0x11, 0x14, 0x01, 0x99] {
            let wat = format!(
                r#"(module
                    (import "wrf" "charge_pq_verify" (func $c (param i32) (result i32)))
                    (func (export "go") (result i64) (i64.extend_i32_s (call $c (i32.const {bad_tag}))))
                )"#
            );
            let out = vm.execute_call(&mut world, 1, wat.as_bytes(), "go", 25_000);
            assert!(!out.succeeded, "expected tag 0x{bad_tag:02x} to fail");
        }
    }

    #[test]
    fn nested_clone_cost_scales_with_world_size_on_success_and_trap() {
        // child_clone_cost == max(1, balances + storage + observations) charged BEFORE child runs.
        let vm = WvmEngine::new();
        let child_ok = r#"(module (func (export "go") (result i64) (i64.const 7)))"#;
        let child_trap = r#"(module (func (export "go") (result i64) (unreachable)))"#;
        let parent = r#"(module
            (import "wrf" "call_contract" (func $call (param i64 i32 i32 i64) (result i64)))
            (memory (export "memory") 1)
            (data (i32.const 0) "go")
            (func (export "go") (result i64)
                (call $call (i64.const 2) (i32.const 0) (i32.const 2) (i64.const 5000))
            )
        )"#;

        let run_with_size = |child_wat: &str, extra_entries: i64| -> (bool, u64) {
            let mut world = ChainWorld::default();
            for i in 0..extra_entries {
                world.storage.insert((99, i), i);
                world.observations.insert(
                    100 + i,
                    AttestedObs { station_id: 100 + i, height: 1, wind_cm_s: 100, temp_c_x100: 100 },
                );
            }
            let mut reg = BTreeMap::new();
            reg.insert(2, child_wat.as_bytes().to_vec());
            let out = vm.execute_call_with_registry(
                &mut world,
                &reg,
                1,
                parent.as_bytes(),
                "go",
                50_000,
            );
            (out.succeeded, out.fuel_used)
        };

        let (ok_small, fuel_ok_small) = run_with_size(child_ok, 0);
        let (ok_large, fuel_ok_large) = run_with_size(child_ok, 50);
        assert!(ok_small && ok_large);
        // Both root snapshot (line 309) and nested call_contract snapshot (line 725) charge
        // max(1, balances + storage + observations): 2 * (100 - 1) = +198 fuel.
        assert_eq!(fuel_ok_large - fuel_ok_small, 198, "root + child clone fuel delta");

        let (tr_small, fuel_tr_small) = run_with_size(child_trap, 0);
        let (tr_large, fuel_tr_large) = run_with_size(child_trap, 50);
        assert!(!tr_small && !tr_large);
        assert_eq!(fuel_tr_large - fuel_tr_small, 198, "trap still pays exact clone fuel delta");
    }

    #[test]
    fn three_level_call_rolls_back_grandchild_when_parent_fails() {
        // grandchild (3) writes storage and succeeds; child (2) traps; root (1) fails -> full rollback.
        let vm = WvmEngine::new();
        let grandchild = r#"(module
            (import "wrf" "storage_put" (func $put (param i64 i64)))
            (func (export "go") (result i64)
                (call $put (i64.const 1) (i64.const 42))
                (i64.const 42)
            )
        )"#;
        let child_fails_after_grandchild = r#"(module
            (import "wrf" "call_contract" (func $call (param i64 i32 i32 i64) (result i64)))
            (memory (export "memory") 1)
            (data (i32.const 0) "go")
            (func (export "go") (result i64)
                (drop (call $call (i64.const 3) (i32.const 0) (i32.const 2) (i64.const 5000)))
                (unreachable)
            )
        )"#;
        let root = r#"(module
            (import "wrf" "call_contract" (func $call (param i64 i32 i32 i64) (result i64)))
            (memory (export "memory") 1)
            (data (i32.const 0) "go")
            (func (export "go") (result i64)
                (call $call (i64.const 2) (i32.const 0) (i32.const 2) (i64.const 20000))
            )
        )"#;
        let mut world = ChainWorld::default();
        world.balances.insert(1, 100);
        let mut reg = BTreeMap::new();
        reg.insert(2, child_fails_after_grandchild.as_bytes().to_vec());
        reg.insert(3, grandchild.as_bytes().to_vec());
        let out = vm.execute_call_with_registry(
            &mut world,
            &reg,
            1,
            root.as_bytes(),
            "go",
            50_000,
        );
        assert!(!out.succeeded);
        assert!(world.storage.get(&(3, 1)).is_none(), "grandchild write must roll back");
        assert_eq!(world.balances.get(&1), Some(&100));
    }

    #[test]
    fn max_call_depth_permits_limit_rejects_next_and_releases_locks() {
        // chain of depth 1..=MAX_CALL_DEPTH succeeds; depth MAX_CALL_DEPTH+1 rejects;
        // subsequent independent call succeeds (no stranded lock).
        let vm = WvmEngine::new();
        let make_hop = |next: i64| -> String {
            format!(
                r#"(module
                    (import "wrf" "call_contract" (func $call (param i64 i32 i32 i64) (result i64)))
                    (memory (export "memory") 1)
                    (data (i32.const 0) "go")
                    (func (export "go") (result i64)
                        (call $call (i64.const {next}) (i32.const 0) (i32.const 2) (i64.const 500000))
                    )
                )"#
            )
        };
        let leaf = r#"(module (func (export "go") (result i64) (i64.const 123)))"#;
        // Depth 1 is root (contract 100); calling 101..116 reaches depth 17 (> MAX_CALL_DEPTH=16).
        let hops: Vec<(i64, String)> = (100i64..116)
            .map(|id| (id, make_hop(id + 1)))
            .collect();
        let mut reg: BTreeMap<i64, Vec<u8>> = hops.iter().skip(1).map(|(id, s)| (*id, s.as_bytes().to_vec())).collect();
        reg.insert(116, leaf.as_bytes().to_vec());

        let mut world = ChainWorld::default();
        // Exact boundary: starting at 101 (15 nested calls -> depth 16 == MAX_CALL_DEPTH) succeeds.
        let ok = vm.execute_call_with_registry(&mut world, &reg, 101, hops[1].1.as_bytes(), "go", 500_000);
        assert!(ok.succeeded, "depth {MAX_CALL_DEPTH} should succeed: {:?}", ok.error);
        assert_eq!(ok.return_value, Some(123));

        // One deeper: starting at 100 (16 nested calls -> depth 17 > MAX_CALL_DEPTH) fails.
        let deep = vm.execute_call_with_registry(&mut world, &reg, 100, hops[0].1.as_bytes(), "go", 500_000);
        assert!(!deep.succeeded);
        assert!(deep.error.unwrap_or_default().to_lowercase().contains("depth"));

        // Subsequent independent call to contract 116 succeeds (no stranded lock).
        let after = vm.execute_call(&mut world, 116, leaf.as_bytes(), "go", 5_000);
        assert!(after.succeeded);
        assert_eq!(after.return_value, Some(123));
    }
}
