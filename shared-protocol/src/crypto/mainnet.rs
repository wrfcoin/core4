//! Native mainnet identity. Both fields are opaque strings.
pub const CHAIN_ID: &str = "111";

pub fn matches(chain: &str, network: &str) -> bool {
    chain == CHAIN_ID && network == "mainnet"
}

/// Neither half of the native mainnet identity may select another policy.
pub fn validate_identity(chain: &str, network: &str) -> Result<(), String> {
    if (network == "mainnet") != (chain == CHAIN_ID) {
        return Err(format!("mainnet requires the exact chain ID {CHAIN_ID} and network mainnet"));
    }
    Ok(())
}
