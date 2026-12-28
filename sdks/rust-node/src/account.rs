use std::fmt;

use bip39::{Language, Mnemonic};
use ed25519_dalek::{Signer, SigningKey};
use hmac::{Hmac, Mac};
use sha2::Sha512;
use sha3::{Digest, Sha3_256};
use zeroize::Zeroizing;

use crate::error::{Error, Result, invalid};

/// `0x` and the first 20 bytes of SHA3-256 of the ed25519 public key.
pub fn address_from_public_key(public_key: &[u8; 32]) -> String {
    format!("0x{}", hex::encode(&Sha3_256::digest(public_key)[..20]))
}

/// A new 12-word recovery phrase from the system's secure random source.
pub fn new_recovery_phrase() -> Result<String> {
    let mut entropy = Zeroizing::new([0u8; 16]);
    getrandom::fill(entropy.as_mut())
        .map_err(|error| Error::InvalidInput(format!("no secure random source: {error}")))?;
    Mnemonic::from_entropy(entropy.as_ref())
        .map(|phrase| phrase.to_string())
        .map_err(|error| Error::InvalidInput(error.to_string()))
}

/// A key held in this process only. Nothing returns it or sends it anywhere, and it is
/// overwritten in memory when the account is dropped.
pub struct Account {
    key: SigningKey,
    address: String,
}

impl Account {
    /// The same account the WRFCoin web and phone wallets open from this phrase.
    pub fn from_recovery_phrase(phrase: &str, passphrase: &str) -> Result<Self> {
        let words = Zeroizing::new(
            phrase
                .to_lowercase()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        );
        // Checks the checksum. Without that a mistyped word would silently open a different,
        // empty account. The library's error can name the word, so it is not passed on.
        let Ok(mnemonic) = Mnemonic::parse_in(Language::English, words.as_str()) else {
            return invalid("not a valid recovery phrase");
        };
        let seed = Zeroizing::new(mnemonic.to_seed(passphrase));
        let mut mac = Hmac::<Sha512>::new_from_slice(b"ed25519 seed")
            .map_err(|error| Error::InvalidInput(error.to_string()))?;
        mac.update(seed.as_ref());
        let master = Zeroizing::new(<[u8; 64]>::from(mac.finalize().into_bytes()));
        let mut secret = Zeroizing::new([0u8; 32]);
        secret.copy_from_slice(&master[..32]);
        Ok(Self::from_secret(&secret))
    }

    /// From a 32-byte ed25519 seed as 64 hex digits.
    pub fn from_secret_hex(secret_hex: &str) -> Result<Self> {
        let mut secret = Zeroizing::new([0u8; 32]);
        if hex::decode_to_slice(secret_hex, secret.as_mut()).is_err() {
            return invalid("a secret key is 64 hex digits");
        }
        Ok(Self::from_secret(&secret))
    }

    fn from_secret(secret: &[u8; 32]) -> Self {
        let key = SigningKey::from_bytes(secret);
        let address = address_from_public_key(key.verifying_key().as_bytes());
        Account { key, address }
    }

    /// `0x` and 40 lowercase hex digits.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// 64 hex digits.
    pub fn public_key(&self) -> String {
        hex::encode(self.key.verifying_key().as_bytes())
    }

    /// The ed25519 signature of `message` as 128 hex digits.
    pub fn sign(&self, message: &[u8]) -> String {
        hex::encode(self.key.sign(message).to_bytes())
    }
}

/// Shows the address only.
impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Account")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}
