//! Offline CLI view only. Never install a consensus authority from a CLI file.
use std::{path::Path, sync::OnceLock};
use anyhow::{Context, Result, anyhow, ensure};
use wrfcoin_shared_protocol::{
    blockchain::block::Block,
    crypto::{chain_binding::{ChainIdentity, SigningProtocolVersion}, mainnet},
};

#[derive(Debug, Clone)]
pub(super) struct VerifiedPins {
    pub hash: String,
    pub registrar: String,
    pub governance: String,
    pub admission: String,
}

static PINS: OnceLock<VerifiedPins> = OnceLock::new();

fn verify(block: &Block, expected: &str) -> Result<VerifiedPins> {
    let expected = expected.trim();
    let id = ChainIdentity::new(mainnet::CHAIN_ID, "mainnet");
    ensure!(block.height == 1 && block.metadata.get("chain_id") == Some(&id.chain_id)
        && block.metadata.get("network_id") == Some(&id.network_id), "expected block 1 of 111/mainnet");
    let hash = block.calculate_hash_for(SigningProtocolVersion::V2, Some(&id));
    ensure!(hash.to_hex() == expected && block.hash.is_none_or(|h| h == hash),
        "mainnet block does not match the independent hash");
    mainnet::validate_genesis(block).map_err(anyhow::Error::msg)?;
    Ok(VerifiedPins {
        hash: expected.into(),
        registrar: block.metadata[mainnet::REGISTRAR_KEYS].clone(),
        governance: block.metadata
            .get(wrfcoin_shared_protocol::crypto::chain_binding::GENESIS_GOVERNANCE_KEYS_KEY)
            .ok_or_else(|| anyhow!("missing Mainnet governance key"))?.clone(),
        admission: block.metadata[mainnet::ADMISSION_KEYS].clone(),
    })
}

pub(super) fn verify_file(path: &Path, expected: &str) -> Result<VerifiedPins> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("cannot open mainnet block-one file {}", path.display()))?;
    let block: Block = serde_json::from_reader(file)
        .with_context(|| format!("cannot parse mainnet block-one JSON {}", path.display()))?;
    verify(&block, expected)
}

pub fn load(path: &Path, expected: &str) -> Result<()> {
    let pins = verify_file(path, expected)?;
    PINS.set(pins).map_err(|_| anyhow!("mainnet keys already loaded"))
}

/// Only a verified Mainnet block may supply the offline governance authority.
pub(super) fn station_governance() -> Result<&'static str> {
    PINS.get().map(|p| p.governance.as_str())
        .ok_or_else(|| anyhow!("supply top-level --mainnet-block-one and --mainnet-block-hash"))
}

/// None means no file was loaded. A mismatched hash yields an empty
/// set so a command cannot fall back to historical pins for another chain.
pub(super) fn admission(hash: &str) -> Option<Vec<String>> {
    PINS.get().map(|pins| {
        if pins.hash == hash { vec![pins.admission.clone()] } else { Vec::new() }
    })
}

#[allow(dead_code)]
pub(super) fn registrar(hash: &str) -> Option<&'static str> {
    PINS.get().filter(|p| p.hash == hash).map(|p| p.registrar.as_str())
}

/// Resolve mainnet `station_registrar_keys` strictly from a verified block-one
/// file (either passed to the subcommand via `--mainnet-block-one` and verified
/// against `genesis_hash`, or pre-loaded via top-level `--mainnet-block-one` +
/// `--mainnet-block-hash`). Never consults compiled-in testnet pins.
pub(super) fn resolve_registrar_key(
    block_one_file: Option<&Path>,
    genesis_hash: &str,
) -> Result<String> {
    let genesis = genesis_hash.trim();
    if let Some(path) = block_one_file {
        let pins = verify_file(path, genesis)?;
        if let Some(global) = PINS.get() {
            ensure!(
                global.hash == pins.hash && global.registrar == pins.registrar,
                "subcommand --mainnet-block-one disagrees with top-level --mainnet-block-one"
            );
        }
        return Ok(pins.registrar);
    }
    let global = PINS.get().ok_or_else(|| {
        anyhow!(
            "mainnet requires a verified block-one file: pass --mainnet-block-one <file> \
             (or top-level --mainnet-block-one <file> --mainnet-block-hash <hash>)"
        )
    })?;
    ensure!(
        global.hash == genesis,
        "loaded mainnet block-one hash does not match --genesis-hash"
    );
    Ok(global.registrar.clone())
}

/// Resolve the mainnet governance key strictly from a verified block one, given
/// as `--mainnet-block-one` + `--genesis-hash` or pre-loaded at top level.
pub(super) fn resolve_governance_key(
    block_one_file: Option<&Path>,
    genesis_hash: Option<&str>,
) -> Result<String> {
    let expected = genesis_hash.map(str::trim).filter(|s| !s.is_empty());
    if let Some(path) = block_one_file {
        let expected =
            expected.ok_or_else(|| anyhow!("--genesis-hash is required with --mainnet-block-one"))?;
        let pins = verify_file(path, expected)?;
        if let Some(global) = PINS.get() {
            ensure!(
                global.hash == pins.hash,
                "subcommand --mainnet-block-one disagrees with top-level --mainnet-block-one"
            );
        }
        return Ok(pins.governance);
    }
    let global = PINS.get().ok_or_else(|| {
        anyhow!(
            "mainnet requires a verified block-one file: pass --mainnet-block-one <file> \
             --genesis-hash <hash> (or top-level --mainnet-block-one <file> --mainnet-block-hash <hash>)"
        )
    })?;
    ensure!(
        expected.is_none_or(|hash| hash == global.hash),
        "loaded mainnet block-one hash does not match --genesis-hash"
    );
    Ok(global.governance.clone())
}

/// Resolve mainnet `bond_admission_keys` strictly from a verified block-one
/// file (either passed via `--mainnet-block-one` + `--genesis-hash`, or
/// pre-loaded via top-level `--mainnet-block-one` + `--mainnet-block-hash`),
/// requiring the verified block-one hash to equal `packet_genesis_hash`.
/// Never consults compiled-in testnet pins.
pub(super) fn resolve_admission_key(
    block_one_file: Option<&Path>,
    expected_hash: Option<&str>,
    packet_genesis_hash: &str,
) -> Result<String> {
    if let Some(path) = block_one_file {
        let expected = expected_hash
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("--genesis-hash is required with --mainnet-block-one"))?;
        let pins = verify_file(path, expected)?;
        ensure!(
            pins.hash == packet_genesis_hash,
            "verified mainnet block-one hash does not match the packet's genesis hash"
        );
        if let Some(global) = PINS.get() {
            ensure!(
                global.hash == pins.hash && global.admission == pins.admission,
                "subcommand --mainnet-block-one disagrees with top-level --mainnet-block-one"
            );
        }
        return Ok(pins.admission);
    }
    let global = PINS.get().ok_or_else(|| {
        anyhow!(
            "mainnet requires a verified block-one file: pass --mainnet-block-one <file> \
             --genesis-hash <hash> (or top-level --mainnet-block-one <file> --mainnet-block-hash <hash>)"
        )
    })?;
    ensure!(
        global.hash == packet_genesis_hash,
        "loaded mainnet block-one hash does not match the packet's genesis hash"
    );
    Ok(global.admission.clone())
}

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../../../../shared-protocol/tests/common/mainnet_fixture.rs"]
pub(super) mod fixture;

#[test]
fn mainnet_block_file_requires_the_published_hash_and_valid_service_keys() {
    let mut block = fixture::genesis();
    let hash = block.calculate_hash_for(SigningProtocolVersion::V2, Some(&ChainIdentity::new("111", "mainnet")));
    let pins = verify(&block, &hash.to_hex()).unwrap();
    assert_eq!(pins.admission, fixture::test_public(3));
    assert_eq!(pins.registrar, fixture::test_public(2));
    assert_eq!(pins.governance, fixture::test_public(1));
    assert!(verify(&block, &"00".repeat(32)).is_err());
    let field = wrfcoin_shared_protocol::crypto::chain_binding::GENESIS_GOVERNANCE_KEYS_KEY;
    for extra in [None, Some(format!("{},{}", fixture::test_public(1), fixture::test_public(9)))] {
        let mut malformed = block.clone();
        malformed.metadata.remove(field);
        if let Some(value) = extra { malformed.metadata.insert(field.into(), value); }
        let actual = malformed.calculate_hash_for(SigningProtocolVersion::V2, Some(&ChainIdentity::new("111","mainnet")));
        assert!(verify(&malformed, &actual.to_hex()).is_err());
    }
    block.metadata.insert(mainnet::REGISTRAR_KEYS.into(), fixture::test_public(9));
    assert!(verify(&block, &hash.to_hex()).is_err());
}
