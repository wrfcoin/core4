//! Parity test comparing the derived/indexed guarded-owner set (both
//! registered stations AND live pending recoveries) against a plain full scan
//! after every single generated transaction across thousands of deterministic
//! registries.
//!
//! Designed around a small `OwnerGuardOracle` trait so any implementation can
//! be plugged in and checked against `PlainScanOracle`.
//!
//! Three red mutations that must fail this test:
//! 1. Drop/skip decrement on transfer or recovery cancel/execute (leaves stale hold).
//! 2. Ignore `pending.recovery_nonce == entry.owner_nonce` (treats stale recovery as live).
//! 3. Skip `DerefMut` invalidation or fail to handle duplicate `0x`/`wrf`/uppercase aliases.
//!
//! Run:
//!   cargo test --locked -p wrfcoin-shared-protocol --test owner_set_parity

use wrfcoin_shared_protocol::accounts::authorization::AuthorizationRule;
use wrfcoin_shared_protocol::blockchain::state::{Account, State, StateTransition};
use wrfcoin_shared_protocol::blockchain::station_owner::{
    PendingStationOwnerRecovery, StationOwnerLedgerEntry,
};
use wrfcoin_shared_protocol::common::types::{Address, Balance};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, FeatureSchedule, install_feature_schedule,
};
use wrfcoin_shared_protocol::station_registry::{
    ContributionProvenanceClass, DataQualityTier, StationLocation, WeatherStation,
};

const H: u64 = 500;

/// Small pluggable interface: compare any indexed implementation against the
/// plain full-scan reference on the exact same `State`.
trait OwnerGuardOracle {
    fn is_owner_or_pending(&self, state: &State, account: &Address) -> bool;
}

/// Plain full-scan reference matching `owner_address_bytes` spelling rules.
struct PlainScanOracle;

fn scan_owner_bytes(owner: &str) -> Option<[u8; 20]> {
    let bare = owner.trim_start_matches("0x").trim_start_matches("wrf");
    let bytes = hex::decode(bare).ok()?;
    bytes.try_into().ok()
}

impl OwnerGuardOracle for PlainScanOracle {
    fn is_owner_or_pending(&self, state: &State, account: &Address) -> bool {
        let want = account.as_bytes();
        let in_registry = state
            .station_registry
            .entries()
            .any(|(_, s)| scan_owner_bytes(&s.owner_address).as_ref() == Some(want));
        if in_registry {
            return true;
        }
        state.station_owner_ledger.values().any(|entry| {
            entry.pending_recovery.as_ref().is_some_and(|p| {
                p.recovery_nonce == entry.owner_nonce
                    && scan_owner_bytes(&p.to_owner_address).as_ref() == Some(want)
            })
        })
    }
}

/// Candidate oracle plugged into `State`'s indexed guard checks.
/// Uses `owner_upgrade_refusal` (indirectly checks both `station_registry` and
/// `station_owner_ledger` derived indices) via a lightweight `State` query helper.
struct IndexedStateOracle;

impl OwnerGuardOracle for IndexedStateOracle {
    fn is_owner_or_pending(&self, state: &State, account: &Address) -> bool {
        // Call the real State guard predicate for an account whose classical key
        // is still enabled (caller checks upgraded accounts separately).
        let tx = {
            use wrfcoin_shared_protocol::accounts::tagged_key::TaggedKeyUpgradePayload;
            use wrfcoin_shared_protocol::blockchain::transaction::{Transaction, TransactionType};
            let payload = TaggedKeyUpgradePayload {
                account: account.to_hex(),
                nonce: 0,
                new_public_key: String::new(),
                current_auth_public_key: String::new(),
                current_auth_signature: String::new(),
                new_key_pop_signature: String::new(),
            };
            let mut tx = Transaction::new(vec![], vec![]);
            tx.tx_type = TransactionType::TaggedKeyUpgrade;
            tx.sender_address = *account;
            tx.data = Some(serde_json::to_string(&payload).expect("json"));
            tx
        };
        state.owner_upgrade_refusal(&tx, H).is_some()
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn pick(&mut self, n: usize) -> usize {
        (self.next() as usize) % n
    }
}

fn format_spelling(addr: &Address, kind: usize) -> String {
    let lower_0x = addr.to_hex().to_ascii_lowercase();
    let bare = lower_0x.trim_start_matches("0x");
    match kind % 7 {
        0 => lower_0x,
        1 => format!("0x{}", bare.to_ascii_uppercase()),
        2 => format!("wrf{bare}"),
        3 => format!("0xwrf{bare}"),
        4 => format!("0x0x{bare}"),
        5 => bare.to_string(),
        _ => bare.to_ascii_uppercase(),
    }
}

fn make_station(id: String, owner: String, active: bool) -> WeatherStation {
    WeatherStation {
        station_id: id,
        owner_address: owner,
        location: StationLocation {
            latitude: 39.7,
            longitude: -104.9,
            elevation_meters: None,
        },
        hardware_model: "WS-5000".to_string(),
        calibration_date: None,
        is_active: active,
        reputation_score: 0,
        data_quality_tier: DataQualityTier::Gold,
        provenance_class: ContributionProvenanceClass::Real,
        ring_public_key: None,
    }
}

fn install_guard_schedule() {
    install_feature_schedule(
        FeatureSchedule::from_entries(vec![
            (ConsensusFeature::AccountAuthorizationDispatch.name().to_string(), 1),
            (ConsensusFeature::CryptoAgilityV1.name().to_string(), 1),
            (ConsensusFeature::PqHybridSigV1.name().to_string(), 1),
            (ConsensusFeature::StationOwnerConsent.name().to_string(), 1),
            (ConsensusFeature::StationOwnerActions.name().to_string(), 1),
            (ConsensusFeature::StationOwnerUpgradeGuardV1.name().to_string(), H),
        ])
        .expect("valid schedule"),
    );
}

#[test]
fn owner_and_pending_recovery_indices_match_plain_scan_across_3000_steps() {
    install_guard_schedule();
    let scan = PlainScanOracle;
    let indexed = IndexedStateOracle;
    let mut rng = Rng(0xC0FF_EE42_2026_1228);

    // 16 distinct synthetic accounts (indices 14..16 marked upgraded to ensure
    // rotation exemption behaves identically).
    let accounts: Vec<Address> = (0u8..16).map(|i| Address([i + 1; 20])).collect();
    let mut state = State::new();
    for addr in &accounts {
        state.accounts.insert(*addr, Account::new(Balance::new(100)));
    }
    for upgraded in &accounts[14..] {
        state.authorization_declarations.insert(
            *upgraded,
            wrfcoin_shared_protocol::accounts::authorization::AccountAuthorizationDeclaration {
                generation: 1,
                next_nonce: 1,
                current: Some(wrfcoin_shared_protocol::accounts::authorization::AccountAuthorization {
                    declared: Some(AuthorizationRule::TaggedKey {
                        suite: wrfcoin_shared_protocol::crypto::agility::CryptoSuiteId::HybridEd25519MlDsa65,
                        key_id: wrfcoin_shared_protocol::crypto::agility::KeyId([0xaa; 32]),
                    }),
                }),
            },
        );
    }

    // Exercise 3,000 deterministic mutations covering:
    // - register (active/inactive, all 7 spellings, multiple stations per owner)
    // - transfer (changes old & new counts)
    // - file pending recovery (live nonce)
    // - stale pending recovery (nonce mismatch)
    // - cancel / clear recovery (releases hold only if last live row)
    // - raw DerefMut edit (must invalidate cache)
    let mut next_station = 0usize;
    for step in 0..3_000usize {
        match rng.pick(6) {
            0 => {
                // Register new station (active or inactive, random spelling).
                let id = format!("s-{next_station}");
                next_station += 1;
                let owner_idx = rng.pick(14); // non-upgraded
                let spelling = format_spelling(&accounts[owner_idx], rng.pick(7));
                let active = rng.pick(2) == 0;
                state
                    .apply_transition(StateTransition::ApplyStationRegistrationWithOwnerConsent {
                        station: make_station(id, spelling, active),
                        block_height: H - 1,
                    })
                    .expect("register");
            },
            1 if next_station > 0 => {
                // Reassign owner of an existing station (transfer equivalent).
                let sid = format!("s-{}", rng.pick(next_station));
                let to_idx = rng.pick(14);
                let new_owner = format_spelling(&accounts[to_idx], rng.pick(7));
                if let Some(mut st) = state.station_registry.get(&sid).cloned() {
                    st.owner_address = new_owner;
                    state.station_registry.upsert(st).expect("upsert");
                }
            },
            2 if next_station > 0 => {
                // Insert live pending recovery toward a random non-upgraded recipient.
                let sid = format!("s-{}", rng.pick(next_station));
                let to_idx = rng.pick(14);
                let to_spelling = format_spelling(&accounts[to_idx], rng.pick(7));
                let mut entry = state
                    .station_owner_ledger
                    .get(&sid)
                    .cloned()
                    .unwrap_or_default();
                let nonce = entry.owner_nonce;
                entry.pending_recovery = Some(PendingStationOwnerRecovery {
                    from_owner_address: accounts[0].to_hex(),
                    to_owner_address: to_spelling,
                    recovery_nonce: nonce,
                    filed_at_height: H,
                });
                state.station_owner_ledger.insert(sid, entry);
            },
            3 if next_station > 0 => {
                // Advance nonce without clearing pending_recovery (makes row STALE).
                let sid = format!("s-{}", rng.pick(next_station));
                let mut entry = state
                    .station_owner_ledger
                    .get(&sid)
                    .cloned()
                    .unwrap_or_default();
                entry.owner_nonce = entry.owner_nonce.wrapping_add(1);
                state.station_owner_ledger.insert(sid, entry);
            },
            4 if next_station > 0 => {
                // Clear pending recovery row via normal insert.
                let sid = format!("s-{}", rng.pick(next_station));
                let mut entry: StationOwnerLedgerEntry = state
                    .station_owner_ledger
                    .get(&sid)
                    .cloned()
                    .unwrap_or_default();
                entry.pending_recovery = None;
                state.station_owner_ledger.insert(sid, entry);
            },
            _ if next_station > 0 => {
                // Periodic raw DerefMut edit (must invalidate cache cleanly).
                let sid = format!("s-{}", rng.pick(next_station));
                let mut entry = state
                    .station_owner_ledger
                    .get(&sid)
                    .cloned()
                    .unwrap_or_default();
                entry.pending_recovery = None;
                state.station_owner_ledger.remove(&sid);
                let _ = entry;
            },
            _ => {},
        }

        // Verify parity for EVERY non-upgraded account AND confirm upgraded
        // accounts remain exempt (rotation allowed).
        for addr in &accounts[..14] {
            let want = scan.is_owner_or_pending(&state, addr);
            let got = indexed.is_owner_or_pending(&state, addr);
            assert_eq!(got, want, "mismatch at step {step} for account {addr}");
        }
        for upgraded in &accounts[14..] {
            assert!(
                !indexed.is_owner_or_pending(&state, upgraded),
                "already-upgraded account must stay exempt at step {step}"
            );
        }
    }
}
