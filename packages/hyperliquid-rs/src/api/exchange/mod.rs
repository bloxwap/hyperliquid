//! Hyperliquid Exchange API client (all 73 methods), canonical wire types,
//! EIP-712 user-signed type specifications (17 unique), and concurrent dispatch coordinator.

pub mod client;
pub mod dispatch;
pub mod eip712_specs;
pub mod types;

pub use client::{ExchangeClient, ExchangeConfig, ExchangeSigner};
pub use dispatch::{assert_detached_allowed, make_signing_key, needs_detached_check};
pub use eip712_specs::{nonce_field_name, try_nonce_field_name, ALL_USER_SIGNED_SPECS};
pub use types::*;
