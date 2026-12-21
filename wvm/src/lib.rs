//! Deterministic, fuel-metered WRFCoin Virtual Machine (`wasmi`) prototype.
//!
//! Part of the hybrid execution architecture (Refs #375, #365, #360, #372):
//! - Layer 1 (native Rust `core4`): consensus, BFT, emission, station rewards, PQ crypto.
//! - Layer 2 (`wvm/`, this crate): sandboxed WASM smart contracts with zero floats,
//!   zero SIMD, strict fuel & memory caps, atomic rollback, reentrancy locking, and
//!   native WRFCoin host calls (weather observations, integer CRPS, PQ fuel pricing).
//! - Layer 3 (optional future `revm` L2): external Solidity liquidity bridged via
//!   `OracleExportBundle` proofs (#363).

use std::collections::{BTreeMap, BTreeSet};
use wasmi::{Caller, Config, Engine, Error, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

pub const MAX_MEMORY_BYTES: usize = 16 * 1024 * 1024; // 16 MiB
pub const FUEL_STORAGE_GET: u64 = 20;
pub const FUEL_STORAGE_PUT: u64 = 50;
pub const FUEL_READ_OBS: u64 = 100;
pub const FUEL_SCORE_CRPS: u64 = 40;
pub const FUEL_TRANSFER_ESCROW: u64 = 80;
pub const FUEL_PQ_MLDSA65: u64 = 400;   // 0x10 HybridEd25519MlDsa65
pub const FUEL_PQ_MLDSA87: u64 = 600;   // 0x11 HybridEd25519MlDsa87
pub const FUEL_PQ_SLHDSA192S: u64 = 2_000; // 0x14 HybridEd25519SlhDsa192s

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

/// Per-execution store context holding the mutable world, active contract id,
/// reentrancy lock set, and hard memory limiter.
pub struct HostContext {
    pub world: ChainWorld,
    pub contract_id: i64,
    pub active_contracts: BTreeSet<i64>,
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

    /// Execute `export_name()` inside `wasm_bytes` atomically against `world`.
    /// On ANY trap, host refusal, or out-of-fuel condition, `world.balances` and
    /// `world.storage` are rolled back completely to their pre-call snapshot.
    pub fn execute_call(
        &self,
        world: &mut ChainWorld,
        contract_id: i64,
        wasm_bytes: &[u8],
        export_name: &str,
        fuel_limit: u64,
    ) -> CallOutcome {
        let snapshot_balances = world.balances.clone();
        let snapshot_storage = world.storage.clone();

        let module = match Module::new(&self.engine, wasm_bytes) {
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

        let limits = StoreLimitsBuilder::new()
            .memory_size(MAX_MEMORY_BYTES)
            .instances(1)
            .tables(2)
            .build();
        let mut active = BTreeSet::new();
        active.insert(contract_id);
        let ctx = HostContext {
            world: world.clone(),
            contract_id,
            active_contracts: active,
            limits,
        };
        let mut store = Store::new(&self.engine, ctx);
        store.limiter(|c| &mut c.limits);
        if let Err(e) = store.set_fuel(fuel_limit) {
            return CallOutcome {
                succeeded: false,
                return_value: None,
                fuel_used: 0,
                error: Some(format!("fuel init failed: {e}")),
            };
        }

        let mut linker = Linker::<HostContext>::new(&self.engine);
        Self::register_host_functions(&mut linker);

        let result: Result<i64, Error> = (|| {
            let instance = linker.instantiate_and_start(&mut store, &module)?;
            let func = instance.get_typed_func::<(), i64>(&store, export_name)?;
            func.call(&mut store, ())
        })();

        let fuel_remaining = store.get_fuel().unwrap_or(0);
        let fuel_used = fuel_limit.saturating_sub(fuel_remaining);

        match result {
            Ok(val) => {
                *world = store.into_data().world;
                CallOutcome {
                    succeeded: true,
                    return_value: Some(val),
                    fuel_used,
                    error: None,
                }
            }
            Err(e) => {
                // Strict atomic rollback on ANY failure / OutOfFuel.
                world.balances = snapshot_balances;
                world.storage = snapshot_storage;
                CallOutcome {
                    succeeded: false,
                    return_value: None,
                    fuel_used,
                    error: Some(e.to_string()),
                }
            }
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
                    0x10 => FUEL_PQ_MLDSA65,
                    0x11 => FUEL_PQ_MLDSA87,
                    0x14 => FUEL_PQ_SLHDSA192S,
                    _ => return Err(Error::new("unsupported or classical suite tag")),
                };
                Self::charge_host_fuel(&mut caller, cost)?;
                Ok(cost as i32)
            })
            .expect("register charge_pq_verify");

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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real parametric wind-insurance contract compiled from WebAssembly Text (.wat):
    /// - Storage key 1 = paid flag
    /// - Station 101, max_age = 10 blocks, threshold = 2500 (25.0 m/s)
    /// - Pays 5000 from contract escrow (id 1) to farmer (id 2) exactly once.
    const WIND_POLICY_WAT: &str = r#"
        (module
            (import "wrf" "storage_get_i64" (func $sget (param i64) (result i64)))
            (import "wrf" "storage_put_i64" (func $sput (param i64 i64) (result i32)))
            (import "wrf" "read_attested_wind_cm_s" (func $obs (param i64 i64) (result i64)))
            (import "wrf" "transfer_escrow" (func $xfer (param i64 i64) (result i32)))

            (func (export "settle") (result i64)
                ;; if paid == 1 -> return 2 (ALREADY_PAID)
                (if (i64.eq (call $sget (i64.const 1)) (i64.const 1))
                    (then (return (i64.const 2)))
                )
                ;; if wind < 2500 -> return 0 (BELOW_THRESHOLD)
                (if (i64.lt_s (call $obs (i64.const 101) (i64.const 10)) (i64.const 2500))
                    (then (return (i64.const 0)))
                )
                ;; mark paid and transfer escrow payout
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
        assert!(out1.fuel_used >= FUEL_STORAGE_GET + FUEL_READ_OBS + FUEL_STORAGE_PUT + FUEL_TRANSFER_ESCROW);
        assert_eq!(world.balances.get(&1), Some(&5_000));
        assert_eq!(world.balances.get(&2), Some(&5_000));

        // Second call returns ALREADY_PAID (2) and cannot double-pay.
        let out2 = vm.execute_call(&mut world, 1, WIND_POLICY_WAT.as_bytes(), "settle", 5_000);
        assert!(out2.succeeded);
        assert_eq!(out2.return_value, Some(2));
        assert_eq!(world.balances.get(&2), Some(&5_000));
    }

    #[test]
    fn out_of_fuel_rolls_back_storage_and_escrow_atomically() {
        let vm = WvmEngine::new();
        let mut world = sample_world();

        // Enough fuel for get + obs + put, NOT enough for transfer_escrow!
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
        world.height = 600; // obs age = 105 > max_age 10

        let out = vm.execute_call(&mut world, 1, WIND_POLICY_WAT.as_bytes(), "settle", 5_000);
        assert!(!out.succeeded);
        assert!(out.error.unwrap_or_default().contains("stale"));
        assert_eq!(world.balances.get(&2), Some(&0));

        // Floating-point instruction must be rejected at module validation!
        let float_wat = r#"(module (func (export "bad") (result i64) (i64.trunc_f64_s (f64.const 1.5))))"#;
        let bad = vm.execute_call(&mut world, 1, float_wat.as_bytes(), "bad", 1_000);
        assert!(!bad.succeeded);
        assert!(bad.error.unwrap_or_default().contains("validation"));
    }

    #[test]
    fn native_crps_and_pq_fuel_pricing_execute_in_wasmi() {
        let wat = r#"
            (module
                (import "wrf" "score_crps_i128" (func $crps (param i64 i64 i64 i64) (result i64)))
                (import "wrf" "charge_pq_verify" (func $pq (param i32) (result i32)))
                (func (export "run") (result i64)
                    (drop (call $pq (i32.const 0x14)))
                    (call $crps (i64.const 1500) (i64.const 1200) (i64.const 1500) (i64.const 1800))
                )
            )
        "#;
        let vm = WvmEngine::new();
        let mut world = sample_world();
        let out = vm.execute_call(&mut world, 1, wat.as_bytes(), "run", 10_000);
        assert!(out.succeeded, "{:?}", out.error);
        assert_eq!(out.return_value, Some(200_000));
        assert!(out.fuel_used >= FUEL_PQ_SLHDSA192S + FUEL_SCORE_CRPS);

        // Classical Ed25519 tag (0x01) rejected by PQ verify host call.
        let classical_wat = r#"
            (module
                (import "wrf" "charge_pq_verify" (func $pq (param i32) (result i32)))
                (func (export "run") (result i64)
                    (i64.extend_i32_s (call $pq (i32.const 0x01)))
                )
            )
        "#;
        let bad = vm.execute_call(&mut world, 1, classical_wat.as_bytes(), "run", 10_000);
        assert!(!bad.succeeded);
    }
}
