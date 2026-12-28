pub mod abstraction;
/// Per-account authorization dispatch (#2168).
pub mod authorization;
/// Canonical subjects only; native transaction routing is not yet enabled.
pub mod native_smart_accounts;
pub mod passkey;
/// A passkey wallet owns a station (unscheduled `passkey_station_owner`).
pub mod passkey_station;
pub mod paymaster;
pub mod recovery;
pub mod security_key;
/// Chain-enforced send allowlist (unscheduled `send_allowlist`).
pub mod send_allowlist;
pub mod session_keys;
/// On-chain account post-quantum upgrade (`TransactionType::TaggedKeyUpgrade`)
/// and hybrid spend proofs (`tagged_key_auth`, Stage 2B).
pub mod tagged_key;
/// Station-owner verification for hybrid PQ (`AuthorizationRule::TaggedKey`) accounts.
pub mod tagged_key_station;
