//! Read a WRFCoin node, and send WRF signed with your own key on your own machine.
//!
//! Testnet software, not audited. See the README for what needs a token.

#![warn(missing_docs)]

mod account;
mod amount;
#[allow(missing_docs)]
pub mod api_types;
mod client;
mod error;
mod network;
#[cfg(test)]
mod settle_tests;
mod transfer;
mod world;

pub use account::{Account, address_from_public_key, new_recovery_phrase};
pub use amount::{format_wrf, parse_wrf};
pub use client::{ObservationPage, Quote, Settlement, StatusPage, WrfcoinNode};
pub use error::{Error, Result};
pub use network::Network;
pub use transfer::{SignedTransfer, Transfer, sign_transfer, transfer_message};

/// The README's programs must keep compiling.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
