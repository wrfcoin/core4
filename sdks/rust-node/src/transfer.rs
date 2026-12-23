use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::account::Account;
use crate::error::{Result, invalid};
use crate::network::Network;

const DOMAIN: &[u8] = b"wrfcoin_transparent_transfer_auth_v2";

/// Everything the signature covers. `amount` is in base units (1 WRF = 100000000).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    /// The chain the signature is valid on.
    pub network: Network,
    /// Sender address.
    pub from: String,
    /// Recipient address.
    pub to: String,
    /// Base units.
    pub amount: u64,
    /// Must equal the sender account's current nonce.
    pub nonce: u64,
}

/// A transfer anyone may post, for the sender's account only. It holds no secret.
///
/// Store it as JSON before you submit, to be able to settle it after a crash. Every WRFCoin kit
/// writes and reads the same form, with amounts as decimal text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(missing_docs)]
pub struct SignedTransfer {
    pub from: String,
    pub to: String,
    #[serde(with = "decimal")]
    pub amount: u64,
    #[serde(with = "decimal")]
    pub nonce: u64,
    pub transparent_opt_out: bool,
    pub auth_pubkey: String,
    pub auth_signature: String,
    /// Not signed. The node refuses the transfer if the chain now charges more than this.
    #[serde(default, with = "optional", skip_serializing_if = "Option::is_none")]
    pub fee: Option<u64>,
    /// Not sent. The chain height at the quote: this transfer can only be in a later block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quoted_at_height: Option<u64>,
}

impl SignedTransfer {
    /// The JSON body of `POST /transactions/submit`.
    pub(crate) fn body(&self) -> Result<Value> {
        check_address(&self.from, "from")?;
        check_address(&self.to, "to")?;
        let mut body = json!({
            "from": self.from,
            "to": self.to,
            "amount": self.amount,
            "nonce": self.nonce.to_string(),
            "transparent_opt_out": self.transparent_opt_out,
            "auth_pubkey": self.auth_pubkey,
            "auth_signature": self.auth_signature,
        });
        if let Some(fee) = self.fee {
            body["fee"] = json!(fee);
        }
        Ok(body)
    }
}

/// An unsigned 64-bit number in its one plain spelling. `parse` alone also takes `+7` and `007`.
pub(crate) fn exact_integer(text: &str) -> Option<u64> {
    text.parse()
        .ok()
        .filter(|number: &u64| number.to_string() == text)
}

mod decimal {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(value: &u64, to: S) -> Result<S::Ok, S::Error> {
        to.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<u64, D::Error> {
        super::exact_integer(&String::deserialize(from)?)
            .ok_or_else(|| D::Error::custom("not a whole number, as text"))
    }
}

mod optional {
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &Option<u64>, to: S) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => super::decimal::serialize(value, to),
            None => to.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Option<u64>, D::Error> {
        super::decimal::deserialize(from).map(Some)
    }
}

pub(crate) fn check_address(value: &str, name: &str) -> Result<()> {
    // The exact string is signed, so a differently written address would be a different message.
    let hex = value.strip_prefix("0x").unwrap_or_default();
    if hex.len() == 40 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Ok(());
    }
    invalid(format!(
        "{name} must be 0x followed by 40 lowercase hex digits"
    ))
}

/// The exact bytes the node verifies, core4's `transparent_transfer_authorization_message`.
pub fn transfer_message(transfer: &Transfer) -> Result<Vec<u8>> {
    let mut message = DOMAIN.to_vec();
    let network = &transfer.network;
    for text in [
        &network.chain_id,
        &network.network_id,
        &transfer.from,
        &transfer.to,
    ] {
        let Ok(length) = u32::try_from(text.len()) else {
            return invalid("a signed text is too long");
        };
        message.extend(length.to_le_bytes());
        message.extend(text.as_bytes());
    }
    message.extend(transfer.amount.to_le_bytes());
    message.extend(transfer.nonce.to_le_bytes());
    Ok(message)
}

/// Sign locally. Works offline. Read the nonce first and the height after it.
pub fn sign_transfer(
    transfer: &Transfer,
    account: &Account,
    fee: Option<u64>,
    quoted_at_height: Option<u64>,
) -> Result<SignedTransfer> {
    check_address(&transfer.from, "from")?;
    check_address(&transfer.to, "to")?;
    if transfer.from != account.address() {
        return invalid("this account is not the sender");
    }
    if transfer.amount == 0 {
        return invalid("amount must be positive");
    }
    Ok(SignedTransfer {
        from: transfer.from.clone(),
        to: transfer.to.clone(),
        amount: transfer.amount,
        nonce: transfer.nonce,
        transparent_opt_out: true,
        auth_pubkey: account.public_key(),
        auth_signature: account.sign(&transfer_message(transfer)?),
        fee,
        quoted_at_height,
    })
}
