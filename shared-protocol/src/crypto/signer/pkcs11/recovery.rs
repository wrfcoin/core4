//! Nonblocking, per-signer recovery before a signing request is dispatched.
//! No request bytes or credentials are stored here. Only a later caller can
//! drive the next attempt. Dropping the signer leaves no retry task behind.
use anyhow::{Context, Result, bail};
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

// Emit a root event once per fault transition. Never attach caller spans,
// driver errors, request data or signer identity to the operational signal.
fn report_halt() {
    tracing::error!(target: "signer_session", parent: None, event_code = %"SIGNER_SESSION_HALTED");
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

/// Only fixed, non-identifying explanations can survive the error boundary.
/// In particular, object lookup errors can carry labels in their context.
#[derive(Clone, Copy, Debug, thiserror::Error)]
pub(super) enum SessionIssue {
    #[error("session slot changed")]
    SlotChanged,
    #[error("session is not authenticated as a read-only user")]
    LoginLost,
    #[error("session reports a device fault")]
    DeviceFault,
    #[error("device identity changed")]
    DeviceChanged,
    #[error("device has no stable serial number")]
    NoSerial,
    #[error("replacement public key differs from the startup key")]
    KeyChanged,
    #[error("replacement requires a supervised login")]
    LoginRequired,
    #[error("public object lookup failed")]
    PublicLookup,
    #[error("public key decoding failed")]
    PublicRead,
    #[error("private object lookup failed")]
    HandleLookup,
    #[error("authentication policy lookup failed")]
    PolicyRead,
    #[error("session inspection or replacement failed")]
    Unclassified,
}

fn safe_cause(error: anyhow::Error) -> anyhow::Error {
    if let Some(Error::Pkcs11(status, operation)) = error.downcast_ref::<Error>() {
        // Rebuild the typed cause from fieldless driver enums. Never forward
        // arbitrary module messages, paths, serials or object identifiers.
        let code = match status {
            RvError::SessionClosed => "CKR_SESSION_CLOSED".to_owned(),
            RvError::SessionHandleInvalid => "CKR_SESSION_HANDLE_INVALID".to_owned(),
            RvError::DeviceRemoved => "CKR_DEVICE_REMOVED".to_owned(),
            RvError::TokenNotPresent => "CKR_TOKEN_NOT_PRESENT".to_owned(),
            RvError::DeviceError => "CKR_DEVICE_ERROR".to_owned(),
            RvError::PinIncorrect => "CKR_PIN_INCORRECT".to_owned(),
            RvError::PinLocked => "CKR_PIN_LOCKED".to_owned(),
            _ => format!("{status:?}"),
        };
        return anyhow::Error::new(Error::Pkcs11(*status, *operation)).context(code);
    }
    error.downcast_ref::<SessionIssue>().copied().unwrap_or(SessionIssue::Unclassified).into()
}

/// Compare the complete binding, without requiring Debug on either identity.
pub(super) fn check_binding<D: Eq, K: Eq>(
    expected: (&D, &K),
    resolved: (&D, &K),
    requires_login: bool,
) -> Result<()> {
    if expected.0 != resolved.0 {
        return Err(SessionIssue::DeviceChanged.into());
    }
    if expected.1 != resolved.1 {
        return Err(SessionIssue::KeyChanged.into());
    }
    if requires_login {
        return Err(SessionIssue::LoginRequired.into());
    }
    Ok(())
}

impl<S> SessionGuard<S> {
    /// Never expose a session at startup that would fail the first preflight.
    pub(super) fn checked(session: S, inspect: impl FnOnce(&S) -> Result<()>) -> Result<Self> {
        inspect(&session)
            .map_err(safe_cause)
            .context("PKCS#11 startup session inspection failed")?;
        Ok(Self::Ready(session))
    }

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
                        if !reopened {
                            tracing::warn!(
                                target: "signer_session",
                                parent: None,
                                event_code = %"SIGNER_SESSION_WAITING"
                            );
                        }
                        return Err(safe_cause(error).context(
                            "PKCS#11 session unavailable; delayed recovery pending",
                        ));
                    }
                    tracing::error!(
                        target: "signer_session",
                        parent: None,
                        event_code = %"SIGNER_SESSION_EXHAUSTED"
                    );
                } else {
                    report_halt();
                }
                return Err(safe_cause(error).context(
                    "PKCS#11 session unavailable; operator review required",
                ));
            }
        };
        // This boundary includes any context-specific login and the first
        // signing call. Never classify an error from this region as stale.
        let result = issue(&session, reopened).inspect_err(|_| report_halt())?;
        if stop.load(Ordering::Acquire) {
            report_halt();
            bail!("PKCS#11 signer stopped during operation; outcome uncertain");
        }
        *self = Self::Ready(session);
        Ok(result)
    }
}
