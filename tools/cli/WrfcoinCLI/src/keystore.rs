//! Passphrase-encrypted CLI keystore envelope (version 1).
//!
//! Uses Argon2id (RFC 9106) for memory-hard key derivation and ChaCha20-Poly1305
//! AEAD with unambiguous length-prefixed AAD binding `(domain, version, kdf
//! parameters, salt, address)`. Never accepts passphrases via CLI arguments or
//! environment variables.

use crate::crypto::WrfKeyPair;
use anyhow::{Context, Result, anyhow, ensure};
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{
    ChaCha20Poly1305, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

pub const KEYSTORE_VERSION: u32 = 1;
pub const KEYSTORE_KDF_ALG: &str = "argon2id";
pub const KEYSTORE_CIPHER: &str = "chacha20poly1305";

/// Default Argon2id cost parameters for newly encrypted keystores (64 MiB, t=3, p=1).
pub const DEFAULT_ARGON2_M_KIB: u32 = 64 * 1024;
pub const DEFAULT_ARGON2_T_COST: u32 = 3;
pub const DEFAULT_ARGON2_P_COST: u32 = 1;

/// Accepted Argon2id parameter bounds when loading an envelope (OWASP floor + DoS cap).
pub const MIN_ARGON2_M_KIB: u32 = 19 * 1024;
pub const MAX_ARGON2_M_KIB: u32 = 1024 * 1024;
pub const MIN_ARGON2_T_COST: u32 = 1;
pub const MAX_ARGON2_T_COST: u32 = 16;
pub const MIN_ARGON2_P_COST: u32 = 1;
pub const MAX_ARGON2_P_COST: u32 = 16;

const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const MAX_PASSPHRASE_BYTES: usize = 4096;
const MAX_KEYSTORE_FILE_BYTES: usize = 64 * 1024;
const AAD_DOMAIN: &[u8] = b"WRFCOIN-KEYSTORE-V1\0";

/// Read a regular, non-symlink file up to `max_bytes` into a zeroizing buffer.
/// Closes the symlink race on Unix with `O_NOFOLLOW`.
pub(crate) fn read_regular_limited_nofollow(
    path: &Path,
    max_bytes: usize,
) -> Result<Zeroizing<Vec<u8>>> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("failed to inspect keystore file {}", path.display()))?;
    ensure!(
        meta.is_file() && !meta.file_type().is_symlink(),
        "keystore path {} must be a regular file (symlinks are refused)",
        path.display()
    );
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(path)
        .with_context(|| format!("failed to open keystore file {}", path.display()))?;
    let mut data = Zeroizing::new(Vec::new());
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut data)
        .with_context(|| format!("failed to read keystore file {}", path.display()))?;
    ensure!(
        data.len() <= max_bytes,
        "keystore file {} exceeds maximum size ({max_bytes} bytes)",
        path.display()
    );
    Ok(data)
}

/// Argon2id parameters stored in the encrypted keystore envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KdfParams {
    pub alg: String,
    pub m_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    pub salt_hex: String,
}

/// Versioned passphrase-encrypted keystore JSON envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EncryptedKeystore {
    pub version: u32,
    pub kdf: KdfParams,
    pub cipher: String,
    pub nonce_hex: String,
    pub address: String,
    pub ciphertext_hex: String,
}

/// Returns `true` if `raw` looks like a versioned encrypted keystore JSON object
/// (so callers refuse to misread a damaged encrypted file as plaintext).
pub fn is_encrypted_keystore_json(raw: &str) -> bool {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return false;
    };
    val.as_object().is_some_and(|obj| {
        obj.contains_key("version")
            && obj.contains_key("kdf")
            && obj.contains_key("ciphertext_hex")
    })
}

fn decode_lower_hex(input: &str, expected_len: Option<usize>, field: &str) -> Result<Vec<u8>> {
    ensure!(
        !input.is_empty() && input.len() % 2 == 0,
        "invalid {field}: expected even non-empty hex"
    );
    ensure!(
        input
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid {field}: must be lowercase ASCII hex without whitespace"
    );
    let bytes = hex::decode(input).with_context(|| format!("invalid hex in {field}"))?;
    if let Some(len) = expected_len {
        ensure!(
            bytes.len() == len,
            "invalid {field}: expected {len} bytes, got {}",
            bytes.len()
        );
    }
    Ok(bytes)
}

fn validate_kdf_params(kdf: &KdfParams) -> Result<Vec<u8>> {
    ensure!(
        kdf.alg == KEYSTORE_KDF_ALG,
        "unsupported keystore KDF algorithm: {}",
        kdf.alg
    );
    ensure!(
        (MIN_ARGON2_M_KIB..=MAX_ARGON2_M_KIB).contains(&kdf.m_kib),
        "keystore argon2id m_kib {} out of allowed range {}..={}",
        kdf.m_kib,
        MIN_ARGON2_M_KIB,
        MAX_ARGON2_M_KIB
    );
    ensure!(
        (MIN_ARGON2_T_COST..=MAX_ARGON2_T_COST).contains(&kdf.t_cost),
        "keystore argon2id t_cost {} out of allowed range {}..={}",
        kdf.t_cost,
        MIN_ARGON2_T_COST,
        MAX_ARGON2_T_COST
    );
    ensure!(
        (MIN_ARGON2_P_COST..=MAX_ARGON2_P_COST).contains(&kdf.p_cost),
        "keystore argon2id p_cost {} out of allowed range {}..={}",
        kdf.p_cost,
        MIN_ARGON2_P_COST,
        MAX_ARGON2_P_COST
    );
    decode_lower_hex(&kdf.salt_hex, Some(SALT_LEN), "kdf.salt_hex")
}

fn push_len_prefixed(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    let len = u32::try_from(bytes.len()).context("keystore AAD field too long")?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

/// Unambiguous canonical AAD binding version, KDF parameters, salt, and address.
fn build_aad(
    version: u32,
    kdf: &KdfParams,
    salt: &[u8],
    address: &str,
) -> Result<Vec<u8>> {
    let mut aad = Vec::with_capacity(
        AAD_DOMAIN.len() + 4 + 4 + kdf.alg.len() + 12 + 4 + salt.len() + 4 + address.len(),
    );
    aad.extend_from_slice(AAD_DOMAIN);
    aad.extend_from_slice(&version.to_le_bytes());
    push_len_prefixed(&mut aad, kdf.alg.as_bytes())?;
    aad.extend_from_slice(&kdf.m_kib.to_le_bytes());
    aad.extend_from_slice(&kdf.t_cost.to_le_bytes());
    aad.extend_from_slice(&kdf.p_cost.to_le_bytes());
    push_len_prefixed(&mut aad, salt)?;
    push_len_prefixed(&mut aad, address.as_bytes())?;
    Ok(aad)
}

fn derive_key(passphrase: &[u8], kdf: &KdfParams, salt: &[u8]) -> Result<Zeroizing<[u8; KEY_LEN]>> {
    ensure!(!passphrase.is_empty(), "keystore passphrase must not be empty"); // secret-leak-ok: static message, no secret value
    let params = Params::new(kdf.m_kib, kdf.t_cost, kdf.p_cost, Some(KEY_LEN))
        .map_err(|e| anyhow!("invalid argon2id parameters: {e}"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    argon2
        .hash_password_into(passphrase, salt, key.as_mut())
        .map_err(|e| anyhow!("argon2id key derivation failed: {e}"))?;
    Ok(key)
}

/// Encrypt `key_pair` into a versioned Argon2id + ChaCha20-Poly1305 envelope
/// using the default cost parameters.
pub fn encrypt_keypair(key_pair: &WrfKeyPair, passphrase: &[u8]) -> Result<EncryptedKeystore> {
    encrypt_keypair_with_costs(
        key_pair,
        passphrase,
        DEFAULT_ARGON2_M_KIB,
        DEFAULT_ARGON2_T_COST,
        DEFAULT_ARGON2_P_COST,
    )
}

/// Encrypt `key_pair` with caller-chosen Argon2id cost parameters (validated
/// against the same OWASP floor and DoS ceiling enforced on decrypt).
pub fn encrypt_keypair_with_costs(
    key_pair: &WrfKeyPair,
    passphrase: &[u8],
    m_kib: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<EncryptedKeystore> {
    ensure!(!passphrase.is_empty(), "keystore passphrase must not be empty"); // secret-leak-ok: static message, no secret value
    let mut salt = [0u8; SALT_LEN];
    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut salt);
    OsRng.fill_bytes(&mut nonce_bytes);

    let kdf = KdfParams {
        alg: KEYSTORE_KDF_ALG.to_string(),
        m_kib,
        t_cost,
        p_cost,
        salt_hex: hex::encode(salt),
    };
    let validated_salt = validate_kdf_params(&kdf)?;
    let key = derive_key(passphrase, &kdf, &validated_salt)?;
    let aad = build_aad(KEYSTORE_VERSION, &kdf, &validated_salt, &key_pair.address)?;
    let plaintext = Zeroizing::new(
        serde_json::to_vec(key_pair).context("failed to serialize key pair for encryption")?,
    );

    let cipher = ChaCha20Poly1305::new_from_slice(key.as_ref())
        .map_err(|_| anyhow!("invalid ChaCha20-Poly1305 key length"))?;
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext.as_ref(),
                aad: &aad,
            },
        )
        .map_err(|_| anyhow!("keystore encryption failed"))?;

    Ok(EncryptedKeystore {
        version: KEYSTORE_VERSION,
        kdf,
        cipher: KEYSTORE_CIPHER.to_string(),
        nonce_hex: hex::encode(nonce_bytes),
        address: key_pair.address.clone(),
        ciphertext_hex: hex::encode(ciphertext),
    })
}

/// Validate and decrypt a versioned encrypted keystore envelope.
pub fn decrypt_keypair(
    envelope: &EncryptedKeystore,
    passphrase: &[u8],
) -> Result<WrfKeyPair> {
    ensure!(
        envelope.version == KEYSTORE_VERSION,
        "unsupported keystore version: {}",
        envelope.version
    );
    ensure!(
        envelope.cipher == KEYSTORE_CIPHER,
        "unsupported keystore cipher: {}",
        envelope.cipher
    );
    let salt = validate_kdf_params(&envelope.kdf)?;
    let nonce_bytes = decode_lower_hex(&envelope.nonce_hex, Some(NONCE_LEN), "nonce_hex")?;
    let ciphertext = decode_lower_hex(&envelope.ciphertext_hex, None, "ciphertext_hex")?;
    let aad = build_aad(envelope.version, &envelope.kdf, &salt, &envelope.address)?;
    let key = derive_key(passphrase, &envelope.kdf, &salt)?;

    let cipher = ChaCha20Poly1305::new_from_slice(key.as_ref())
        .map_err(|_| anyhow!("invalid ChaCha20-Poly1305 key length"))?;
    let nonce = Nonce::from_slice(&nonce_bytes);
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                nonce,
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| anyhow!("failed to decrypt keystore (wrong passphrase or modified file)"))?,
    );
    let key_pair: WrfKeyPair = serde_json::from_slice(plaintext.as_ref())
        .map_err(|_| anyhow!("decrypted keystore payload is invalid JSON"))?;
    ensure!(
        key_pair.address == envelope.address,
        "keystore address mismatch between envelope and decrypted payload"
    );
    Ok(key_pair)
}

/// Atomically write `bytes` to `path` with owner-only permissions (`0600` on
/// Unix): create unique sibling temp file, write, `sync_all`, rename, and sync
/// parent directory.
pub fn write_atomic_owner_only(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let created_parent = if !parent.exists() {
        fs::create_dir_all(parent)?;
        true
    } else {
        false
    };
    #[cfg(unix)]
    if created_parent {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(parent)?.permissions();
        perms.set_mode(0o700);
        fs::set_permissions(parent, perms)?;
    }

    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let file_name = path
        .file_name()
        .ok_or_else(|| anyhow!("invalid keystore file path: {}", path.display()))?
        .to_string_lossy();
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut attempts = 0usize;
    let (tmp_path, mut file) = loop {
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
        match options.open(&candidate) {
            Ok(file) => break (candidate, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 32 => {
                attempts += 1;
            },
            Err(e) => return Err(e.into()),
        }
    };

    let write_res = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(anyhow::Error::from);
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

/// Write a verified owner-only backup copy before migrating a plaintext keystore.
fn write_verified_backup(source: &Path, original_bytes: &[u8]) -> Result<PathBuf> {
    let parent = source
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = source
        .file_name()
        .ok_or_else(|| anyhow!("invalid keystore file path: {}", source.display()))?
        .to_string_lossy();
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let mut suffix = 0u32;
    let (backup_path, mut file) = loop {
        let name = if suffix == 0 {
            format!("{file_name}.plaintext-backup-{stamp}")
        } else {
            format!("{file_name}.plaintext-backup-{stamp}-{suffix}")
        };
        let candidate = parent.join(name);
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => break (candidate, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && suffix < 100 => {
                suffix += 1;
            },
            Err(e) => return Err(e.into()),
        }
    };
    let write_res = file
        .write_all(original_bytes)
        .and_then(|()| file.sync_all())
        .map_err(anyhow::Error::from);
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&backup_path);
        return Err(err);
    }
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    let verified = Zeroizing::new(fs::read(&backup_path)?);
    if verified.as_slice() != original_bytes {
        let _ = fs::remove_file(&backup_path);
        return Err(anyhow!(
            "backup verification failed for {}",
            backup_path.display()
        ));
    }
    Ok(backup_path)
}

/// Encrypt an existing legacy plaintext keystore file in place after writing
/// and verifying an owner-only backup copy. Refuses already-encrypted files.
pub fn encrypt_existing_file(path: &Path, passphrase: &[u8]) -> Result<PathBuf> {
    encrypt_existing_file_with_costs(
        path,
        passphrase,
        DEFAULT_ARGON2_M_KIB,
        DEFAULT_ARGON2_T_COST,
        DEFAULT_ARGON2_P_COST,
    )
}

pub fn encrypt_existing_file_with_costs(
    path: &Path,
    passphrase: &[u8],
    m_kib: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<PathBuf> {
    let original_bytes = read_regular_limited_nofollow(path, MAX_KEYSTORE_FILE_BYTES)?;
    let original_str = std::str::from_utf8(original_bytes.as_slice())
        .map_err(|_| anyhow!("keystore file {} is not valid UTF-8", path.display()))?;
    ensure!(
        !is_encrypted_keystore_json(original_str),
        "keystore file {} is already encrypted",
        path.display()
    );
    let key_pair: WrfKeyPair = serde_json::from_str(original_str)
        .map_err(|_| anyhow!("failed to parse legacy keystore {}", path.display()))?;

    let backup_path = write_verified_backup(path, original_bytes.as_slice())?;
    let envelope = encrypt_keypair_with_costs(&key_pair, passphrase, m_kib, t_cost, p_cost)?;
    let encoded = serde_json::to_vec_pretty(&envelope)?;
    write_atomic_owner_only(path, &encoded)?;

    // Verify the written encrypted file decrypts cleanly back to the same address.
    let round_trip = WrfKeyPair::load_encrypted_from_file(path, passphrase)?;
    ensure!(
        round_trip.address == key_pair.address && round_trip.public_key == key_pair.public_key,
        "post-write keystore decryption check failed"
    );
    Ok(backup_path)
}

/// Read a passphrase from any reader (bounded, strips one trailing `\n` or `\r\n`).
pub fn read_passphrase_from_reader(reader: impl Read) -> Result<Zeroizing<Vec<u8>>> {
    let mut raw = Zeroizing::new(Vec::new());
    reader
        .take((MAX_PASSPHRASE_BYTES + 1) as u64)
        .read_to_end(&mut raw)?;
    ensure!( // secret-leak-ok: reports byte limit constant only, never passphrase bytes
        raw.len() <= MAX_PASSPHRASE_BYTES,
        "passphrase exceeds maximum length of {MAX_PASSPHRASE_BYTES} bytes"
    );
    if raw.last() == Some(&b'\n') {
        raw.pop();
        if raw.last() == Some(&b'\r') {
            raw.pop();
        }
    }
    ensure!(!raw.is_empty(), "passphrase must not be empty");
    ensure!(
        !raw.contains(&0) && !raw.contains(&b'\n') && !raw.contains(&b'\r'),
        "passphrase from fd must be a single line without NUL bytes"
    );
    Ok(raw)
}

/// Check whether the file at `path` contains a versioned encrypted keystore envelope.
pub fn is_file_encrypted(path: &Path) -> Result<bool> {
    let raw = read_regular_limited_nofollow(path, MAX_KEYSTORE_FILE_BYTES)?;
    let text = std::str::from_utf8(raw.as_slice())
        .map_err(|_| anyhow!("keystore file {} is not valid UTF-8", path.display()))?;
    Ok(is_encrypted_keystore_json(text))
}

/// Read only the public `address` from an encrypted keystore envelope without
/// asking for a passphrase (used for index sync and migration dry-runs).
pub fn read_encrypted_envelope_address(path: &Path) -> Result<String> {
    let raw = read_regular_limited_nofollow(path, MAX_KEYSTORE_FILE_BYTES)?;
    let text = std::str::from_utf8(raw.as_slice())
        .map_err(|_| anyhow!("keystore file {} is not valid UTF-8", path.display()))?;
    let envelope: EncryptedKeystore = serde_json::from_str(text)
        .map_err(|_| anyhow!("failed to parse encrypted keystore {}", path.display()))?;
    ensure!(
        envelope.version == KEYSTORE_VERSION,
        "unsupported keystore version: {}",
        envelope.version
    );
    Ok(envelope.address)
}

pub(crate) fn ensure_tty_for_prompt(is_tty: bool) -> Result<()> {
    ensure!(
        is_tty,
        "no interactive terminal available; pass --passphrase-fd <fd> to unlock or create an encrypted keystore"
    );
    Ok(())
}

/// Read a passphrase from `--passphrase-fd <fd>` (Unix) or hidden `/dev/tty` prompt.
pub fn read_passphrase(passphrase_fd: Option<i32>, confirm: bool) -> Result<Zeroizing<Vec<u8>>> {
    match passphrase_fd {
        Some(fd) => {
            #[cfg(unix)]
            {
                use std::os::unix::io::FromRawFd;
                ensure!(fd >= 0, "--passphrase-fd must be non-negative");
                // Refuse an interactive terminal fd so passphrases cannot echo on screen.
                ensure!(
                    unsafe { libc::isatty(fd) } == 0,
                    "--passphrase-fd must not point to an interactive terminal; omit it to use the hidden prompt"
                );
                // SAFETY: caller explicitly supplies an open non-TTY readable descriptor
                // for this single-shot CLI invocation.
                let file = unsafe { File::from_raw_fd(fd) };
                read_passphrase_from_reader(file)
            }
            #[cfg(not(unix))]
            {
                let _ = fd;
                Err(anyhow!("--passphrase-fd is supported on Unix only"))
            }
        },
        None => {
            #[cfg(unix)]
            ensure_tty_for_prompt(unsafe { libc::isatty(libc::STDIN_FILENO) } != 0)?;
            let mut prompt = dialoguer::Password::new()
                .with_prompt("Keystore passphrase (hidden, /dev/tty)");
            if confirm {
                prompt = prompt.with_confirmation(
                    "Confirm keystore passphrase",
                    "Passphrases do not match",
                );
            }
            let value = Zeroizing::new(
                prompt
                    .interact()
                    .context("failed to read passphrase from hidden terminal prompt")?,
            );
            ensure!(!value.is_empty(), "passphrase must not be empty");
            Ok(Zeroizing::new(value.as_bytes().to_vec()))
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn test_costs() -> (u32, u32, u32) {
        // Uses the real OWASP floor enforced by decrypt_keypair (no test backdoor).
        (MIN_ARGON2_M_KIB, 1, 1)
    }

    #[test]
    fn roundtrip_encrypt_and_decrypt_keypair() {
        let kp = WrfKeyPair::generate().unwrap();
        let (m, t, p) = test_costs();
        let env = encrypt_keypair_with_costs(&kp, b"correct-horse-battery", m, t, p).unwrap();
        assert_eq!(env.version, KEYSTORE_VERSION);
        assert_eq!(env.kdf.alg, KEYSTORE_KDF_ALG);
        assert_eq!(env.cipher, KEYSTORE_CIPHER);
        assert_eq!(env.address, kp.address);
        let decoded = decrypt_keypair(&env, b"correct-horse-battery").unwrap();
        assert_eq!(decoded.address, kp.address);
        assert_eq!(decoded.public_key, kp.public_key);
    }

    #[test]
    fn wrong_passphrase_rejected() {
        let kp = WrfKeyPair::generate().unwrap();
        let (m, t, p) = test_costs();
        let env = encrypt_keypair_with_costs(&kp, b"right-pass", m, t, p).unwrap();
        let err = decrypt_keypair(&env, b"wrong-pass").unwrap_err().to_string();
        assert!(err.contains("failed to decrypt keystore"), "{err}");
    }

    #[test]
    fn tampered_ciphertext_and_aad_fields_rejected() {
        let kp = WrfKeyPair::generate().unwrap();
        let (m, t, p) = test_costs();
        let env = encrypt_keypair_with_costs(&kp, b"secret-pass", m, t, p).unwrap();

        let mut ct = hex::decode(&env.ciphertext_hex).unwrap();
        ct[0] ^= 0x01;
        let mut bad_ct = env.clone();
        bad_ct.ciphertext_hex = hex::encode(ct);
        assert!(decrypt_keypair(&bad_ct, b"secret-pass").is_err()); // secret-leak-ok: synthetic unit-test input

        let mut bad_addr = env.clone();
        bad_addr.address = "0x0000000000000000000000000000000000000000".to_string();
        assert!(decrypt_keypair(&bad_addr, b"secret-pass").is_err()); // secret-leak-ok: synthetic unit-test input

        let mut bad_salt = env.clone();
        bad_salt.kdf.salt_hex = "00".repeat(SALT_LEN);
        assert!(decrypt_keypair(&bad_salt, b"secret-pass").is_err()); // secret-leak-ok: synthetic unit-test input

        let mut bad_version = env;
        bad_version.version = 2;
        assert!(decrypt_keypair(&bad_version, b"secret-pass").is_err()); // secret-leak-ok: synthetic unit-test input
    }

    #[test]
    fn rejects_weak_or_excessive_kdf_params_and_unknown_fields() {
        let kp = WrfKeyPair::generate().unwrap();
        assert!(encrypt_keypair_with_costs(&kp, b"pass", 1024, 1, 1).is_err()); // secret-leak-ok: synthetic unit-test input
        assert!(encrypt_keypair_with_costs(&kp, b"pass", MAX_ARGON2_M_KIB + 1, 1, 1).is_err()); // secret-leak-ok: synthetic unit-test input

        let (m, t, p) = test_costs();
        let env = encrypt_keypair_with_costs(&kp, b"pass", m, t, p).unwrap();
        let mut value = serde_json::to_value(&env).unwrap();
        value["extra"] = serde_json::json!(true);
        assert!(serde_json::from_value::<EncryptedKeystore>(value).is_err());
    }

    #[test]
    fn rejects_noncanonical_hex() {
        let kp = WrfKeyPair::generate().unwrap();
        let (m, t, p) = test_costs();
        let mut env = encrypt_keypair_with_costs(&kp, b"pass", m, t, p).unwrap();
        env.nonce_hex = env.nonce_hex.to_uppercase();
        assert!(decrypt_keypair(&env, b"pass").is_err()); // secret-leak-ok: synthetic unit-test input
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "wrfcoin-keystore-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn encrypt_existing_file_creates_verified_backup_and_refuses_plaintext_load() {
        let dir = TempDir::new();
        let path = dir.path().join("wallet.json");
        let kp = WrfKeyPair::generate().unwrap();
        kp.save_to_file(&path).unwrap();
        let original = fs::read(&path).unwrap();

        let (m, t, p) = test_costs();
        let backup = encrypt_existing_file_with_costs(&path, b"migrate-pass", m, t, p).unwrap();
        assert_eq!(fs::read(&backup).unwrap(), original);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(&backup).unwrap().permissions().mode() & 0o777, 0o600);
        }

        // Plaintext loader refuses encrypted envelope explicitly.
        let plain_err = WrfKeyPair::load_from_file(&path).unwrap_err().to_string();
        assert!(plain_err.contains("passphrase-encrypted"), "{plain_err}");
        // Double-encryption refused.
        assert!(encrypt_existing_file_with_costs(&path, b"again", m, t, p).is_err());
        // Encrypted loader succeeds.
        let loaded = WrfKeyPair::load_encrypted_from_file(&path, b"migrate-pass").unwrap();
        assert_eq!(loaded.address, kp.address);
    }

    #[test]
    fn passphrase_reader_strips_newline_and_rejects_empty_or_oversized() {
        assert_eq!( // secret-leak-ok: synthetic unit-test input
            read_passphrase_from_reader(Cursor::new(b"my-secret\n")).unwrap().as_slice(),
            b"my-secret"
        );
        assert_eq!( // secret-leak-ok: synthetic unit-test input
            read_passphrase_from_reader(Cursor::new(b"my-secret\r\n")).unwrap().as_slice(),
            b"my-secret"
        );
        assert!(read_passphrase_from_reader(Cursor::new(b"\n")).is_err()); // secret-leak-ok: synthetic unit-test input
        assert!(read_passphrase_from_reader(Cursor::new(b"line1\nline2\n")).is_err()); // secret-leak-ok: synthetic unit-test input
        assert!(read_passphrase_from_reader(Cursor::new(b"bad\0pass\n")).is_err()); // secret-leak-ok: synthetic unit-test input
        assert!(read_passphrase_from_reader(Cursor::new(vec![b'a'; MAX_PASSPHRASE_BYTES + 1])).is_err()); // secret-leak-ok: synthetic unit-test input
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_and_oversized_keystore_files() {
        let dir = TempDir::new();
        let target = dir.path().join("target.json");
        fs::write(&target, b"{}").unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_regular_limited_nofollow(&link, MAX_KEYSTORE_FILE_BYTES).is_err());

        let big = dir.path().join("big.json");
        fs::write(&big, vec![b'x'; MAX_KEYSTORE_FILE_BYTES + 1]).unwrap();
        assert!(read_regular_limited_nofollow(&big, MAX_KEYSTORE_FILE_BYTES).is_err());
    }

    #[test]
    fn write_atomic_does_not_chmod_existing_shared_parent() {
        let dir = TempDir::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(dir.path()).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(dir.path(), perms).unwrap();
            let file = dir.path().join("wallet.json");
            write_atomic_owner_only(&file, b"{}").unwrap();
            assert_eq!(fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777, 0o755);
            assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn error_messages_and_debug_never_expose_passphrase_or_private_key() {
        let kp = WrfKeyPair::generate().unwrap();
        let debug = format!("{kp:?}");
        assert!(debug.contains("<redacted>"), "{debug}");
        let secret_pass = "unique-canary-pass-987654321"; // pragma: allowlist secret -- synthetic test passphrase
        let (m, t, p) = test_costs();
        let env = encrypt_keypair_with_costs(&kp, secret_pass.as_bytes(), m, t, p).unwrap();
        let err = decrypt_keypair(&env, b"wrong-canary-pass-12345").unwrap_err().to_string();
        assert!(!err.contains("wrong-canary-pass-12345"), "{err}");
        assert!(!err.contains(secret_pass), "{err}"); // secret-leak-ok: canary assertion proving error does not contain passphrase
    }
}
