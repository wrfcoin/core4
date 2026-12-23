use std::fmt;

use crate::transfer::SignedTransfer;

/// The result of every fallible call in this kit.
pub type Result<T> = std::result::Result<T, Error>;

/// What went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The node answered and refused.
    Api {
        /// HTTP status.
        status: u16,
        /// The node's own error code.
        code: String,
        /// The node's explanation.
        message: String,
        /// The node's `x-request-id`, if it sent one.
        request_id: Option<String>,
    },
    /// A value given to the kit cannot be used. Nothing was sent.
    InvalidInput(String),
    /// The node is on another chain than the one this client was made for. Nothing was signed.
    WrongNetwork(String),
    /// The node has not caught up with the chain, so its balances and nonces are old. Nothing was
    /// signed.
    NodeSyncing(String),
    /// This client's last transfer from the account is not in a block yet. Settle it first.
    TransferPending(Box<SignedTransfer>),
    /// The transfer was posted and may or may not have been taken. Keep `signed` and settle it. Do
    /// not sign another transfer in its place: both could be paid.
    SubmitUncertain {
        /// What is known.
        message: String,
        /// The transfer to settle.
        signed: Box<SignedTransfer>,
        /// The node's answer, if there was a readable one.
        cause: Option<Box<Error>>,
    },
    /// The transfer was not seen in a block in time. This is not proof that it failed.
    NotIncludedYet(String),
    /// `settle` ran out of time. The transfer can still be paid: keep `signed` and settle it again.
    NotSettledYet {
        /// What is known.
        message: String,
        /// The transfer to settle again.
        signed: Box<SignedTransfer>,
        /// The last thing that went wrong, if anything did.
        cause: Option<Box<Error>>,
    },
    /// The node could not be reached, or its answer to a read could not be understood.
    Transport(String),
}

impl Error {
    /// The node's error code, when it refused.
    pub fn code(&self) -> Option<&str> {
        match self {
            Error::Api { code, .. } => Some(code),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Api {
                status,
                code,
                message,
                ..
            } => write!(f, "{code} (HTTP {status}): {message}"),
            Error::InvalidInput(text)
            | Error::WrongNetwork(text)
            | Error::NodeSyncing(text)
            | Error::NotIncludedYet(text)
            | Error::Transport(text)
            | Error::SubmitUncertain { message: text, .. }
            | Error::NotSettledYet { message: text, .. } => f.write_str(text),
            Error::TransferPending(_) => f.write_str(
                "the last transfer from this account is not in a block yet; settle it first",
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::SubmitUncertain { cause, .. } | Error::NotSettledYet { cause, .. } => {
                cause.as_deref().map(|cause| cause as _)
            },
            _ => None,
        }
    }
}

pub(crate) fn invalid<T>(text: impl Into<String>) -> Result<T> {
    Err(Error::InvalidInput(text.into()))
}
