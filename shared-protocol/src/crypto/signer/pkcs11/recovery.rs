//! Nonblocking, per-signer recovery before a signing request is dispatched.
//! No request bytes or credentials are stored here. Only a later caller can
//! drive the next attempt. Dropping the signer leaves no retry task behind.
use anyhow::{Result, bail};
use cryptoki::context::Function;
use cryptoki::error::{Error, RvError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const BACKOFF: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_secs(1),
    Duration::from_secs(4),
];

pub(super) enum SessionGuard<S> {
    Ready(S),
    Waiting { due: Instant, attempt: usize },
    Halted,
}

fn stale(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<Error>(),
        Some(Error::Pkcs11(
            RvError::SessionClosed | RvError::SessionHandleInvalid
                | RvError::DeviceRemoved | RvError::TokenNotPresent,
            Function::GetSessionInfo | Function::GetTokenInfo | Function::OpenSession,
        ))
    )
}

/// Compare the complete binding, without requiring Debug on either identity.
pub(super) fn check_binding<D: Eq, K: Eq>(
    expected: (&D, &K),
    resolved: (&D, &K),
    requires_login: bool,
) -> Result<()> {
    if expected != resolved || requires_login {
        bail!("PKCS#11 replacement identity or authentication changed; operator review required");
    }
    Ok(())
}

impl<S> SessionGuard<S> {
    pub(super) fn run<T>(
        &mut self,
        now: Instant,
        stop: &AtomicBool,
        inspect: impl FnOnce(&S) -> Result<()>,
        reopen: impl FnOnce() -> Result<S>,
        issue: impl FnOnce(&S, bool) -> Result<T>,
    ) -> Result<T> {
        // Default to halted. Return to Ready only after an unambiguous
        // success, never on login, signing, decoding or verification errors.
        let prior = std::mem::replace(self, Self::Halted);
        if stop.load(Ordering::Acquire) {
            bail!("PKCS#11 signer stopped");
        }
        let (candidate, next, reopened) = match prior {
            Self::Halted => bail!("PKCS#11 signer halted; operator review required"),
            Self::Ready(session) => (inspect(&session).map(|()| session), 0, false),
            Self::Waiting { due, attempt } if now < due => {
                *self = Self::Waiting { due, attempt };
                bail!("PKCS#11 session recovery pending");
            }
            Self::Waiting { attempt, .. } => (reopen(), attempt + 1, true),
        };
        if stop.load(Ordering::Acquire) {
            bail!("PKCS#11 signer stopped");
        }
        let session = match candidate {
            Ok(session) => session,
            Err(error) => {
                if stale(&error) {
                    if let Some(delay) = BACKOFF.get(next) {
                        *self = Self::Waiting { due: now + *delay, attempt: next };
                        bail!("PKCS#11 session unavailable; delayed recovery pending");
                    }
                }
                bail!("PKCS#11 session unavailable; operator review required");
            }
        };
        // This boundary includes any context-specific login and the first
        // signing call. Never classify an error from this region as stale.
        let result = issue(&session, reopened)?;
        if stop.load(Ordering::Acquire) {
            bail!("PKCS#11 signer stopped during operation; outcome uncertain");
        }
        *self = Self::Ready(session);
        Ok(result)
    }
}
