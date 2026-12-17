//! Shared PKCS#11 HSM CLI flags for offline mainnet service signers
//! (`station registrar-sign` and `node bond admit`).
//!
//! Reuses `shared-protocol`'s production PKCS#11 signer (`Pkcs11Signer::new`)
//! behind `--features hsm`. Without `--features hsm`, supplying any HSM flag
//! fails cleanly and never falls back to a software key file.

use anyhow::{Result, ensure};
use clap::Args;
use std::path::PathBuf;
use wrfcoin_shared_protocol::crypto::signer::BlockSigner;

/// Default environment variable holding the PKCS#11 user PIN.
#[cfg_attr(not(feature = "hsm"), allow(dead_code))]
pub const DEFAULT_HSM_PIN_ENV: &str = "WRFCOIN_HSM_PIN";

#[derive(Args, Clone, Debug, Default)] // secret-leak-ok: holds only public PKCS#11 module/token/key labels and an env-var NAME, never PIN or key bytes
pub struct Pkcs11SignerArgs {
    /// PKCS#11 shared library path (e.g. `/usr/lib/softhsm/libsofthsm2.so`).
    /// Requires a binary built with `--features hsm`.
    #[clap(long)]
    pub pkcs11_module: Option<PathBuf>,

    /// PKCS#11 token label holding the signing key.
    #[clap(long)]
    pub token_label: Option<String>,

    /// PKCS#11 object label (`CKA_LABEL`) of the ed25519 signing key.
    #[clap(long)]
    pub key_label: Option<String>,

    /// Environment variable name holding the PKCS#11 user PIN (never the PIN
    /// itself). Defaults to `WRFCOIN_HSM_PIN`.
    #[clap(long)]
    pub pin_env: Option<String>,
}

impl Pkcs11SignerArgs {
    /// True if any PKCS#11 HSM CLI flag was supplied.
    pub fn any_specified(&self) -> bool {
        self.pkcs11_module.is_some()
            || self.token_label.is_some()
            || self.key_label.is_some()
            || self.pin_env.is_some()
    }

    /// Validate that all required PKCS#11 flags are present and non-empty.
    #[cfg_attr(not(feature = "hsm"), allow(dead_code))]
    pub fn validate_complete(&self) -> Result<(String, String, String, String)> {
        let module = self
            .pkcs11_module
            .as_ref()
            .map(|p| p.to_string_lossy().trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("--pkcs11-module is required for PKCS#11 HSM signing"))?;
        let token = self
            .token_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("--token-label is required for PKCS#11 HSM signing"))?;
        let key = self
            .key_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("--key-label is required for PKCS#11 HSM signing"))?;
        let pin_env = self
            .pin_env
            .as_deref()
            .map(str::trim)
            .unwrap_or(DEFAULT_HSM_PIN_ENV);
        ensure!(
            !pin_env.is_empty(),
            // secret-leak-ok: fixed error text naming only the CLI flag
            "--pin-env must name a non-empty environment variable"
        );
        Ok((
            module,
            token.to_string(),
            key.to_string(),
            pin_env.to_string(),
        ))
    }

    /// Resolve a production PKCS#11 signer through `shared-protocol`'s existing
    /// `--features hsm` path (`Pkcs11Signer::new`). Without `--features hsm`,
    /// always returns a clear error and never falls back to a software key.
    pub fn build_signer(&self) -> Result<Box<dyn BlockSigner>> {
        #[cfg(not(feature = "hsm"))]
        {
            anyhow::bail!(
                "this binary was built without --features hsm; rebuild wrfcoin_cli with \
                 --features hsm to sign with a PKCS#11 HSM token"
            );
        }
        #[cfg(feature = "hsm")]
        {
            let (module_path, token_label, key_label, pin_env) = self.validate_complete()?;
            use wrfcoin_shared_protocol::crypto::signer::{Pkcs11Config, Pkcs11Signer};
            let signer = Pkcs11Signer::new(Pkcs11Config {
                module_path,
                token_label,
                key_label,
                pubkey_label: None,
                pin_env,
                key_label_var: None,
                pubkey_label_var: None,
            })?;
            Ok(Box::new(signer))
        }
    }
}
