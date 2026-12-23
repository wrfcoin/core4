/// The chain a signature is bound to. A signature for one chain is worthless on another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    /// Chain id, for example `888`.
    pub chain_id: String,
    /// Network id, for example `testnet`.
    pub network_id: String,
    /// 64 hex digits. When set, a node reporting another genesis is refused.
    pub genesis_hash: Option<String>,
}

impl Network {
    /// The public testnet, as pinned in `packaging/windows/chain-888.conf`.
    pub fn testnet_888() -> Self {
        Network {
            chain_id: "888".into(),
            network_id: "testnet".into(),
            genesis_hash: Some(
                // The public genesis hash.
                "553a3758386d9631037d7469686acb4a121ced81dcf5cde256e2d05667c5f332".into(), // pragma: allowlist secret
            ),
        }
    }
}
