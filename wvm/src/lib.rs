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

pub const WRFCOIN_MLDSA_CONTEXT: &[u8] = b"wrfcoin.mldsa.v1";
pub const WRFCOIN_SLHDSA_CONTEXT: &[u8] = b"wrfcoin.slhdsa.v1|";

pub const SUITE_MLDSA65: i32 = 0x12;
pub const SUITE_MLDSA87: i32 = 0x13;
pub const SUITE_SLHDSA192S: i32 = 0x14;

pub const FUEL_STORAGE_GET: u64 = 20;
pub const FUEL_STORAGE_PUT: u64 = 50;
pub const FUEL_READ_OBS: u64 = 100;
pub const FUEL_SCORE_CRPS: u64 = 40;
pub const FUEL_TRANSFER_ESCROW: u64 = 80;
pub const FUEL_CALL_CONTRACT_BASE: u64 = 100;
pub const FUEL_PQ_MLDSA65: u64 = 400;
pub const FUEL_PQ_MLDSA87: u64 = 600;
pub const FUEL_PQ_SLHDSA192S: u64 = 2_000;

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

/// Verify a real portable FIPS 204 ML-DSA-65/87 or FIPS 205 SLH-DSA-SHA2-192s signature.
/// Returns `Ok(true)` if valid, `Ok(false)` if signature check fails, or `Err` on malformed length/suite.
pub fn verify_pq_signature(
    suite_tag: i32,
    pk: &[u8],
    msg: &[u8],
    sig: &[u8],
) -> Result<bool, &'static str> {
    match suite_tag {
        0x10 | SUITE_MLDSA65 => {
            let pk_arr: [u8; 1_952] = pk.try_into().map_err(|_| "invalid ML-DSA-65 pubkey len")?;
            let sig_arr: [u8; 3_309] = sig.try_into().map_err(|_| "invalid ML-DSA-65 sig len")?;
            let vk = ml_dsa_65::MLDSA65VerificationKey::new(pk_arr);
            let s = ml_dsa_65::MLDSA65Signature::new(sig_arr);
            Ok(ml_dsa_65::portable::verify(&vk, msg, WRFCOIN_MLDSA_CONTEXT, &s).is_ok())
        }
        0x11 | SUITE_MLDSA87 => {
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
        let mut compiled = BTreeMap::new();
        for (id, bytes) in registry {
            match self.compile(bytes) {
                Ok(m) => {
                    compiled.insert(*id, m);
                }
                Err(e) => {
                    return CallOutcome {
                        succeeded: false,
                        return_value: None,
                        fuel_used: 0,
                        error: Some(format!("registry module {id} invalid: {e}")),
                    };
                }
            }
        }
        let module = match self.compile(wasm_bytes) {
            Ok(m) => m,
            Err(e) => {
                return CallOutcome {
                    succeeded: false,
                    return_value: None,
                    fuel_used: 0,
                    error: Some(format!("module validation failed: {e}")),
                };
            }
        };
        compiled.entry(contract_id).or_insert_with(|| module.clone());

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
            fuel_limit,
            active,
            1,
        );

        match result {
            Ok((val, updated_world, fuel_used)) => {
                *world = updated_world;
                CallOutcome {
                    succeeded: true,
                    return_value: Some(val),
                    fuel_used,
                    error: None,
                }
            }
            Err((err, fuel_used)) => {
                world.balances = snapshot_balances;
                world.storage = snapshot_storage;
                CallOutcome {
                    succeeded: false,
                    return_value: None,
                    fuel_used,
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
                let cost = match suite_tag {
                    0x10 | SUITE_MLDSA65 => FUEL_PQ_MLDSA65,
                    0x11 | SUITE_MLDSA87 => FUEL_PQ_MLDSA87,
                    SUITE_SLHDSA192S => FUEL_PQ_SLHDSA192S,
                    _ => return Err(Error::new("unsupported or classical suite tag")),
                };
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
                    let cost = match suite_tag {
                        0x10 | SUITE_MLDSA65 => FUEL_PQ_MLDSA65,
                        0x11 | SUITE_MLDSA87 => FUEL_PQ_MLDSA87,
                        SUITE_SLHDSA192S => FUEL_PQ_SLHDSA192S,
                        _ => return Err(Error::new("unsupported or classical suite tag")),
                    };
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
        let out = vm.execute_call(&mut world, 1, WIND_POLICY_WAT.as_bytes(), "settle", 230);
        assert!(!out.succeeded);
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

        // 3. Real SLH-DSA-SHA2-192s (0x14)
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
        assert_eq!(
            run_pq_guest(engine, &module, SUITE_SLHDSA192S, sk_slh.verifying_key().to_bytes().as_slice(), msg, sig_slh.to_bytes().as_slice()),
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
        store.set_fuel(20_000).unwrap();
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
}
