//! Request/response and subscription event types for the Hyperliquid Explorer API.
//!
//! Mirrors `packages/hyperliquid/src/api/explorer/` with exact camelCase serde mappings
//! and forward-compatible response deserialization.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Explorer transaction returned by `blockDetails`, `txDetails`, `userDetails`, and `explorerTxs`.
///
/// Note: `action` is stored as `serde_json::Value` because standard entries carry
/// `{ "type": "...", ... }` while historical `userDetails` entries may contain a positional
/// JSON array tuple.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExplorerTransaction {
    /// Action payload (object `{ "type": "...", ... }` or historical positional array).
    pub action: Value,
    /// Block number where the transaction was included.
    pub block: u64,
    /// Error message if the transaction failed, or `None` on success.
    pub error: Option<String>,
    /// Transaction hash (`0x` + 64 hex chars).
    pub hash: String,
    /// Transaction creation timestamp (ms since epoch).
    pub time: u64,
    /// Creator's address (`0x` + 40 hex chars).
    pub user: String,
}

impl ExplorerTransaction {
    /// Returns `action["type"]` when `action` is a JSON object with a string `type` field.
    #[inline]
    pub fn action_type(&self) -> Option<&str> {
        self.action.get("type").and_then(Value::as_str)
    }
}

/// Block header and transaction list inside [`BlockDetailsResponse`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BlockDetails {
    /// Block creation timestamp (ms since epoch).
    pub block_time: u64,
    /// Block hash (`0x` + 64 hex chars).
    pub hash: String,
    /// Block height in chain.
    pub height: u64,
    /// Total transactions in block.
    pub num_txs: u64,
    /// Block proposer address (`0x` + 40 hex chars).
    pub proposer: String,
    /// Transactions included in the block.
    pub txs: Vec<ExplorerTransaction>,
}

/// Response for `blockDetails`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BlockDetailsResponse {
    /// Response discriminant (`"blockDetails"`).
    #[serde(rename = "type")]
    pub response_type: String,
    /// Block details payload.
    pub block_details: BlockDetails,
}

/// Response for `txDetails`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TxDetailsResponse {
    /// Response discriminant (`"txDetails"`).
    #[serde(rename = "type")]
    pub response_type: String,
    /// Transaction details.
    pub tx: ExplorerTransaction,
}

/// Response for `userDetails`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserDetailsResponse {
    /// Response discriminant (`"userDetails"`).
    #[serde(rename = "type")]
    pub response_type: String,
    /// User transactions (historical items may carry a positional array `action`).
    pub txs: Vec<ExplorerTransaction>,
}

/// Block summary element inside [`ExplorerBlockEvent`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExplorerBlockSummary {
    /// Block creation timestamp (ms since epoch).
    pub block_time: u64,
    /// Block hash (`0x` + 64 hex chars).
    pub hash: String,
    /// Block height in chain.
    pub height: u64,
    /// Total transactions in block.
    pub num_txs: u64,
    /// Block proposer address (`0x` + 40 hex chars).
    pub proposer: String,
}

/// Event payload pushed on the `explorerBlock` WebSocket subscription.
pub type ExplorerBlockEvent = Vec<ExplorerBlockSummary>;

/// Event payload pushed on the `explorerTxs` WebSocket subscription.
pub type ExplorerTxsEvent = Vec<ExplorerTransaction>;

// ============================================================
// Request Parameter Structs
// ============================================================

/// Parameters for `blockDetails`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockDetailsParams {
    pub height: u64,
}

impl From<u64> for BlockDetailsParams {
    #[inline]
    fn from(height: u64) -> Self {
        Self { height }
    }
}

/// Parameters for `txDetails`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TxDetailsParams {
    pub hash: String,
}

impl From<&str> for TxDetailsParams {
    #[inline]
    fn from(hash: &str) -> Self {
        Self {
            hash: hash.to_owned(),
        }
    }
}

impl From<String> for TxDetailsParams {
    #[inline]
    fn from(hash: String) -> Self {
        Self { hash }
    }
}

impl From<&String> for TxDetailsParams {
    #[inline]
    fn from(hash: &String) -> Self {
        Self { hash: hash.clone() }
    }
}

/// Parameters for `userDetails`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserDetailsParams {
    pub user: String,
}

impl From<&str> for UserDetailsParams {
    #[inline]
    fn from(user: &str) -> Self {
        Self {
            user: user.to_owned(),
        }
    }
}

impl From<String> for UserDetailsParams {
    #[inline]
    fn from(user: String) -> Self {
        Self { user }
    }
}

impl From<&String> for UserDetailsParams {
    #[inline]
    fn from(user: &String) -> Self {
        Self { user: user.clone() }
    }
}
