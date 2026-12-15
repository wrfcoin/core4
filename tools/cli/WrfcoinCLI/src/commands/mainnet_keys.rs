//! Offline CLI view only. Never install a consensus authority from a CLI file.
use std::{path::Path, sync::OnceLock};
use anyhow::{Result, ensure};
use wrfcoin_shared_protocol::{
    blockchain::block::Block,
    crypto::{chain_binding::{ChainIdentity, SigningProtocolVersion}, mainnet},
};

struct Pins {
    hash: String,
    registrar: String,
    admission: String,
}

static PINS: OnceLock<Pins> = OnceLock::new();

fn verify(block: &Block, expected: &str) -> Result<Pins> {
    let id = ChainIdentity::new(mainnet::CHAIN_ID, "mainnet");
    ensure!(block.height == 1 && block.metadata.get("chain_id") == Some(&id.chain_id)
        && block.metadata.get("network_id") == Some(&id.network_id), "expected block 1 of 111/mainnet");
    let hash = block.calculate_hash_for(SigningProtocolVersion::V2, Some(&id));
    ensure!(hash.to_hex() == expected && block.hash.is_none_or(|h| h == hash),
        "mainnet block does not match the independent hash");
    mainnet::validate_genesis(block).map_err(anyhow::Error::msg)?;
    Ok(Pins {
        hash: expected.into(),
        registrar: block.metadata[mainnet::REGISTRAR_KEYS].clone(),
        admission: block.metadata[mainnet::ADMISSION_KEYS].clone(),
    })
}

pub fn load(path: &Path, expected: &str) -> Result<()> {
    let block = serde_json::from_reader(std::fs::File::open(path)?)?;
    PINS.set(verify(&block, expected)?).map_err(|_| anyhow::anyhow!("mainnet keys already loaded"))
}

/// None means no file was loaded. A mismatched hash yields an empty
/// set so a command cannot fall back to historical pins for another chain.
pub(super) fn admission(hash: &str) -> Option<Vec<String>> {
    PINS.get().map(|pins| {
        if pins.hash == hash { vec![pins.admission.clone()] } else { Vec::new() }
    })
}

pub(super) fn registrar(hash: &str) -> Option<&'static str> {
    PINS.get().filter(|p| p.hash == hash).map(|p| p.registrar.as_str())
}

#[cfg(test)]
#[path = "../../../../../shared-protocol/tests/common/mainnet_fixture.rs"]
mod fixture;

#[test]
fn mainnet_block_file_requires_the_published_hash_and_valid_service_keys() {
    let mut block = fixture::genesis();
    let hash = block.calculate_hash_for(SigningProtocolVersion::V2, Some(&ChainIdentity::new("111", "mainnet")));
    let pins = verify(&block, &hash.to_hex()).unwrap();
    assert_eq!(pins.admission, fixture::test_public(3));
    assert_eq!(pins.registrar, fixture::test_public(2));
    assert!(verify(&block, &"00".repeat(32)).is_err());
    block.metadata.insert(mainnet::REGISTRAR_KEYS.into(), fixture::test_public(9));
    assert!(verify(&block, &hash.to_hex()).is_err());
}
