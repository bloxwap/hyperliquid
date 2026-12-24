//! Local HyperCore node order book feed (`NodeBookFeed`) and read-only node info
//! adapter (`HyperCoreNodeTransport`) with explicit RPC allowlisting and fallback.
//!
//! Mirrors `packages/hyperliquid/src/core/node.ts` 1:1.

use crate::core::book::{snapshot, CoreBook, CoreLevel, MAX_SAFE_INT};
use crate::errors::{HyperliquidError, Result};
use crate::transport::base::{Endpoint, RequestTransport};
use crate::transport::http::{HttpTransport, HttpTransportOptions};
use crate::transport::runtime::{Runtime, SystemRuntime};
use async_trait::async_trait;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};
use tokio_util::sync::CancellationToken;

/// Maximum NDJSON line size accepted by [`NodeBookFeed::consume_reader`] (1 MiB).
const MAX_NODE_LINE_BYTES: usize = 1024 * 1024;

/// Explicit allowlist of 28 read-only `info` RPC types served by a local HyperCore node.
///
/// File-writing RPCs such as `fileSnapshot` are intentionally excluded and explicitly rejected.
pub const NODE_SUPPORTED_INFO_TYPES: &[&str] = &[
    "meta",
    "spotMeta",
    "clearinghouseState",
    "spotClearinghouseState",
    "openOrders",
    "exchangeStatus",
    "frontendOpenOrders",
    "liquidatable",
    "activeAssetData",
    "maxMarketOrderNtls",
    "vaultSummaries",
    "userVaultEquities",
    "leadingVaults",
    "extraAgents",
    "subAccounts",
    "userFees",
    "userRateLimit",
    "spotDeployState",
    "perpDeployAuctionStatus",
    "delegations",
    "delegatorSummary",
    "maxBuilderFee",
    "userToMultiSigSigners",
    "userRole",
    "perpsAtOpenInterestCap",
    "validatorL1Votes",
    "marginTable",
    "perpDexs",
];

/// One complete block-height book publication from a local HyperCore order book process.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeBookFrame {
    pub height: u64,
    pub coin: String,
    pub time: u64,
    pub levels: [Vec<CoreLevel>; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spread: Option<String>,
}

/// Callback invoked after a validated [`NodeBookFrame`] is ingested.
pub type NodeBookCallback = Arc<dyn Fn(&NodeBookFrame) + Send + Sync>;

struct ClearOnDrop<'a> {
    feed: &'a NodeBookFeed,
}

impl Drop for ClearOnDrop<'_> {
    fn drop(&mut self) {
        self.feed.clear();
    }
}

/// Tracks block-continuous L2 order books emitted by a local node replica process.
///
/// Enforces strict `height == prior + 1`, monotonic `time >= prior.time`, and `n >= 1`
/// on every level. Any discontinuity or corruption clears all tracked books.
pub struct NodeBookFeed {
    books: Mutex<HashMap<String, (u64, CoreBook)>>,
    on_book: Option<NodeBookCallback>,
}

impl std::fmt::Debug for NodeBookFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.books.lock().len();
        f.debug_struct("NodeBookFeed")
            .field("tracked_markets", &count)
            .finish()
    }
}

impl Default for NodeBookFeed {
    fn default() -> Self {
        Self::new()
    }
}

impl NodeBookFeed {
    /// Create a new empty `NodeBookFeed`.
    pub fn new() -> Self {
        Self {
            books: Mutex::new(HashMap::new()),
            on_book: None,
        }
    }

    /// Create a `NodeBookFeed` invoking `on_book` after each validated frame.
    pub fn with_callback<F>(on_book: F) -> Self
    where
        F: Fn(&NodeBookFrame) + Send + Sync + 'static,
    {
        Self {
            books: Mutex::new(HashMap::new()),
            on_book: Some(Arc::new(on_book)),
        }
    }

    /// Ingest and validate one [`NodeBookFrame`]. Clears all tracked books on any error.
    pub fn ingest(&self, frame: NodeBookFrame) -> Result<()> {
        let result = (|| -> Result<()> {
            if frame.height > MAX_SAFE_INT || frame.coin.is_empty() {
                return Err(HyperliquidError::transport(
                    "Invalid or discontinuous node stream",
                ));
            }
            for side in &frame.levels {
                for level in side {
                    if !level.n.is_some_and(|n| n >= 1) {
                        return Err(HyperliquidError::transport(
                            "Invalid or discontinuous node stream",
                        ));
                    }
                }
            }

            let validated = snapshot(CoreBook {
                coin: frame.coin.clone(),
                time: frame.time,
                levels: frame.levels.clone(),
            })?;

            let mut books = self.books.lock();
            if let Some((prior_height, prior_book)) = books.get(&frame.coin) {
                if frame.height != prior_height.saturating_add(1) || frame.time < prior_book.time {
                    return Err(HyperliquidError::transport(
                        "Invalid or discontinuous node stream",
                    ));
                }
            }
            books.insert(frame.coin.clone(), (frame.height, validated));
            Ok(())
        })();

        if let Err(err) = result {
            self.clear();
            return Err(err);
        }

        if let Some(ref cb) = self.on_book {
            cb(&frame);
        }
        Ok(())
    }

    /// Consume newline-delimited JSON frames from an async buffered reader (e.g., stdout
    /// or streaming HTTP body), enforcing a 1 MiB line limit and rejecting truncated trailing data.
    ///
    /// Always clears tracked books when the stream ends or errors.
    pub async fn consume_reader<R>(&self, mut reader: R) -> Result<()>
    where
        R: AsyncBufRead + Unpin,
    {
        let _guard = ClearOnDrop { feed: self };
        let mut line_buf: Vec<u8> = Vec::with_capacity(4096);

        loop {
            let chunk = reader.fill_buf().await?;
            if chunk.is_empty() {
                break;
            }

            let mut consumed = 0usize;
            while consumed < chunk.len() {
                let remaining = &chunk[consumed..];
                if let Some(nl_pos) = remaining.iter().position(|&b| b == b'\n') {
                    let segment = &remaining[..nl_pos];
                    if line_buf.len() + segment.len() > MAX_NODE_LINE_BYTES {
                        return Err(HyperliquidError::transport("Oversized node frame"));
                    }
                    line_buf.extend_from_slice(segment);
                    consumed += nl_pos + 1;

                    if !line_buf.is_empty() {
                        let frame: NodeBookFrame = serde_json::from_slice(&line_buf)?;
                        self.ingest(frame)?;
                        line_buf.clear();
                    }
                } else {
                    if line_buf.len() + remaining.len() > MAX_NODE_LINE_BYTES {
                        return Err(HyperliquidError::transport("Oversized node frame"));
                    }
                    line_buf.extend_from_slice(remaining);
                    consumed += remaining.len();
                }
            }

            reader.consume(consumed);
        }

        if !line_buf.is_empty() {
            let only_ws = line_buf.iter().all(|b| b.is_ascii_whitespace());
            if !only_ws {
                return Err(HyperliquidError::transport("Truncated node stream"));
            }
        }

        Ok(())
    }

    /// Return the latest validated [`CoreBook`] for `coin`, if available.
    pub fn book(&self, coin: &str) -> Option<CoreBook> {
        self.books.lock().get(coin).map(|(_, book)| book.clone())
    }

    /// Clear all tracked books.
    pub fn clear(&self) {
        self.books.lock().clear();
    }
}

/// Configuration options for [`HyperCoreNodeTransport`].
#[derive(Clone, Default)]
pub struct HyperCoreNodeOptions {
    /// Local node transport (defaults to `http://127.0.0.1:3001` with 1000ms timeout).
    pub node: Option<Arc<dyn RequestTransport>>,
    /// Optional upstream fallback used when a read is unsupported, stale, or fails locally.
    pub fallback: Option<Arc<dyn RequestTransport>>,
    /// Optional [`NodeBookFeed`] serving unaggregated `l2Book` reads locally when fresh.
    pub books: Option<Arc<NodeBookFeed>>,
    /// Explicit network flag; defaults to `node`/`fallback` network or mainnet (`false`).
    pub is_testnet: Option<bool>,
    /// Maximum acceptable local state age in ms. Default: `1500`.
    pub max_age_ms: Option<u64>,
    /// Optional clock runtime (defaults to [`SystemRuntime::shared`]).
    pub runtime: Option<Arc<dyn Runtime>>,
}

impl std::fmt::Debug for HyperCoreNodeOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HyperCoreNodeOptions")
            .field("has_node", &self.node.is_some())
            .field("has_fallback", &self.fallback.is_some())
            .field("has_books", &self.books.is_some())
            .field("is_testnet", &self.is_testnet)
            .field("max_age_ms", &self.max_age_ms)
            .field("has_custom_runtime", &self.runtime.is_some())
            .finish()
    }
}

/// Read-only local HyperCore node adapter implementing [`RequestTransport`].
///
/// Serves allowlisted info reads and fresh [`NodeBookFeed`] snapshots locally, checking
/// `exchangeStatus` freshness within `max_age_ms`, and transparently falling back to
/// `fallback` on unsupported, stale, or failing local reads.
pub struct HyperCoreNodeTransport {
    is_testnet: bool,
    node: Arc<dyn RequestTransport>,
    fallback: Option<Arc<dyn RequestTransport>>,
    books: Option<Arc<NodeBookFeed>>,
    runtime: Arc<dyn Runtime>,
    max_age_ms: u64,
    last_time: Mutex<Option<i64>>,
}

impl std::fmt::Debug for HyperCoreNodeTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HyperCoreNodeTransport")
            .field("is_testnet", &self.is_testnet)
            .field("max_age_ms", &self.max_age_ms)
            .field("has_fallback", &self.fallback.is_some())
            .field("has_books", &self.books.is_some())
            .finish()
    }
}

impl HyperCoreNodeTransport {
    /// Construct a new [`HyperCoreNodeTransport`].
    pub fn new(options: HyperCoreNodeOptions) -> Result<Self> {
        let is_testnet = options
            .is_testnet
            .or_else(|| options.node.as_ref().map(|n| n.is_testnet()))
            .or_else(|| options.fallback.as_ref().map(|f| f.is_testnet()))
            .unwrap_or(false);

        let node: Arc<dyn RequestTransport> = match options.node {
            Some(n) => n,
            None => Arc::new(HttpTransport::new(HttpTransportOptions {
                api_url: Some("http://127.0.0.1:3001".to_owned()),
                is_testnet: Some(is_testnet),
                timeout_ms: Some(1000),
                ..Default::default()
            })?),
        };

        if node.is_testnet() != is_testnet
            || options
                .fallback
                .as_ref()
                .is_some_and(|fb| fb.is_testnet() != is_testnet)
        {
            return Err(HyperliquidError::validation("Mixed networks"));
        }

        let max_age_ms = options.max_age_ms.unwrap_or(1500);
        let runtime = options.runtime.unwrap_or_else(SystemRuntime::shared);

        Ok(Self {
            is_testnet,
            node,
            fallback: options.fallback,
            books: options.books,
            runtime,
            max_age_ms,
            last_time: Mutex::new(None),
        })
    }

    fn fresh(&self, time: i64) -> bool {
        if time < 0 || (time as u64) > MAX_SAFE_INT {
            return false;
        }
        let age = i128::from(self.runtime.now_ms()) - i128::from(time);
        age >= -1000 && age <= i128::from(self.max_age_ms)
    }

    async fn try_local(
        &self,
        req_type: &str,
        payload: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        if req_type == "l2Book" {
            let coin = payload.get("coin").and_then(Value::as_str);
            let n_sig_figs_unset = payload.get("nSigFigs").map_or(true, Value::is_null);
            let mantissa_unset = payload.get("mantissa").map_or(true, Value::is_null);
            if let (Some(coin), true, true) = (coin, n_sig_figs_unset, mantissa_unset) {
                if !coin.is_empty() {
                    if let Some(book) = self.books.as_ref().and_then(|b| b.book(coin)) {
                        if self.fresh(book.time as i64) {
                            return Ok(serde_json::to_value(book)?);
                        }
                    }
                }
            }
        }

        if !NODE_SUPPORTED_INFO_TYPES.contains(&req_type) {
            return Err(HyperliquidError::transport("Unsupported local read"));
        }

        let need_status = req_type == "exchangeStatus"
            || !self.last_time.lock().is_some_and(|t| self.fresh(t));
        if need_status {
            let status = self
                .node
                .request(
                    Endpoint::Info,
                    &json!({ "type": "exchangeStatus" }),
                    cancel.clone(),
                )
                .await?;
            let status_time = status
                .get("time")
                .and_then(Value::as_i64)
                .ok_or_else(|| HyperliquidError::transport("Local node is stale"))?;
            if !self.fresh(status_time) {
                return Err(HyperliquidError::transport("Local node is stale"));
            }
            *self.last_time.lock() = Some(status_time);
            if req_type == "exchangeStatus" {
                return Ok(status);
            }
        }

        let response = self
            .node
            .request(Endpoint::Info, payload, cancel)
            .await?;

        let last_fresh = self.last_time.lock().is_some_and(|t| self.fresh(t));
        let ch_fresh = if req_type == "clearinghouseState" {
            response
                .get("time")
                .and_then(Value::as_i64)
                .is_some_and(|t| self.fresh(t))
        } else {
            true
        };

        if !last_fresh || !ch_fresh {
            return Err(HyperliquidError::transport("Local state expired"));
        }

        Ok(response)
    }
}

#[async_trait]
impl RequestTransport for HyperCoreNodeTransport {
    fn is_testnet(&self) -> bool {
        self.is_testnet
    }

    async fn request(
        &self,
        endpoint: Endpoint,
        payload: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        if cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(HyperliquidError::transport("Request aborted"));
        }

        let req_type = payload.get("type").and_then(Value::as_str);
        if endpoint != Endpoint::Info || req_type.is_none() || req_type == Some("fileSnapshot") {
            return Err(HyperliquidError::transport(
                "Expected a read-only info request",
            ));
        }
        let req_type = req_type.unwrap();

        match self.try_local(req_type, payload, cancel.clone()).await {
            Ok(resp) => Ok(resp),
            Err(err) => {
                if cancel
                    .as_ref()
                    .is_some_and(CancellationToken::is_cancelled)
                {
                    return Err(HyperliquidError::transport("Request aborted"));
                }
                if let Some(ref fallback) = self.fallback {
                    fallback.request(Endpoint::Info, payload, cancel).await
                } else {
                    Err(err)
                }
            }
        }
    }
}
