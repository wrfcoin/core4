//! The governance signer of the offline signing commands (`governance
//! schedule-extension sign`, `producer-set sign`, `upgrade-notice sign` and
//! `oracle build-registrations`): a key file, or a PKCS#11 token.
//!
//! Exactly one of the two must be named. A token that fails never falls back
//! to a file, and both go through the same signing call, so every check a
//! command runs applies to both.

use super::hsm_args::Pkcs11SignerArgs;
use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::Args;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey, Signature};
use wrfcoin_shared_protocol::crypto::signer::{BlockSigner, SignerProvenance};

#[derive(Args, Clone, Debug, Default)] // secret-leak-ok: holds only a key-file PATH, public PKCS#11 labels, an env-var NAME and a public key
pub struct GovernanceSignerArgs {
    /// File holding the governance private key hex. Give either this or the
    /// PKCS#11 options (`--pkcs11-module`, `--token-label`, `--key-label`),
    /// not both.
    #[clap(long)]
    pub governance_key: Option<PathBuf>,

    #[clap(flatten)]
    pub hsm: Pkcs11SignerArgs,

    /// Governance public key (hex) the signer must have. If the key file or
    /// token holds a different key, nothing is signed.
    #[clap(long)]
    pub expected_pubkey: Option<String>,
}

impl GovernanceSignerArgs {
    #[cfg(test)]
    pub fn from_key_file(path: PathBuf) -> Self {
        Self {
            governance_key: Some(path),
            ..Self::default()
        }
    }

    /// Refuse a wrong combination of options before any input is read.
    pub fn check(&self) -> Result<()> {
        match (self.governance_key.is_some(), self.hsm.any_specified()) {
            (true, true) => bail!(
                "give either --governance-key or the PKCS#11 options (--pkcs11-module, \
                 --token-label, --key-label), not both"
            ),
            (false, false) => bail!(
                "no governance signer: give --governance-key <FILE>, or --pkcs11-module, \
                 --token-label and --key-label for a PKCS#11 token"
            ),
            (false, true) if cfg!(feature = "hsm") => {
                self.hsm.validate_complete()?;
            },
            _ => {},
        }
        self.expected()?;
        Ok(())
    }

    fn expected(&self) -> Result<Option<PublicKey>> {
        self.expected_pubkey
            .as_deref()
            .map(|raw| {
                PublicKey::from_hex(raw.trim())
                    .map_err(|err| anyhow!("--expected-pubkey is not an ed25519 public key: {err}"))
            })
            .transpose()
    }

    /// Open the key file or the token.
    pub fn load(&self) -> Result<CheckedSigner> {
        self.check()?;
        let inner: Box<dyn BlockSigner> = match &self.governance_key {
            Some(path) => Box::new(KeyFileSigner::new(read_governance_key(path)?, path)),
            None => self.hsm.build_signer()?,
        };
        let public_key = inner.public_key();
        if let Some(expected) = self.expected()? {
            ensure!(
                public_key.as_bytes() == expected.as_bytes(),
                "the governance signer holds public key {}, not the expected {}; nothing signed",
                public_key.to_hex(),
                expected.to_hex()
            );
        }
        Ok(CheckedSigner { inner, public_key })
    }
}

/// A file holding the governance private key hex.
fn read_governance_key(path: &Path) -> Result<PrivateKey> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read governance key {}", path.display()))?;
    PrivateKey::from_hex(raw.trim())
        .map_err(|err| anyhow!("governance key at {} is not valid: {err}", path.display()))
}

/// The loaded governance signer. Every signature is verified against its
/// public key before it is returned, so a faulty token cannot put a bad
/// signature into an artifact.
#[derive(Debug)]
pub struct CheckedSigner {
    inner: Box<dyn BlockSigner>,
    public_key: PublicKey,
}

impl BlockSigner for CheckedSigner {
    fn sign(&self, payload: &[u8]) -> Result<Signature> {
        let signature = self.inner.sign(payload)?;
        ensure!(
            self.public_key.verify(payload, &signature),
            "the signature from {} does not verify under its public key {}; nothing written",
            self.inner.provenance(),
            self.public_key.to_hex()
        );
        Ok(signature)
    }

    fn public_key(&self) -> PublicKey {
        self.public_key.clone()
    }

    fn provenance(&self) -> &SignerProvenance {
        self.inner.provenance()
    }
}

/// The key-file half of [`GovernanceSignerArgs`].
pub struct KeyFileSigner {
    key: PrivateKey,
    provenance: SignerProvenance,
}

impl KeyFileSigner {
    pub fn new(key: PrivateKey, path: &Path) -> Self {
        Self {
            key,
            provenance: SignerProvenance::KeyFile {
                path: path.display().to_string(),
            },
        }
    }
}

impl fmt::Debug for KeyFileSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never the key.
        f.debug_struct("KeyFileSigner")
            .field("provenance", &self.provenance)
            .finish_non_exhaustive()
    }
}

impl BlockSigner for KeyFileSigner {
    fn sign(&self, payload: &[u8]) -> Result<Signature> {
        Ok(self.key.sign(payload))
    }

    fn public_key(&self) -> PublicKey {
        PublicKey::from_private_key(&self.key)
    }

    fn provenance(&self) -> &SignerProvenance {
        &self.provenance
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(seed: u8) -> PrivateKey {
        PrivateKey::from_bytes(&[seed; 32]).unwrap()
    }

    fn token_args() -> Pkcs11SignerArgs {
        Pkcs11SignerArgs {
            pkcs11_module: Some("/nonexistent/pkcs11.so".into()),
            token_label: Some("token".into()),
            key_label: Some("key".into()),
            ..Default::default()
        }
    }

    /// A signer whose token answers with another key's signature.
    #[derive(Debug)]
    struct FaultySigner(SignerProvenance);
    impl BlockSigner for FaultySigner {
        fn sign(&self, payload: &[u8]) -> Result<Signature> {
            Ok(key(2).sign(payload))
        }
        fn public_key(&self) -> PublicKey {
            PublicKey::from_private_key(&key(1))
        }
        fn provenance(&self) -> &SignerProvenance {
            &self.0
        }
    }

    #[test]
    fn a_signature_that_does_not_verify_is_refused() {
        let inner = Box::new(FaultySigner(SignerProvenance::Pkcs11 {
            module_path: "module".into(),
            token_label: "token".into(),
            key_label: "key".into(),
        }));
        let public_key = inner.public_key();
        let err = CheckedSigner { inner, public_key }.sign(b"payload").unwrap_err();
        assert!(err.to_string().contains("does not verify"), "{err}");
    }

    #[test]
    fn exactly_one_signer_must_be_named() {
        let neither = GovernanceSignerArgs::default();
        assert!(neither.load().unwrap_err().to_string().contains("no governance signer"));

        // Any single PKCS#11 option counts, so a stray one is not ignored.
        for hsm in [
            token_args(),
            Pkcs11SignerArgs { pin_env: Some("SOME_PIN".into()), ..Default::default() },
            Pkcs11SignerArgs { pubkey_label: Some("public".into()), ..Default::default() },
        ] {
            let both = GovernanceSignerArgs {
                governance_key: Some("governance.key".into()),
                hsm,
                expected_pubkey: None,
            };
            assert!(both.load().unwrap_err().to_string().contains("not both"));
        }
    }

    /// A PIN typed into `--pin-env` is refused without being repeated.
    #[test]
    fn a_pin_given_as_the_variable_name_is_not_echoed() {
        for pin in ["48151623", "has space", "s3cret!"] {
            let args = Pkcs11SignerArgs { pin_env: Some(pin.into()), ..token_args() };
            let err = args.validate_complete().unwrap_err().to_string();
            assert!(err.contains("NAME of an environment variable"), "{err}");
            assert!(!err.contains(pin), "the rejected value was repeated"); // secret-leak-ok: asserts a made-up value is ABSENT; fixed message
        }
        assert!(token_args().validate_complete().is_ok()); // secret-leak-ok: option labels only, no value printed
    }
}
