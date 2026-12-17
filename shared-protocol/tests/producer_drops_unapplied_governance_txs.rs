//! Producer selection: a governance-routed transaction (a transparent
//! transfer here) that the block's own governance batch would drop is not
//! packed into the block, and it leaves the mempool.
//!
//! The block apply keeps such a transaction in the body but applies nothing
//! for it, so it costs its sender nothing. This is selection policy only: a
//! peer's block that still carries one stays valid.
//!
//! Run from core4:
//!   cargo test -p wrfcoin-shared-protocol --test producer_drops_unapplied_governance_txs

use std::sync::Arc;

use tokio::sync::RwLock;
use wrfcoin_shared_protocol::blockchain::chain::Blockchain;
use wrfcoin_shared_protocol::blockchain::transaction::{
    Transaction, TransactionInput, TransactionOutput, TransactionType, TransparentTransferPayload,
};
use wrfcoin_shared_protocol::crypto::hash::hash_string;
use wrfcoin_shared_protocol::common::types::{Address, Balance};
use wrfcoin_shared_protocol::config::settings::Config;
use wrfcoin_shared_protocol::consensus::proof_of_publishing::ProofOfPublishing;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::mempool::pool::Mempool;

const NEXT_HEIGHT: u64 = 10;

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).expect("32-byte ed25519 seed")
}

fn address(sk: &PrivateKey) -> Address {
    Address::from_public_key(&PublicKey::from_private_key(sk))
}

fn signed_transfer(sk: &PrivateKey, to: Address, amount: u64, nonce: u64, fee: u64) -> Transaction {
    let from = address(sk);
    let mut payload = TransparentTransferPayload {
        from: from.to_hex(),
        to: to.to_hex(),
        amount,
        transparent_opt_out: true,
        opt_out_audit_tag: None,
        auth_pubkey: None,
        auth_signature: None,
        authority: None,
        authority_signature: None,
        passkey_auth: None,
        session_key_auth: None,
        sponsorship: None,
    };
    payload.sign_authorization(sk, nonce);
    // Same placeholder input/output shape the session-key transfer tests use.
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string(&format!("{from}-{nonce}-{fee}")),
            vout: 0,
            signature: None,
            public_key: Some(payload.from.clone()),
            coinbase_data: None,
        }],
        vec![TransactionOutput {
            amount: 0,
            address: payload.from.clone(),
            script: "OP_TRUE".to_string(),
            nft_data: None,
        }],
    );
    tx.tx_type = TransactionType::Transfer;
    tx.sender_address = from;
    tx.recipient_address = Some(to);
    tx.amount = amount;
    tx.nonce = nonce;
    tx.fee = fee;
    tx.data = Some(serde_json::to_string(&payload).unwrap());
    tx.set_id();
    tx
}

#[tokio::test]
async fn a_transfer_the_block_would_not_apply_is_not_packed_and_is_evicted() {
    let funded = key(0x41);
    let unfunded = key(0x42);
    let recipient = Address([0xBB; 20]);

    let mut chain = Blockchain::default();
    chain.height = NEXT_HEIGHT - 1;
    chain
        .state
        .create_account(address(&funded), Balance::new(1_000_000));
    let chain = Arc::new(RwLock::new(chain));
    let mempool = Arc::new(RwLock::new(Mempool::new(&Config::default())));

    let honest = signed_transfer(&funded, recipient, 100, 0, 10_000);
    // No account, no balance, a much larger declared fee: first by fee.
    let junk = signed_transfer(&unfunded, recipient, 1_000, 0, 10_000_000);
    {
        let mut pool = mempool.write().await;
        for tx in [&honest, &junk] {
            pool.add_transaction_with_signing_keys_at_height(tx.clone(), None, Some(NEXT_HEIGHT))
                .expect("a correctly signed transfer is admitted (admission checks no balance)");
        }
    }

    let mut pop = ProofOfPublishing::new(1, 60, 0, 64);
    pop.declare_no_genesis_oracles();
    let block = pop
        .create_next_block(chain.clone(), mempool.clone(), "wrf-unapplied-governance-miner")
        .await
        .expect("the producer seals a block");
    assert_eq!(block.height, NEXT_HEIGHT);

    let mined: Vec<_> = block.transactions.iter().filter_map(|t| t.id).collect();
    assert!(
        mined.contains(&honest.id.unwrap()),
        "the applicable transfer is mined"
    );
    assert!(
        !mined.contains(&junk.id.unwrap()),
        "a transfer that applies nothing must not be packed"
    );
    let pool = mempool.read().await;
    assert!(!pool.contains(&junk.id.unwrap()), "and it is evicted");
    assert!(!pool.contains(&honest.id.unwrap()), "the mined transfer left the pool");

    // The honest transfer really applied.
    let c = chain.read().await;
    assert_eq!(
        c.state.get_account(&recipient).map(|a| a.balance.into_inner()),
        Some(100)
    );
}
