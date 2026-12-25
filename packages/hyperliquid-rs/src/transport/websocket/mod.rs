//! Full-featured Hyperliquid WebSocket transport (`RequestTransport` + `SubscriptionTransport`).
//!
//! Mirrors:
//! - `packages/hyperliquid/src/transport/websocket/mod.ts`
//! - `packages/hyperliquid/src/transport/websocket/_reconnectingSocket.ts`
//! - `packages/hyperliquid/src/transport/websocket/_connectionState.ts`
//! - `packages/hyperliquid/src/transport/websocket/_keepAlive.ts`
//! - `packages/hyperliquid/src/transport/websocket/_dispatcher.ts`
//! - `packages/hyperliquid/src/transport/websocket/_subscriptionManager.ts`

pub mod decompress;
pub mod quota;
pub mod routing;

pub use decompress::{compress_json_for_test, decompress_json, decompress_json_value};
pub use quota::{
    ConnectionLease, QuotaRefusal, WebSocketQuota, WebSocketQuotaOptions,
    DEFAULT_MAX_CONNECTIONS, DEFAULT_MAX_CONNECTION_ATTEMPTS_PER_MINUTE,
    DEFAULT_MAX_MESSAGES_PER_MINUTE, DEFAULT_MAX_SUBSCRIPTIONS, DEFAULT_MAX_UNIQUE_USERS,
    MAX_INFLIGHT_POSTS,
};
pub use routing::{
    extract_raw_channel_prefix, frame_route_keys, is_hex_string, is_subset, normalize_value,
    normalized_equals, payload_event_type, request_to_id, route_kind, specificity, EventDispatcher,
    ListenerCallback, ListenerId, RouteKind, KEY_SEPARATOR,
};

use crate::errors::{HyperliquidError, ReconnectingWebSocketErrorCode, Result};
use crate::transport::base::{
    Endpoint, RawSubscriptionListener, RequestTransport, SubscribeOptions, Subscription,
    SubscriptionListener, SubscriptionTransport,
};
use crate::transport::network::{
    resolve_transport_is_testnet, MAINNET_API_WS_URL, MAINNET_RPC_WS_URL, TESTNET_API_WS_URL,
    TESTNET_RPC_WS_URL,
};
use crate::transport::redact::{redact_signature, redact_signature_in_place};
use crate::transport::runtime::{Runtime, SystemRuntime};
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use indexmap::IndexMap;
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot, watch, Notify};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

/// Re-exported official WebSocket endpoint URLs for convenience.
pub const MAINNET_WS_URL: &str = MAINNET_API_WS_URL;
pub const TESTNET_WS_URL: &str = TESTNET_API_WS_URL;
pub const MAINNET_EXPLORER_WS_URL: &str = MAINNET_RPC_WS_URL;
pub const TESTNET_EXPLORER_WS_URL: &str = TESTNET_RPC_WS_URL;

// =============================================================================
// Public options & connection state
// =============================================================================

/// Connection lifecycle state of [`WebSocketTransport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WebSocketConnectionState {
    /// Initial connection attempt, or retrying before the first open.
    Connecting,
    /// Socket is currently open and ready.
    Connected,
    /// Socket dropped after being open; automatic reconnection is in progress.
    Reconnecting,
    /// Permanently terminated (`close()` or retry limit exhausted). Final state.
    Disconnected,
}

/// Keep-alive ping/pong watchdog configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebSocketKeepAliveOptions {
    /// Interval between `{"method":"ping"}` frames while connected (ms). Default: `5_000`.
    pub interval_ms: u64,
    /// Deadline to wait for `{"channel":"pong"}` before forcing reconnect (ms). Default: `3_000`.
    pub timeout_ms: u64,
}

impl Default for WebSocketKeepAliveOptions {
    fn default() -> Self {
        Self {
            interval_ms: 5_000,
            timeout_ms: 3_000,
        }
    }
}

/// Reconnection backoff and lifecycle timeouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectOptions {
    /// Maximum consecutive failed reconnect attempts (`None` = infinite). Default: `None`.
    pub max_retries: Option<usize>,
    /// Handshake timeout per connection attempt (ms). Default: `10_000`.
    pub connection_timeout_ms: u64,
    /// Duration a connection must stay open before resetting `retry_count` to 0 (ms). Default: `3_000`.
    pub stable_timeout_ms: u64,
    /// Base delay for equal-jitter exponential backoff (ms). Default: `150`.
    pub base_delay_ms: u64,
    /// Maximum delay cap for exponential backoff (ms). Default: `10_000`.
    pub max_delay_ms: u64,
}

impl Default for ReconnectOptions {
    fn default() -> Self {
        Self {
            max_retries: None,
            connection_timeout_ms: 10_000,
            stable_timeout_ms: 3_000,
            base_delay_ms: 150,
            max_delay_ms: 10_000,
        }
    }
}

/// Configuration options for [`WebSocketTransport`].
#[derive(Clone)]
pub struct WebSocketTransportOptions {
    /// Explicit testnet flag. When `None`, derived from known Hyperliquid hosts (defaulting to mainnet).
    pub is_testnet: Option<bool>,
    /// Custom WebSocket URL (defaults to mainnet/testnet API WS URL).
    pub url: Option<String>,
    /// Per-request confirmation timeout (ms). `None` disables timeouts. Default: `Some(10_000)`.
    pub timeout_ms: Option<u64>,
    /// Reconnection backoff and handshake timeouts.
    pub reconnect: ReconnectOptions,
    /// Keep-alive ping/pong watchdog settings.
    pub keep_alive: WebSocketKeepAliveOptions,
    /// Automatically re-subscribe surviving subscriptions after reconnection. Default: `true`.
    pub resubscribe: bool,
    /// Per-IP quota budget. Defaults to [`WebSocketQuota::shared`] for the resolved network.
    pub quota: Option<Arc<WebSocketQuota>>,
    /// Clock / randomness source for backoff jitter.
    pub runtime: Option<Arc<dyn Runtime>>,
}

impl Default for WebSocketTransportOptions {
    fn default() -> Self {
        Self {
            is_testnet: None,
            url: None,
            timeout_ms: Some(10_000),
            reconnect: ReconnectOptions::default(),
            keep_alive: WebSocketKeepAliveOptions::default(),
            resubscribe: true,
            quota: None,
            runtime: None,
        }
    }
}

// =============================================================================
// Internal dispatcher & subscription state
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestMethod {
    Post,
    Subscribe,
    Unsubscribe,
}

impl RequestMethod {
    #[inline]
    const fn as_str(self) -> &'static str {
        match self {
            Self::Post => "post",
            Self::Subscribe => "subscribe",
            Self::Unsubscribe => "unsubscribe",
        }
    }
}

struct RequestLifecycle {
    sent: AtomicBool,
    cancel: CancellationToken,
}

impl RequestLifecycle {
    fn new() -> Self {
        Self {
            sent: AtomicBool::new(false),
            cancel: CancellationToken::new(),
        }
    }
}

type DiscriminatorKey = (Option<String>, Option<String>, Option<String>, Option<String>);

struct EchoMeta {
    id: String,
    request: Value,
    cached_specificity: Option<usize>,
    bucket_key: Option<DiscriminatorKey>,
}

impl EchoMeta {
    fn new(id: String, request: Value) -> Self {
        Self {
            id,
            request,
            cached_specificity: None,
            bucket_key: None,
        }
    }

    fn specificity(&mut self) -> usize {
        if let Some(s) = self.cached_specificity {
            return s;
        }
        let s = specificity(&self.request);
        self.cached_specificity = Some(s);
        s
    }
}

struct PendingRequest {
    seq: u64,
    method: RequestMethod,
    post_id: Option<u64>,
    echo: Option<EchoMeta>,
    frame: String,
    sent: bool,
    lifecycle: Option<Arc<RequestLifecycle>>,
    tx: oneshot::Sender<Result<Value>>,
}

struct RequestQueueState {
    next_seq: u64,
    pending: IndexMap<u64, PendingRequest>,
    posts: FxHashMap<u64, u64>,
    by_echo_id: FxHashMap<String, VecDeque<u64>>,
    echo_fifo: VecDeque<u64>,
    echo_candidates: Option<FxHashMap<DiscriminatorKey, Vec<u64>>>,
}

impl RequestQueueState {
    fn new() -> Self {
        Self {
            next_seq: 1,
            pending: IndexMap::new(),
            posts: FxHashMap::default(),
            by_echo_id: FxHashMap::default(),
            echo_fifo: VecDeque::new(),
            echo_candidates: None,
        }
    }

    fn enqueue(&mut self, mut entry: PendingRequest) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        entry.seq = seq;

        if let Some(post_id) = entry.post_id {
            self.posts.insert(post_id, seq);
        }
        if let Some(ref mut echo) = entry.echo {
            self.by_echo_id
                .entry(echo.id.clone())
                .or_default()
                .push_back(seq);
            self.echo_fifo.push_back(seq);
            if let Some(ref mut candidates) = self.echo_candidates {
                let key = echo_discriminators(&echo.request);
                echo.bucket_key = Some(key.clone());
                candidates.entry(key).or_default().push(seq);
            }
        }
        self.pending.insert(seq, entry);
        seq
    }

    fn dequeue(&mut self, seq: u64) -> Option<PendingRequest> {
        let entry = self.pending.shift_remove(&seq)?;
        if let Some(post_id) = entry.post_id {
            self.posts.remove(&post_id);
        }
        if let Some(ref echo) = entry.echo {
            if let Some(bucket) = self.by_echo_id.get_mut(&echo.id) {
                if let Some(pos) = bucket.iter().position(|&s| s == seq) {
                    bucket.remove(pos);
                }
                if bucket.is_empty() {
                    self.by_echo_id.remove(&echo.id);
                }
            }
            if let (Some(ref key), Some(ref mut candidates)) =
                (&echo.bucket_key, &mut self.echo_candidates)
            {
                if let Some(vec) = candidates.get_mut(key) {
                    if let Some(pos) = vec.iter().position(|&s| s == seq) {
                        vec.swap_remove(pos);
                    }
                    if vec.is_empty() {
                        candidates.remove(key);
                    }
                }
            }
            // Compact stale settled entries from echo_fifo periodically.
            if self.echo_fifo.len() > 2 * self.pending.len() + 32 {
                let pending = &self.pending;
                self.echo_fifo.retain(|s| pending.contains_key(s));
            }
        }
        Some(entry)
    }

    fn oldest_echo_seq(&mut self) -> Option<u64> {
        while let Some(&front) = self.echo_fifo.front() {
            if self.pending.contains_key(&front) {
                return Some(front);
            }
            self.echo_fifo.pop_front();
        }
        None
    }

    /// 4-tier echo matching:
    /// 1. Verbatim JSON string O(1) bucket lookup
    /// 2. FIFO head probe via zero-alloc `normalized_equals`
    /// 3. Normalized ID O(1) bucket lookup + `is_subset`
    /// 4. Discriminator-bucketed subset scan choosing highest `specificity`, earliest `seq`
    fn find_by_echo(&mut self, echo: &Value) -> Option<u64> {
        // Tier 1: Verbatim exact match
        if let Ok(verbatim) = serde_json::to_string(echo) {
            if let Some(bucket) = self.by_echo_id.get(&verbatim) {
                for &seq in bucket {
                    if self.pending.contains_key(&seq) {
                        return Some(seq);
                    }
                }
            }
        }

        // Tier 2: FIFO head probe (zero normalize on in-order server echoes with reordered keys)
        if let Some(head_seq) = self.oldest_echo_seq() {
            if let Some(entry) = self.pending.get(&head_seq) {
                if let Some(ref meta) = entry.echo {
                    if normalized_equals(&meta.request, echo) {
                        return Some(head_seq);
                    }
                }
            }
        }

        // Tier 3: Normalized ID O(1) lookup
        let norm_id = request_to_id(echo);
        if let Some(bucket) = self.by_echo_id.get(&norm_id) {
            for &seq in bucket {
                if let Some(entry) = self.pending.get(&seq) {
                    if let Some(ref meta) = entry.echo {
                        if is_subset(&meta.request, echo) {
                            return Some(seq);
                        }
                    }
                }
            }
        }

        // Tier 4: Rewritten server echo fallback via discriminator buckets + highest specificity
        if self.echo_candidates.is_none() {
            let mut candidates: FxHashMap<DiscriminatorKey, Vec<u64>> = FxHashMap::default();
            for (&seq, entry) in self.pending.iter_mut() {
                if let Some(ref mut meta) = entry.echo {
                    let key = echo_discriminators(&meta.request);
                    meta.bucket_key = Some(key.clone());
                    candidates.entry(key).or_default().push(seq);
                }
            }
            self.echo_candidates = Some(candidates);
        }

        let (method, sub_type, coin, user) = echo_discriminators(echo);
        let type_opts: [Option<String>; 2] = if sub_type.is_some() {
            [sub_type, None]
        } else {
            [None, None]
        };
        let coin_opts: [Option<String>; 2] = if coin.is_some() {
            [coin, None]
        } else {
            [None, None]
        };
        let user_opts: [Option<String>; 2] = if user.is_some() {
            [user, None]
        } else {
            [None, None]
        };

        let type_len = if type_opts[0].is_some() { 2 } else { 1 };
        let coin_len = if coin_opts[0].is_some() { 2 } else { 1 };
        let user_len = if user_opts[0].is_some() { 2 } else { 1 };

        let mut candidate_seqs: Vec<u64> = Vec::new();
        if let Some(ref candidates) = self.echo_candidates {
            for t in &type_opts[..type_len] {
                for c in &coin_opts[..coin_len] {
                    for u in &user_opts[..user_len] {
                        let key = (method.clone(), t.clone(), c.clone(), u.clone());
                        if let Some(seqs) = candidates.get(&key) {
                            candidate_seqs.extend_from_slice(seqs);
                        }
                    }
                }
            }
        }

        let mut best: Option<(u64, usize)> = None;
        for seq in candidate_seqs {
            let Some(entry) = self.pending.get_mut(&seq) else {
                continue;
            };
            let Some(ref mut meta) = entry.echo else {
                continue;
            };
            if !is_subset(&meta.request, echo) {
                continue;
            }
            let score = meta.specificity();
            let is_better = match best {
                None => true,
                Some((best_seq, best_score)) => {
                    score > best_score || (score == best_score && seq < best_seq)
                }
            };
            if is_better {
                best = Some((seq, score));
            }
        }
        best.map(|(seq, _)| seq)
    }

    fn drain_all(&mut self) -> Vec<PendingRequest> {
        self.posts.clear();
        self.by_echo_id.clear();
        self.echo_fifo.clear();
        if let Some(ref mut c) = self.echo_candidates {
            c.clear();
        }
        self.pending.drain(..).map(|(_, entry)| entry).collect()
    }
}

fn echo_discriminators(request: &Value) -> DiscriminatorKey {
    let atom = |v: Option<&Value>| -> Option<String> {
        let s = v?.as_str()?;
        if is_hex_string(s) && s.bytes().any(|b| b.is_ascii_uppercase()) {
            Some(s.to_ascii_lowercase())
        } else {
            Some(s.to_owned())
        }
    };
    let method = atom(request.get("method"));
    let sub = request.get("subscription");
    let sub_type = atom(sub.and_then(|s| s.get("type")));
    let coin = atom(sub.and_then(|s| s.get("coin")));
    let user = atom(sub.and_then(|s| s.get("user")));
    (method, sub_type, coin, user)
}

// =============================================================================
// Subscription Manager state
// =============================================================================

#[derive(Debug, Clone)]
enum ConfirmState {
    Pending,
    Confirmed,
    Failed(String),
}

struct LeaseEntry {
    event_type: String,
    listener_id: ListenerId,
    confirmed: bool,
    on_error: Option<Arc<dyn Fn(&HyperliquidError) + Send + Sync>>,
    failure_token: CancellationToken,
    failure_reason: Arc<Mutex<Option<String>>>,
}

struct SubscriptionEntry {
    generation: u64,
    payload: Value,
    user: Option<String>,
    leases: FxHashMap<u64, LeaseEntry>,
    confirm_tx: watch::Sender<ConfirmState>,
    promise_finished: bool,
    request: Arc<RequestLifecycle>,
    failure: Option<String>,
}

struct SubscriptionManagerState {
    next_generation: u64,
    next_lease_id: u64,
    subscriptions: FxHashMap<String, SubscriptionEntry>,
}

impl SubscriptionManagerState {
    fn new() -> Self {
        Self {
            next_generation: 1,
            next_lease_id: 1,
            subscriptions: FxHashMap::default(),
        }
    }
}

/// Snapshot of confirmed lease notifications to fire outside locks.
struct LeaseFailureNotification {
    failure_token: CancellationToken,
    failure_reason: Arc<Mutex<Option<String>>>,
    on_error: Option<Arc<dyn Fn(&HyperliquidError) + Send + Sync>>,
}

// =============================================================================
// Connection actor state & control commands
// =============================================================================

enum ControlCmd {
    Reconnect(oneshot::Sender<()>),
    Close(oneshot::Sender<()>),
}

/// Maximum queued outbound text frames per active WebSocket connection before backpressure errors.
const MAX_OUTBOUND_QUEUE: usize = 4_096;

struct ConnLifecycle {
    state: WebSocketConnectionState,
    ever_opened: bool,
    is_open: bool,
    active_tx: Option<mpsc::Sender<String>>,
    terminated: bool,
    termination_code: Option<ReconnectingWebSocketErrorCode>,
    termination_message: Option<String>,
}

struct TransportInner {
    is_testnet: bool,
    url: String,
    reconnect_opts: ReconnectOptions,
    keep_alive_opts: WebSocketKeepAliveOptions,
    resubscribe: AtomicBool,
    timeout_ms: Mutex<Option<u64>>,
    quota: Arc<WebSocketQuota>,
    runtime: Arc<dyn Runtime>,
    events: Arc<EventDispatcher>,
    conn: Mutex<ConnLifecycle>,
    state_tx: broadcast::Sender<WebSocketConnectionState>,
    ready_notify: Notify,
    pong_notify: Notify,
    pong_count: AtomicU64,
    termination_token: CancellationToken,
    next_post_id: AtomicU64,
    req_queue: Mutex<RequestQueueState>,
    subs: Mutex<SubscriptionManagerState>,
    ctrl_tx: mpsc::UnboundedSender<ControlCmd>,
}

impl TransportInner {
    #[inline]
    fn is_open(&self) -> bool {
        self.conn.lock().is_open
    }

    #[inline]
    fn is_terminated(&self) -> bool {
        self.conn.lock().terminated
    }

    #[inline]
    fn current_timeout_ms(&self) -> Option<u64> {
        *self.timeout_ms.lock()
    }

    fn set_connection_state_locked(
        &self,
        conn: &mut ConnLifecycle,
        next: WebSocketConnectionState,
    ) {
        if conn.state != next {
            conn.state = next;
            let _ = self.state_tx.send(next);
        }
    }

    fn send_post_or_sub(
        self: &Arc<Self>,
        method: RequestMethod,
        frame: String,
        post_id: Option<u64>,
        echo: Option<EchoMeta>,
        lifecycle: Option<Arc<RequestLifecycle>>,
    ) -> Result<(u64, oneshot::Receiver<Result<Value>>)> {
        let (tx, rx) = oneshot::channel();
        // Read connection status and active sender first, then enqueue under req_queue lock.
        // Note: acquiring `conn` then `req_queue`? Wait — keep lock order strictly:
        // ALWAYS acquire `req_queue` FIRST, then `conn` (never `conn` then `req_queue`)!
        let mut queue = self.req_queue.lock();
        let (is_open, active_tx, terminated) = {
            let conn = self.conn.lock();
            (conn.is_open, conn.active_tx.clone(), conn.terminated)
        };

        if terminated {
            let req_snap = redact_frame_request(&frame, method == RequestMethod::Post);
            return Err(HyperliquidError::ws_request(
                "WebSocket connection permanently terminated",
                req_snap,
            ));
        }

        let mut sent = false;
        if is_open {
            if let Some(sender) = active_tx {
                if let Some(ref lc) = lifecycle {
                    lc.sent.store(true, Ordering::Release);
                }
                match sender.try_send(frame.clone()) {
                    Ok(()) => {
                        sent = true;
                        if method == RequestMethod::Post {
                            self.quota.charge_send();
                        }
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        let req_snap = redact_frame_request(&frame, method == RequestMethod::Post);
                        return Err(HyperliquidError::ws_request(
                            "WebSocket outbound queue full",
                            req_snap,
                        ));
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        let req_snap = redact_frame_request(&frame, method == RequestMethod::Post);
                        return Err(HyperliquidError::ws_request(
                            "WebSocket connection closed",
                            req_snap,
                        ));
                    }
                }
            }
        }

        let seq = queue.enqueue(PendingRequest {
            seq: 0,
            method,
            post_id,
            echo,
            frame,
            sent,
            lifecycle,
            tx,
        });
        Ok((seq, rx))
    }

    /// Executes a `post`, `subscribe`, or `unsubscribe` request with pacing, timeout, and cancellation.
    async fn execute_request(
        self: &Arc<Self>,
        method: RequestMethod,
        payload_or_sub: Value,
        raw_post_json: Option<(Endpoint, String)>,
        precomputed_sub_id: Option<String>,
        cancel: Option<CancellationToken>,
        lifecycle: Option<Arc<RequestLifecycle>>,
    ) -> Result<Value> {
        // 1. Check immediate caller abort or termination before spending any quota.
        if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Err(HyperliquidError::ws_request(
                "Request aborted",
                Some(redact_signature(&payload_or_sub)),
            ));
        }
        if lifecycle
            .as_ref()
            .is_some_and(|lc| lc.cancel.is_cancelled())
        {
            return Err(HyperliquidError::ws_request(
                "Request aborted",
                Some(redact_signature(&payload_or_sub)),
            ));
        }
        if self.is_terminated() {
            return Err(HyperliquidError::ws_request(
                "WebSocket connection permanently terminated",
                Some(redact_signature(&payload_or_sub)),
            ));
        }

        // 2. Pace `subscribe` / `unsubscribe` BEFORE arming timeout.
        //    `post` frames NEVER wait on pacing (they call `charge_send` on dispatch).
        if method != RequestMethod::Post && !self.quota.try_acquire_send() {
            let pacing_cancel = CancellationToken::new();
            let pacing_fut = self.quota.acquire_send(Some(pacing_cancel.clone()));
            tokio::pin!(pacing_fut);

            let lc_cancel = lifecycle.as_ref().map(|lc| lc.cancel.clone());
            let term = self.termination_token.clone();

            let paced_res = tokio::select! {
                biased;
                _ = async {
                    match &cancel {
                        Some(tok) => tok.cancelled().await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    pacing_cancel.cancel();
                    Err(HyperliquidError::ws_request("Request aborted", Some(redact_signature(&payload_or_sub))))
                }
                _ = async {
                    match &lc_cancel {
                        Some(tok) => tok.cancelled().await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    pacing_cancel.cancel();
                    Err(HyperliquidError::ws_request("Request aborted", Some(redact_signature(&payload_or_sub))))
                }
                _ = term.cancelled() => {
                    pacing_cancel.cancel();
                    Err(HyperliquidError::ws_request("WebSocket connection permanently terminated", Some(redact_signature(&payload_or_sub))))
                }
                res = &mut pacing_fut => res,
            };
            paced_res?;
        }

        // Re-check abort / termination after pacing.
        if cancel.as_ref().is_some_and(CancellationToken::is_cancelled)
            || lifecycle
                .as_ref()
                .is_some_and(|lc| lc.cancel.is_cancelled())
        {
            return Err(HyperliquidError::ws_request(
                "Request aborted",
                Some(redact_signature(&payload_or_sub)),
            ));
        }
        if self.is_terminated() {
            return Err(HyperliquidError::ws_request(
                "WebSocket connection permanently terminated",
                Some(redact_signature(&payload_or_sub)),
            ));
        }

        // 3. Build wire frame and echo metadata.
        let (frame, post_id, echo) = match method {
            RequestMethod::Post => {
                let id = self.next_post_id.fetch_add(1, Ordering::Relaxed) + 1;
                let frame = if let Some((ep, raw_json)) = raw_post_json {
                    let req_type = match ep {
                        Endpoint::Exchange => "action",
                        Endpoint::Info => "info",
                        Endpoint::Explorer => "explorer",
                    };
                    format!(
                        r#"{{"method":"post","id":{id},"request":{{"type":"{req_type}","payload":{raw_json}}}}}"#
                    )
                } else {
                    let env = json!({
                        "method": "post",
                        "id": id,
                        "request": payload_or_sub,
                    });
                    serde_json::to_string(&env)?
                };
                (frame, Some(id), None)
            }
            RequestMethod::Subscribe | RequestMethod::Unsubscribe => {
                let m = method.as_str();
                if let Some(sub_id) = precomputed_sub_id {
                    // `payload_or_sub` is already normalized snapshot.
                    let echo_id = format!(r#"{{"method":"{m}","subscription":{sub_id}}}"#);
                    let norm_env = json!({
                        "method": m,
                        "subscription": payload_or_sub,
                    });
                    let frame = echo_id.clone();
                    (frame, None, Some(EchoMeta::new(echo_id, norm_env)))
                } else {
                    let raw_env = json!({
                        "method": m,
                        "subscription": payload_or_sub,
                    });
                    let norm_env = normalize_value(&raw_env);
                    let echo_id = serde_json::to_string(&norm_env)?;
                    let frame = serde_json::to_string(&raw_env)?;
                    (frame, None, Some(EchoMeta::new(echo_id, norm_env)))
                }
            }
        };

        // 4. Send immediately or enqueue while disconnected.
        let frame_for_err = frame.clone();
        let (seq, rx) = self.send_post_or_sub(method, frame, post_id, echo, lifecycle.clone())?;

        // Drop guard ensures that if this future is dropped externally, `seq` is dequeued cleanly.
        struct PendingGuard {
            inner: Arc<TransportInner>,
            seq: u64,
            armed: bool,
        }
        impl Drop for PendingGuard {
            fn drop(&mut self) {
                if self.armed {
                    self.inner.req_queue.lock().dequeue(self.seq);
                }
            }
        }
        let mut guard = PendingGuard {
            inner: Arc::clone(self),
            seq,
            armed: true,
        };

        // 5. Await response racing against timeout, caller cancel, lifecycle cancel, and termination.
        let timeout_ms = self.current_timeout_ms();
        let lc_cancel = lifecycle.as_ref().map(|lc| lc.cancel.clone());
        let term = self.termination_token.clone();

        let outcome = tokio::select! {
            res = rx => {
                guard.armed = false;
                match res {
                    Ok(val_res) => val_res,
                    Err(_) => Err(HyperliquidError::ws_request(
                        "WebSocket connection closed",
                        redact_frame_request(&frame_for_err, method == RequestMethod::Post),
                    )),
                }
            }
            _ = async {
                match timeout_ms {
                    Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                guard.armed = false;
                self.req_queue.lock().dequeue(seq);
                let ms = timeout_ms.unwrap_or(0);
                Err(HyperliquidError::ws_request(
                    format!("Request timed out after {ms} ms"),
                    redact_frame_request(&frame_for_err, method == RequestMethod::Post),
                ))
            }
            _ = async {
                match &cancel {
                    Some(tok) => tok.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                guard.armed = false;
                self.req_queue.lock().dequeue(seq);
                Err(HyperliquidError::ws_request(
                    "Request aborted",
                    redact_frame_request(&frame_for_err, method == RequestMethod::Post),
                ))
            }
            _ = async {
                match &lc_cancel {
                    Some(tok) => tok.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                guard.armed = false;
                self.req_queue.lock().dequeue(seq);
                Err(HyperliquidError::ws_request(
                    "Request aborted",
                    redact_frame_request(&frame_for_err, method == RequestMethod::Post),
                ))
            }
            _ = term.cancelled() => {
                guard.armed = false;
                self.req_queue.lock().dequeue(seq);
                Err(HyperliquidError::ws_request(
                    "WebSocket connection permanently terminated",
                    redact_frame_request(&frame_for_err, method == RequestMethod::Post),
                ))
            }
        };

        outcome
    }

    // -------------------------------------------------------------------------
    // System frame handlers (`subscriptionResponse`, `post`, `error`, `pong`)
    // -------------------------------------------------------------------------

    fn handle_subscription_response(&self, detail: Value) {
        let matched = {
            let mut queue = self.req_queue.lock();
            queue.find_by_echo(&detail).and_then(|seq| queue.dequeue(seq))
        };
        if let Some(pending) = matched {
            let _ = pending.tx.send(Ok(detail));
        }
    }

    fn handle_post_response(&self, detail: Value) {
        let Some(id) = detail.get("id").and_then(Value::as_u64) else {
            return;
        };
        let pending = {
            let mut queue = self.req_queue.lock();
            queue
                .posts
                .get(&id)
                .copied()
                .and_then(|seq| queue.dequeue(seq))
        };
        let Some(pending) = pending else {
            return;
        };

        let make_malformed = |frame: &str, detail: &Value| {
            HyperliquidError::ws_request(
                format!("Malformed post response: {detail}"),
                redact_frame_request(frame, true),
            )
        };

        let Some(resp_obj) = detail.get("response").and_then(Value::as_object) else {
            let _ = pending.tx.send(Err(make_malformed(&pending.frame, &detail)));
            return;
        };
        let Some(resp_type) = resp_obj.get("type").and_then(Value::as_str) else {
            let _ = pending.tx.send(Err(make_malformed(&pending.frame, &detail)));
            return;
        };

        match resp_type {
            "error" => {
                let msg = resp_obj
                    .get("payload")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("Malformed post response: {detail}"));
                let _ = pending.tx.send(Err(HyperliquidError::ws_request(
                    msg,
                    redact_frame_request(&pending.frame, true),
                )));
            }
            "info" => {
                let data = resp_obj
                    .get("payload")
                    .and_then(Value::as_object)
                    .and_then(|p| p.get("data"))
                    .cloned();
                match data {
                    Some(val) => {
                        let _ = pending.tx.send(Ok(val));
                    }
                    None => {
                        let _ = pending.tx.send(Err(make_malformed(&pending.frame, &detail)));
                    }
                }
            }
            "action" => {
                let valid = resp_obj
                    .get("payload")
                    .and_then(Value::as_object)
                    .is_some_and(|payload| {
                        let status_ok = matches!(
                            payload.get("status").and_then(Value::as_str),
                            Some("ok" | "err")
                        );
                        let inner_ok = match payload.get("response") {
                            Some(Value::String(_)) => true,
                            Some(Value::Object(inner)) => {
                                inner.get("type").is_some_and(Value::is_string)
                            }
                            _ => false,
                        };
                        status_ok && inner_ok
                    });
                if valid {
                    let payload = resp_obj.get("payload").cloned().unwrap_or(Value::Null);
                    let _ = pending.tx.send(Ok(payload));
                } else {
                    let _ = pending.tx.send(Err(make_malformed(&pending.frame, &detail)));
                }
            }
            other => {
                let _ = pending.tx.send(Err(HyperliquidError::ws_request(
                    format!("Unknown post response type \"{other}\""),
                    redact_frame_request(&pending.frame, true),
                )));
            }
        }
    }

    fn handle_error_event(&self, detail: Value) {
        let Some(text) = detail.as_str() else {
            return;
        };

        // 1. Trailing `id=<digits>` (e.g. `too many pending post requests id=1234`)
        if let Some(post_id) = parse_trailing_post_id(text) {
            let pending = {
                let mut queue = self.req_queue.lock();
                queue
                    .posts
                    .get(&post_id)
                    .copied()
                    .and_then(|seq| queue.dequeue(seq))
            };
            if let Some(p) = pending {
                let err = HyperliquidError::ws_request(
                    text,
                    redact_frame_request(&p.frame, p.method == RequestMethod::Post),
                );
                let _ = p.tx.send(Err(err));
            }
            return;
        }

        // 2. Embedded `{...}` JSON payload
        let Some(start) = text.find('{') else {
            return;
        };
        let Some(end) = text.rfind('}') else {
            return;
        };
        if end < start {
            return;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(&text[start..=end]) else {
            return;
        };
        let Some(obj) = parsed.as_object() else {
            return;
        };

        // 2a. Post envelope echo carries numeric `id`
        if let Some(post_id) = obj.get("id").and_then(Value::as_u64) {
            let pending = {
                let mut queue = self.req_queue.lock();
                queue
                    .posts
                    .get(&post_id)
                    .copied()
                    .and_then(|seq| queue.dequeue(seq))
            };
            if let Some(p) = pending {
                let err = HyperliquidError::ws_request(text, redact_frame_request(&p.frame, true));
                let _ = p.tx.send(Err(err));
            }
            return;
        }

        // 2b. Full subscribe/unsubscribe envelope echo carries `subscription` object
        if obj.get("subscription").is_some_and(Value::is_object) {
            let pending = {
                let mut queue = self.req_queue.lock();
                queue
                    .find_by_echo(&parsed)
                    .and_then(|seq| queue.dequeue(seq))
            };
            if let Some(p) = pending {
                let err = HyperliquidError::ws_request(text, redact_frame_request(&p.frame, false));
                let _ = p.tx.send(Err(err));
            }
            return;
        }

        // 2c. Prefix-specific bare subscription payload echoes
        let wrapped_method = if text.starts_with("Already subscribed")
            || text.starts_with("Invalid subscription")
        {
            Some("subscribe")
        } else if text.starts_with("Already unsubscribed") {
            Some("unsubscribe")
        } else {
            None
        };

        if let Some(m) = wrapped_method {
            let envelope = json!({
                "method": m,
                "subscription": parsed,
            });
            let pending = {
                let mut queue = self.req_queue.lock();
                queue
                    .find_by_echo(&envelope)
                    .and_then(|seq| queue.dequeue(seq))
            };
            if let Some(p) = pending {
                let err = HyperliquidError::ws_request(text, redact_frame_request(&p.frame, false));
                let _ = p.tx.send(Err(err));
            }
        }
    }

    // -------------------------------------------------------------------------
    // Lifecycle hooks (`on_open`, `on_disconnect`, `fail_subscription`, `retire_lease`)
    // -------------------------------------------------------------------------

    /// Called when a WebSocket handshake completes. Returns `false` if already terminated.
    fn on_socket_open(self: &Arc<Self>, tx: mpsc::Sender<String>) -> bool {
        // Flush queued unsent requests atomically with setting `is_open = true`
        // (preserving lock order: `req_queue` -> `conn`).
        {
            let mut queue = self.req_queue.lock();
            {
                let mut conn = self.conn.lock();
                if conn.terminated {
                    return false;
                }
                conn.ever_opened = true;
                conn.is_open = true;
                conn.active_tx = Some(tx.clone());
                self.set_connection_state_locked(&mut conn, WebSocketConnectionState::Connected);
            }
            for (_, entry) in queue.pending.iter_mut() {
                if !entry.sent {
                    if tx.try_send(entry.frame.clone()).is_ok() {
                        entry.sent = true;
                        if let Some(ref lc) = entry.lifecycle {
                            lc.sent.store(true, Ordering::Release);
                        }
                        if entry.method == RequestMethod::Post {
                            self.quota.charge_send();
                        }
                    }
                }
            }
        }
        self.ready_notify.notify_waiters();

        // Resubscribe surviving completed subscriptions (or fail them if resubscribe was disabled).
        self.resubscribe_on_open();
        true
    }

    fn resubscribe_on_open(self: &Arc<Self>) {
        let should_resub = self.resubscribe.load(Ordering::Acquire);
        let mut to_fail: Vec<(String, u64)> = Vec::new();
        let mut to_resub: Vec<(String, u64, Value, Arc<RequestLifecycle>, watch::Sender<ConfirmState>)> =
            Vec::new();

        {
            let mut mgr = self.subs.lock();
            for (id, entry) in mgr.subscriptions.iter_mut() {
                if !entry.promise_finished {
                    continue;
                }
                if !should_resub {
                    to_fail.push((id.clone(), entry.generation));
                } else {
                    let lc = Arc::new(RequestLifecycle::new());
                    let (ctx, _) = watch::channel(ConfirmState::Pending);
                    entry.request = Arc::clone(&lc);
                    entry.confirm_tx = ctx.clone();
                    entry.promise_finished = false;
                    to_resub.push((id.clone(), entry.generation, entry.payload.clone(), lc, ctx));
                }
            }
        }

        for (id, generation) in to_fail {
            self.fail_subscription(&id, generation, "WebSocket connection closed".to_owned());
        }

        for (id, generation, payload, lc, confirm_tx) in to_resub {
            let inner = Arc::clone(self);
            tokio::spawn(async move {
                let res = inner
                    .execute_request(
                        RequestMethod::Subscribe,
                        payload,
                        None,
                        Some(id.clone()),
                        None,
                        Some(lc),
                    )
                    .await;
                match res {
                    Ok(_) => {
                        {
                            let mut mgr = inner.subs.lock();
                            if let Some(entry) = mgr.subscriptions.get_mut(&id) {
                                if entry.generation == generation {
                                    entry.promise_finished = true;
                                }
                            }
                        }
                        let _ = confirm_tx.send(ConfirmState::Confirmed);
                    }
                    Err(err) => {
                        {
                            let mut mgr = inner.subs.lock();
                            if let Some(entry) = mgr.subscriptions.get_mut(&id) {
                                if entry.generation == generation {
                                    entry.promise_finished = true;
                                }
                            }
                        }
                        let msg = err.to_string();
                        // Match `_subscriptionManager.ts` lines 378-386:
                        // If the socket is still OPEN, the server rejected or timed out the
                        // re-subscription — tear down the subscription and notify callers.
                        // If the socket closed mid-resubscribe, keep the entry so the next
                        // open retries it!
                        if inner.is_open() {
                            inner.fail_subscription(&id, generation, msg.clone());
                        }
                        let _ = confirm_tx.send(ConfirmState::Failed(msg));
                    }
                }
            });
        }
    }

    fn on_socket_disconnect(
        &self,
        terminal: Option<(ReconnectingWebSocketErrorCode, String)>,
    ) {
        let (is_terminal, abandoned) = {
            let mut queue = self.req_queue.lock();
            let is_terminal = {
                let mut conn = self.conn.lock();
                conn.is_open = false;
                conn.active_tx = None;
                if let Some((code, msg)) = terminal {
                    if !conn.terminated {
                        conn.terminated = true;
                        conn.termination_code = Some(code);
                        conn.termination_message = Some(msg);
                    }
                }
                let next_state = if conn.terminated {
                    WebSocketConnectionState::Disconnected
                } else if conn.ever_opened {
                    WebSocketConnectionState::Reconnecting
                } else {
                    WebSocketConnectionState::Connecting
                };
                self.set_connection_state_locked(&mut conn, next_state);
                conn.terminated
            };
            let abandoned = queue.drain_all();
            (is_terminal, abandoned)
        };

        if is_terminal {
            self.termination_token.cancel();
            self.ready_notify.notify_waiters();
        }

        for entry in abandoned {
            let msg = if is_terminal {
                "WebSocket connection permanently terminated"
            } else if entry.sent {
                "WebSocket connection closed"
            } else {
                "WebSocket connection closed before the request was sent"
            };
            let err = HyperliquidError::ws_request(
                msg,
                redact_frame_request(&entry.frame, entry.method == RequestMethod::Post),
            );
            let _ = entry.tx.send(Err(err));
        }

        if is_terminal || !self.resubscribe.load(Ordering::Acquire) {
            let reason = if is_terminal {
                "WebSocket connection permanently terminated".to_owned()
            } else {
                "WebSocket connection closed".to_owned()
            };
            let all_subs: Vec<(String, u64)> = {
                let mgr = self.subs.lock();
                mgr.subscriptions
                    .iter()
                    .map(|(id, e)| (id.clone(), e.generation))
                    .collect()
            };
            for (id, generation) in all_subs {
                self.fail_subscription(&id, generation, reason.clone());
            }
        }
    }

    /// Permanently tears down one subscription, releases its quota slot, detaches all listeners,
    /// and notifies every live confirmed lease (`failure_signal` + `on_error`) outside locks.
    fn fail_subscription(&self, id: &str, generation: u64, error_msg: String) {
        let (payload, notifications, confirm_tx, unsent_cancel) = {
            let mut mgr = self.subs.lock();
            let matches = mgr
                .subscriptions
                .get(id)
                .is_some_and(|e| e.generation == generation);
            if !matches {
                return;
            }
            let Some(mut entry) = mgr.subscriptions.remove(id) else {
                return;
            };
            self.quota.release_subscription(entry.user.as_deref());
            entry.failure = Some(error_msg.clone());
            let unsent_cancel = if !entry.request.sent.load(Ordering::Acquire) {
                Some(entry.request.cancel.clone())
            } else {
                None
            };

            let mut notifications = Vec::new();
            for (_, lease) in entry.leases.drain() {
                self.events
                    .remove_listener(&lease.event_type, lease.listener_id);
                if lease.confirmed {
                    *lease.failure_reason.lock() = Some(error_msg.clone());
                    notifications.push(LeaseFailureNotification {
                        failure_token: lease.failure_token,
                        failure_reason: lease.failure_reason,
                        on_error: lease.on_error,
                    });
                }
            }
            (entry.payload, notifications, entry.confirm_tx, unsent_cancel)
        };

        if let Some(tok) = unsent_cancel {
            tok.cancel();
        }
        let _ = confirm_tx.send(ConfirmState::Failed(error_msg.clone()));

        if notifications.is_empty() {
            return;
        }
        let err = HyperliquidError::ws_request(error_msg, Some(redact_signature(&payload)));
        for n in notifications {
            let _ = &n.failure_reason;
            n.failure_token.cancel();
            if let Some(cb) = n.on_error {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    cb(&err);
                }));
            }
        }
    }

    /// Retires one lease; if it was the last lease on its subscription, releases quota and
    /// optionally returns `(id, payload)` for sending a wire `unsubscribe` frame.
    fn retire_lease(
        &self,
        id: &str,
        generation: u64,
        lease_id: u64,
        wire_unsubscribe: bool,
    ) -> Option<(String, Value)> {
        let mut unsent_cancel: Option<CancellationToken> = None;
        let mut wire_target: Option<(String, Value)> = None;

        {
            let mut mgr = self.subs.lock();
            let Some(entry) = mgr.subscriptions.get_mut(id) else {
                return None;
            };
            if entry.generation != generation {
                return None;
            }
            let Some(lease) = entry.leases.remove(&lease_id) else {
                return None;
            };
            self.events
                .remove_listener(&lease.event_type, lease.listener_id);

            if !entry.leases.is_empty() {
                return None;
            }

            let Some(removed) = mgr.subscriptions.remove(id) else {
                return None;
            };
            self.quota.release_subscription(removed.user.as_deref());

            if !removed.request.sent.load(Ordering::Acquire) {
                unsent_cancel = Some(removed.request.cancel.clone());
            } else if wire_unsubscribe && self.is_open() {
                wire_target = Some((id.to_owned(), removed.payload));
            }
        }

        if let Some(tok) = unsent_cancel {
            tok.cancel();
        }
        wire_target
    }
}

// =============================================================================
// Background WebSocket connection actor
// =============================================================================

async fn run_connection_actor(
    weak_inner: Weak<TransportInner>,
    mut ctrl_rx: mpsc::UnboundedReceiver<ControlCmd>,
) {
    let mut retry_count: usize = 0;

    'outer: loop {
        let Some(inner) = weak_inner.upgrade() else {
            return;
        };
        if inner.is_terminated() {
            return;
        }

        // 1. Acquire a per-IP connection quota lease (respecting max_connections & 30/min window).
        let lease_cancel = CancellationToken::new();
        let lease_fut = inner.quota.acquire_connection(Some(lease_cancel.clone()));
        tokio::pin!(lease_fut);

        let lease = tokio::select! {
            biased;
            cmd = ctrl_rx.recv() => match cmd {
                Some(ControlCmd::Close(ack)) => {
                    lease_cancel.cancel();
                    inner.on_socket_disconnect(Some((
                        ReconnectingWebSocketErrorCode::TerminatedByUser,
                        "Connection terminated by user".to_owned(),
                    )));
                    let _ = ack.send(());
                    return;
                }
                None => {
                    lease_cancel.cancel();
                    inner.on_socket_disconnect(Some((
                        ReconnectingWebSocketErrorCode::TerminatedByUser,
                        "Connection terminated by user".to_owned(),
                    )));
                    return;
                }
                Some(ControlCmd::Reconnect(ack)) => {
                    lease_cancel.cancel();
                    let _ = ack.send(());
                    continue 'outer;
                }
            },
            res = &mut lease_fut => match res {
                Ok(lease) => lease,
                Err(_) => {
                    // Retry through normal failure policy
                    let (should_stop, delay) = plan_retry(&inner, &mut retry_count, Some(1006));
                    if should_stop {
                        return;
                    }
                    if wait_backoff(&inner, &mut ctrl_rx, delay).await == BackoffOutcome::Stop {
                        return;
                    }
                    continue 'outer;
                }
            }
        };

        // 2. Dial TCP/TLS/WebSocket handshake bounded by `connection_timeout_ms`.
        let dial_timeout = Duration::from_millis(inner.reconnect_opts.connection_timeout_ms);
        let dial_fut = tokio::time::timeout(
            dial_timeout,
            tokio_tungstenite::connect_async(&inner.url),
        );
        tokio::pin!(dial_fut);

        let ws_stream = tokio::select! {
            biased;
            cmd = ctrl_rx.recv() => match cmd {
                Some(ControlCmd::Close(ack)) => {
                    drop(lease);
                    inner.on_socket_disconnect(Some((
                        ReconnectingWebSocketErrorCode::TerminatedByUser,
                        "Connection terminated by user".to_owned(),
                    )));
                    let _ = ack.send(());
                    return;
                }
                None => {
                    drop(lease);
                    return;
                }
                Some(ControlCmd::Reconnect(ack)) => {
                    drop(lease);
                    let _ = ack.send(());
                    continue 'outer;
                }
            },
            dial_res = &mut dial_fut => match dial_res {
                Ok(Ok((stream, _resp))) => stream,
                Ok(Err(_)) | Err(_) => {
                    drop(lease);
                    inner.on_socket_disconnect(None);
                    let (should_stop, delay) = plan_retry(&inner, &mut retry_count, Some(1006));
                    if should_stop {
                        return;
                    }
                    if wait_backoff(&inner, &mut ctrl_rx, delay).await == BackoffOutcome::Stop {
                        return;
                    }
                    continue 'outer;
                }
            }
        };

        // 3. Connected! Wire bounded outbound channel, flush offline queue, resubscribe, start keep-alive.
        let (mut ws_sink, mut ws_source) = ws_stream.split();
        let (send_tx, mut send_rx) = mpsc::channel::<String>(MAX_OUTBOUND_QUEUE);

        if !inner.on_socket_open(send_tx) {
            let _ = tokio::time::timeout(
                Duration::from_millis(250),
                ws_sink.send(Message::Close(Some(CloseFrame {
                    code: CloseCode::Normal,
                    reason: "".into(),
                }))),
            )
            .await;
            drop(lease);
            return;
        }

        const MAX_TIMER_MS: u64 = 365 * 24 * 60 * 60 * 1_000;
        let ping_interval_dur =
            Duration::from_millis(inner.keep_alive_opts.interval_ms.clamp(1, MAX_TIMER_MS));
        let pong_timeout_dur =
            Duration::from_millis(inner.keep_alive_opts.timeout_ms.clamp(1, MAX_TIMER_MS));
        let ping_start = tokio::time::Instant::now()
            .checked_add(ping_interval_dur)
            .unwrap_or_else(tokio::time::Instant::now);
        let mut ping_interval = tokio::time::interval_at(ping_start, ping_interval_dur);
        ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let mut pong_deadline: Option<(tokio::time::Instant, u64)> = None;
        let stable_dur =
            Duration::from_millis(inner.reconnect_opts.stable_timeout_ms.min(MAX_TIMER_MS));
        let stable_deadline = tokio::time::Instant::now()
            .checked_add(stable_dur)
            .unwrap_or_else(tokio::time::Instant::now);
        let mut stable_reset_done = false;

        enum LoopExit {
            Closed(Option<u16>),
            VoluntaryReconnect(Option<oneshot::Sender<()>>),
            Close(Option<oneshot::Sender<()>>),
        }

        // Drop strong reference while idle in the active loop? Keep `inner` held while socket is open,
        // and exit cleanly when `ctrl_rx` closes (all transport handles dropped).
        let exit = loop {
            tokio::select! {
                biased;

                cmd = ctrl_rx.recv() => match cmd {
                    Some(ControlCmd::Close(ack)) => break LoopExit::Close(Some(ack)),
                    None => break LoopExit::Close(None),
                    Some(ControlCmd::Reconnect(ack)) => break LoopExit::VoluntaryReconnect(Some(ack)),
                },

                outbound = send_rx.recv() => {
                    let Some(first_frame) = outbound else {
                        break LoopExit::Closed(Some(1006));
                    };
                    match tokio::time::timeout(
                        pong_timeout_dur,
                        ws_sink.feed(Message::Text(first_frame.into())),
                    )
                    .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => break LoopExit::Closed(Some(1006)),
                        Err(_) => break LoopExit::VoluntaryReconnect(None),
                    }
                    // Batch-drain up to 64 already-queued frames before flushing TCP buffer.
                    let mut batched = 0usize;
                    let mut batch_exit: Option<LoopExit> = None;
                    while batched < 64 {
                        match send_rx.try_recv() {
                            Ok(next_frame) => {
                                match tokio::time::timeout(
                                    pong_timeout_dur,
                                    ws_sink.feed(Message::Text(next_frame.into())),
                                )
                                .await
                                {
                                    Ok(Ok(())) => {
                                        batched += 1;
                                    }
                                    Ok(Err(_)) => {
                                        batch_exit = Some(LoopExit::Closed(Some(1006)));
                                        break;
                                    }
                                    Err(_) => {
                                        batch_exit = Some(LoopExit::VoluntaryReconnect(None));
                                        break;
                                    }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    if let Some(early_exit) = batch_exit {
                        break early_exit;
                    }
                    match tokio::time::timeout(pong_timeout_dur, ws_sink.flush()).await {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => break LoopExit::Closed(Some(1006)),
                        Err(_) => break LoopExit::VoluntaryReconnect(None),
                    }
                }

                inbound = ws_source.next() => match inbound {
                    Some(Ok(Message::Text(text))) => {
                        inner.events.dispatch_raw_text(text.as_str());
                        if let Some((_, armed_seq)) = pong_deadline {
                            if inner.pong_count.load(Ordering::Acquire) != armed_seq {
                                pong_deadline = None;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        match tokio::time::timeout(
                            pong_timeout_dur,
                            ws_sink.send(Message::Pong(payload)),
                        )
                        .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) => break LoopExit::Closed(Some(1006)),
                            Err(_) => break LoopExit::VoluntaryReconnect(None),
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Binary(bytes))) => {
                        if let Ok(s) = std::str::from_utf8(&bytes) {
                            inner.events.dispatch_raw_text(s);
                            if let Some((_, armed_seq)) = pong_deadline {
                                if inner.pong_count.load(Ordering::Acquire) != armed_seq {
                                    pong_deadline = None;
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let code = frame.map(|f| u16::from(f.code));
                        break LoopExit::Closed(code);
                    }
                    Some(Ok(Message::Frame(_))) => {}
                    Some(Err(_)) | None => {
                        break LoopExit::Closed(Some(1006));
                    }
                },

                _ = inner.pong_notify.notified() => {
                    if let Some((_, armed_seq)) = pong_deadline {
                        if inner.pong_count.load(Ordering::Acquire) != armed_seq {
                            pong_deadline = None;
                        }
                    }
                }

                _ = ping_interval.tick() => {
                    let seq_before = inner.pong_count.load(Ordering::Acquire);
                    match tokio::time::timeout(
                        pong_timeout_dur,
                        ws_sink.send(Message::Text(r#"{"method":"ping"}"#.into())),
                    )
                    .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => break LoopExit::Closed(Some(1006)),
                        Err(_) => break LoopExit::VoluntaryReconnect(None),
                    }
                    inner.quota.charge_send();
                    if pong_deadline.is_none() {
                        if let Some(deadline) = tokio::time::Instant::now().checked_add(pong_timeout_dur) {
                            pong_deadline = Some((deadline, seq_before));
                        }
                    }
                }

                _ = async {
                    match pong_deadline {
                        Some((deadline, _)) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    // Half-open TCP blackhole detected: force voluntary reconnect.
                    break LoopExit::VoluntaryReconnect(None);
                }

                _ = async {
                    if !stable_reset_done {
                        tokio::time::sleep_until(stable_deadline).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    stable_reset_done = true;
                    retry_count = 0;
                }
            }
        };

        // Best-effort bounded close frame so half-open sockets never block teardown.
        let _ = tokio::time::timeout(
            Duration::from_millis(250),
            ws_sink.send(Message::Close(Some(CloseFrame {
                code: CloseCode::Normal,
                reason: "".into(),
            }))),
        )
        .await;
        drop(ws_sink);
        drop(ws_source);
        drop(lease);

        match exit {
            LoopExit::Close(ack) => {
                inner.on_socket_disconnect(Some((
                    ReconnectingWebSocketErrorCode::TerminatedByUser,
                    "Connection terminated by user".to_owned(),
                )));
                if let Some(tx) = ack {
                    let _ = tx.send(());
                }
                return;
            }
            LoopExit::VoluntaryReconnect(ack) => {
                // Voluntary reconnect does NOT count towards `max_retries` and skips backoff.
                inner.on_socket_disconnect(None);
                if let Some(tx) = ack {
                    let _ = tx.send(());
                }
                continue 'outer;
            }
            LoopExit::Closed(code) => {
                let (should_stop, delay) = plan_retry(&inner, &mut retry_count, code);
                if should_stop {
                    return;
                }
                inner.on_socket_disconnect(None);
                if wait_backoff(&inner, &mut ctrl_rx, delay).await == BackoffOutcome::Stop {
                    return;
                }
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum BackoffOutcome {
    Proceed,
    Stop,
}

/// Evaluates retry policy: terminates if `retry_count >= max_retries`, otherwise returns
/// `(false, delay_ms)` and increments `retry_count`.
///
/// Clean close (`code == Some(1000)`) with `retry_count == 0` reconnects immediately (0 ms delay).
fn plan_retry(
    inner: &TransportInner,
    retry_count: &mut usize,
    close_code: Option<u16>,
) -> (bool, u64) {
    if inner
        .reconnect_opts
        .max_retries
        .is_some_and(|max| *retry_count >= max)
    {
        inner.on_socket_disconnect(Some((
            ReconnectingWebSocketErrorCode::ReconnectionLimit,
            "Maximum reconnection attempts reached".to_owned(),
        )));
        return (true, 0);
    }

    let delay = if close_code == Some(1000) && *retry_count == 0 {
        0
    } else {
        compute_backoff_ms(
            *retry_count,
            inner.reconnect_opts.base_delay_ms,
            inner.reconnect_opts.max_delay_ms,
            inner.runtime.random(),
        )
    };
    *retry_count += 1;
    (false, delay)
}

async fn wait_backoff(
    inner: &TransportInner,
    ctrl_rx: &mut mpsc::UnboundedReceiver<ControlCmd>,
    delay_ms: u64,
) -> BackoffOutcome {
    if delay_ms == 0 {
        return BackoffOutcome::Proceed;
    }
    tokio::select! {
        biased;
        cmd = ctrl_rx.recv() => match cmd {
            Some(ControlCmd::Close(ack)) => {
                inner.on_socket_disconnect(Some((
                    ReconnectingWebSocketErrorCode::TerminatedByUser,
                    "Connection terminated by user".to_owned(),
                )));
                let _ = ack.send(());
                BackoffOutcome::Stop
            }
            None => BackoffOutcome::Stop,
            Some(ControlCmd::Reconnect(ack)) => {
                let _ = ack.send(());
                BackoffOutcome::Proceed
            }
        },
        _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => BackoffOutcome::Proceed,
    }
}

/// Equal-jitter exponential backoff matching `defaultReconnectionDelay` in `_reconnectingSocket.ts`:
/// `capped = min(2^attempt * base_delay_ms, max_delay_ms)`, delay in `[capped/2, capped]`.
#[inline]
pub fn compute_backoff_ms(
    attempt: usize,
    base_delay_ms: u64,
    max_delay_ms: u64,
    random: f64,
) -> u64 {
    let shift = attempt.min(30) as u32;
    let exp = (base_delay_ms as f64) * ((1u64 << shift) as f64);
    let capped = exp.min(max_delay_ms as f64);
    let half = capped * 0.5;
    let r = random.clamp(0.0, 1.0);
    (half + r * half).round() as u64
}

#[inline]
fn parse_trailing_post_id(detail: &str) -> Option<u64> {
    let bytes = detail.as_bytes();
    let mut idx = bytes.len();
    while idx > 0 && bytes[idx - 1].is_ascii_digit() {
        idx -= 1;
    }
    if idx == bytes.len() || idx < 3 || &bytes[idx - 3..idx] != b"id=" {
        return None;
    }
    detail[idx..].parse::<u64>().ok()
}

/// Extracts and redacts the request payload from a serialized wire frame for error reporting.
fn redact_frame_request(frame: &str, is_post: bool) -> Option<Value> {
    let mut parsed = serde_json::from_str::<Value>(frame).ok()?;
    let key = if is_post { "request" } else { "subscription" };
    let mut payload = parsed.as_object_mut()?.remove(key)?;
    // Skip iterative walk when the wire frame provably contains no `"signature` key.
    if frame.contains("\"signature") {
        redact_signature_in_place(&mut payload);
    }
    Some(payload)
}

#[inline]
fn user_of(payload: &Value) -> Option<String> {
    payload
        .as_object()?
        .get("user")?
        .as_str()
        .map(|s| s.to_ascii_lowercase())
}

// =============================================================================
// Public WebSocketTransport
// =============================================================================

/// Hyperliquid WebSocket transport supporting both `post` API requests (`Endpoint::Info`,
/// `Endpoint::Exchange`) and deduplicated real-time subscriptions.
pub struct WebSocketTransport {
    inner: Arc<TransportInner>,
}

impl WebSocketTransport {
    /// Creates a new `WebSocketTransport` and immediately starts connecting in a background task.
    ///
    /// Returns a validation error if `is_testnet` disagrees with a known Hyperliquid `url` or if
    /// keep-alive intervals are zero.
    pub fn new(options: WebSocketTransportOptions) -> Result<Self> {
        // Validate network before claiming any quota slot or opening any socket.
        let is_testnet = resolve_transport_is_testnet(
            "WebSocketTransport",
            options.is_testnet,
            &[options.url.as_deref()],
        )?;

        if options.keep_alive.interval_ms == 0 || options.keep_alive.timeout_ms == 0 {
            return Err(HyperliquidError::validation(
                "WebSocketKeepAlive: interval_ms and timeout_ms must be positive",
            ));
        }

        let url = options.url.unwrap_or_else(|| {
            if is_testnet {
                TESTNET_API_WS_URL.to_owned()
            } else {
                MAINNET_API_WS_URL.to_owned()
            }
        });

        let quota = options
            .quota
            .unwrap_or_else(|| WebSocketQuota::shared(is_testnet));
        let runtime = options.runtime.unwrap_or_else(SystemRuntime::shared);
        let events = Arc::new(EventDispatcher::new());
        let (state_tx, _) = broadcast::channel(32);
        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel();

        let inner = Arc::new(TransportInner {
            is_testnet,
            url,
            reconnect_opts: options.reconnect,
            keep_alive_opts: options.keep_alive,
            resubscribe: AtomicBool::new(options.resubscribe),
            timeout_ms: Mutex::new(options.timeout_ms),
            quota,
            runtime,
            events: Arc::clone(&events),
            conn: Mutex::new(ConnLifecycle {
                state: WebSocketConnectionState::Connecting,
                ever_opened: false,
                is_open: false,
                active_tx: None,
                terminated: false,
                termination_code: None,
                termination_message: None,
            }),
            state_tx,
            ready_notify: Notify::new(),
            pong_notify: Notify::new(),
            pong_count: AtomicU64::new(0),
            termination_token: CancellationToken::new(),
            next_post_id: AtomicU64::new(0),
            req_queue: Mutex::new(RequestQueueState::new()),
            subs: Mutex::new(SubscriptionManagerState::new()),
            ctrl_tx,
        });

        // Wire internal system listeners (`subscriptionResponse`, `post`, `error`, `pong`).
        {
            let weak = Arc::downgrade(&inner);
            events.add_listener(
                "subscriptionResponse",
                Arc::new(move |val| {
                    if let Some(i) = weak.upgrade() {
                        i.handle_subscription_response(val);
                    }
                }),
            );
        }
        {
            let weak = Arc::downgrade(&inner);
            events.add_listener(
                "post",
                Arc::new(move |val| {
                    if let Some(i) = weak.upgrade() {
                        i.handle_post_response(val);
                    }
                }),
            );
        }
        {
            let weak = Arc::downgrade(&inner);
            events.add_listener(
                "error",
                Arc::new(move |val| {
                    if let Some(i) = weak.upgrade() {
                        i.handle_error_event(val);
                    }
                }),
            );
        }
        {
            let weak = Arc::downgrade(&inner);
            events.add_listener(
                "pong",
                Arc::new(move |_| {
                    if let Some(i) = weak.upgrade() {
                        i.pong_count.fetch_add(1, Ordering::Release);
                        i.pong_notify.notify_one();
                    }
                }),
            );
        }

        let weak_actor = Arc::downgrade(&inner);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(run_connection_actor(weak_actor, ctrl_rx));
        }

        Ok(Self { inner })
    }

    /// Current connection lifecycle state.
    #[inline]
    pub fn connection_state(&self) -> WebSocketConnectionState {
        self.inner.conn.lock().state
    }

    /// Subscribes to [`WebSocketConnectionState`] transitions.
    pub fn subscribe_connection_state(&self) -> broadcast::Receiver<WebSocketConnectionState> {
        self.inner.state_tx.subscribe()
    }

    /// The per-IP [`WebSocketQuota`] backing this transport.
    #[inline]
    pub fn quota(&self) -> &Arc<WebSocketQuota> {
        &self.inner.quota
    }

    /// The resolved WebSocket endpoint URL.
    #[inline]
    pub fn url(&self) -> &str {
        &self.inner.url
    }

    /// Direct reference to the underlying [`EventDispatcher`] (useful for inspection & benchmarks).
    #[inline]
    pub fn dispatcher(&self) -> &Arc<EventDispatcher> {
        &self.inner.events
    }

    /// Whether automatic re-subscription on reconnect is enabled.
    #[inline]
    pub fn resubscribe(&self) -> bool {
        self.inner.resubscribe.load(Ordering::Acquire)
    }

    /// Updates automatic re-subscription on reconnect.
    #[inline]
    pub fn set_resubscribe(&self, value: bool) {
        self.inner.resubscribe.store(value, Ordering::Release);
    }

    /// Current per-request timeout in ms (`None` = disabled).
    #[inline]
    pub fn timeout_ms(&self) -> Option<u64> {
        *self.inner.timeout_ms.lock()
    }

    /// Updates per-request timeout in ms (`None` = disabled).
    #[inline]
    pub fn set_timeout_ms(&self, value: Option<u64>) {
        *self.inner.timeout_ms.lock() = value;
    }

    /// Waits until the WebSocket connection is open, or fails if permanently terminated or cancelled.
    pub async fn ready(&self, cancel: Option<CancellationToken>) -> Result<()> {
        loop {
            if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
                return Err(HyperliquidError::ws_request(
                    "Waiting for the connection was aborted",
                    None,
                ));
            }
            let notified = self.inner.ready_notify.notified();
            {
                let conn = self.inner.conn.lock();
                if conn.terminated {
                    let msg = conn
                        .termination_message
                        .as_deref()
                        .unwrap_or("Failed to establish WebSocket connection");
                    return Err(HyperliquidError::ws_request(
                        format!("Failed to establish WebSocket connection: {msg}"),
                        None,
                    ));
                }
                if conn.is_open {
                    return Ok(());
                }
            }
            if let Some(ref tok) = cancel {
                tokio::select! {
                    biased;
                    _ = tok.cancelled() => {
                        return Err(HyperliquidError::ws_request(
                            "Waiting for the connection was aborted",
                            None,
                        ));
                    }
                    _ = notified => {}
                }
            } else {
                notified.await;
            }
        }
    }

    /// Drops the current socket and reconnects immediately without incrementing `retry_count`.
    /// No-op once permanently closed.
    pub async fn reconnect(&self) {
        if self.inner.is_terminated() {
            return;
        }
        let (tx, rx) = oneshot::channel();
        if self.inner.ctrl_tx.send(ControlCmd::Reconnect(tx)).is_ok() {
            let _ = rx.await;
        }
    }

    /// Permanently terminates the transport, failing all in-flight posts and active subscriptions.
    pub async fn close(&self) {
        let (tx, rx) = oneshot::channel();
        if self.inner.ctrl_tx.send(ControlCmd::Close(tx)).is_ok() {
            let _ = rx.await;
        }
        // Guarantee termination state even if actor was already gone (e.g. non-Tokio test).
        self.inner.on_socket_disconnect(Some((
            ReconnectingWebSocketErrorCode::TerminatedByUser,
            "Connection terminated by user".to_owned(),
        )));
    }

    /// Test/benchmark hook: injects a raw inbound WebSocket text frame directly into the
    /// transport's [`EventDispatcher`]. Returns the number of listener deliveries.
    pub fn inject_raw_frame_for_test(&self, raw: &str) -> usize {
        self.inner.events.dispatch_raw_text(raw)
    }
}

#[async_trait]
impl RequestTransport for WebSocketTransport {
    fn is_testnet(&self) -> bool {
        self.inner.is_testnet
    }

    async fn request(
        &self,
        endpoint: Endpoint,
        payload: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        let req_type = match endpoint {
            Endpoint::Info => "info",
            Endpoint::Exchange => "action",
            Endpoint::Explorer => {
                return Err(HyperliquidError::ws_request(
                    "Explorer endpoint is HTTP-only and not supported by WebSocketTransport",
                    Some(redact_signature(payload)),
                ));
            }
        };
        let wrapped = json!({
            "type": req_type,
            "payload": payload,
        });
        self.inner
            .execute_request(RequestMethod::Post, wrapped, None, None, cancel, None)
            .await
    }

    async fn request_raw_json(
        &self,
        endpoint: Endpoint,
        raw_json: String,
        payload_for_billing: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        if endpoint == Endpoint::Explorer {
            return Err(HyperliquidError::ws_request(
                "Explorer endpoint is HTTP-only and not supported by WebSocketTransport",
                Some(redact_signature(payload_for_billing)),
            ));
        }
        self.inner
            .execute_request(
                RequestMethod::Post,
                payload_for_billing.clone(),
                Some((endpoint, raw_json)),
                None,
                cancel,
                None,
            )
            .await
    }
}

impl WebSocketTransport {
    async fn subscribe_callback(
        &self,
        channel: &str,
        payload: Value,
        callback: ListenerCallback,
        options: SubscribeOptions,
    ) -> Result<Subscription> {
        if options
            .cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(HyperliquidError::ws_request(
                "Subscription was aborted",
                Some(redact_signature(&payload)),
            ));
        }
        if self.inner.is_terminated() {
            return Err(HyperliquidError::ws_request(
                "WebSocket connection permanently terminated",
                Some(redact_signature(&payload)),
            ));
        }

        let snapshot = normalize_value(&payload);
        let id = serde_json::to_string(&snapshot)?;
        let event_type = payload_event_type(channel, &payload);

        let failure_token = CancellationToken::new();
        let failure_reason = Arc::new(Mutex::new(None));

        // 1. Register or join deduplicated subscription entry under `subs` lock.
        let (generation, lease_id, mut confirm_rx, spawn_initial) = {
            let mut mgr = self.inner.subs.lock();

            let mut spawn_initial = None;
            if !mgr.subscriptions.contains_key(&id) {
                let user = user_of(&snapshot);
                match self.inner.quota.reserve_subscription(user.as_deref()) {
                    Ok(()) => {}
                    Err(QuotaRefusal::Subscriptions) => {
                        return Err(HyperliquidError::ws_request(
                            format!(
                                "Cannot subscribe to more than {} channels.",
                                self.inner.quota.max_subscriptions().unwrap_or(0)
                            ),
                            Some(redact_signature(&payload)),
                        ));
                    }
                    Err(QuotaRefusal::Users) => {
                        return Err(HyperliquidError::ws_request(
                            format!(
                                "Cannot track more than {} total users.",
                                self.inner.quota.max_unique_users().unwrap_or(0)
                            ),
                            Some(redact_signature(&payload)),
                        ));
                    }
                }

                let generation = mgr.next_generation;
                mgr.next_generation = mgr.next_generation.wrapping_add(1).max(1);
                let (confirm_tx, _rx) = watch::channel(ConfirmState::Pending);
                let lifecycle = Arc::new(RequestLifecycle::new());

                spawn_initial = Some((
                    id.clone(),
                    generation,
                    snapshot.clone(),
                    Arc::clone(&lifecycle),
                    confirm_tx.clone(),
                ));

                mgr.subscriptions.insert(
                    id.clone(),
                    SubscriptionEntry {
                        generation,
                        payload: snapshot,
                        user,
                        leases: FxHashMap::default(),
                        confirm_tx,
                        promise_finished: false,
                        request: lifecycle,
                        failure: None,
                    },
                );
            }

            let lease_id = mgr.next_lease_id;
            mgr.next_lease_id = mgr.next_lease_id.wrapping_add(1).max(1);
            let entry = mgr
                .subscriptions
                .get_mut(&id)
                .expect("subscription entry was just inserted or existed");
            let generation = entry.generation;
            let listener_id = self.inner.events.add_callback(&event_type, callback);
            entry.leases.insert(
                lease_id,
                LeaseEntry {
                    event_type: event_type.clone(),
                    listener_id,
                    confirmed: false,
                    on_error: options.on_error.clone(),
                    failure_token: failure_token.clone(),
                    failure_reason: Arc::clone(&failure_reason),
                },
            );
            let rx = entry.confirm_tx.subscribe();
            (generation, lease_id, rx, spawn_initial)
        };

        // 2. If this call created the entry, drive the initial wire `subscribe` request.
        if let Some((sub_id, sub_gen, sub_payload, lc, confirm_tx)) = spawn_initial {
            let inner = Arc::clone(&self.inner);
            tokio::spawn(async move {
                let res = inner
                    .execute_request(
                        RequestMethod::Subscribe,
                        sub_payload,
                        None,
                        Some(sub_id.clone()),
                        None,
                        Some(lc),
                    )
                    .await;
                match res {
                    Ok(_) => {
                        {
                            let mut mgr = inner.subs.lock();
                            if let Some(entry) = mgr.subscriptions.get_mut(&sub_id) {
                                if entry.generation == sub_gen {
                                    entry.promise_finished = true;
                                }
                            }
                        }
                        let _ = confirm_tx.send(ConfirmState::Confirmed);
                    }
                    Err(err) => {
                        {
                            let mut mgr = inner.subs.lock();
                            if let Some(entry) = mgr.subscriptions.get_mut(&sub_id) {
                                if entry.generation == sub_gen {
                                    entry.promise_finished = true;
                                    entry.failure = Some(err.to_string());
                                }
                            }
                        }
                        let _ = confirm_tx.send(ConfirmState::Failed(err.to_string()));
                    }
                }
            });
        }

        // 3. Await server confirmation (racing against caller cancellation).
        let wait_result: Result<()> = loop {
            let current = confirm_rx.borrow_and_update().clone();
            match current {
                ConfirmState::Confirmed => break Ok(()),
                ConfirmState::Failed(msg) => {
                    break Err(HyperliquidError::ws_request(
                        msg,
                        Some(redact_signature(&payload)),
                    ));
                }
                ConfirmState::Pending => {}
            }

            if let Some(ref cancel) = options.cancel {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        break Err(HyperliquidError::ws_request(
                            "Subscription was aborted",
                            Some(redact_signature(&payload)),
                        ));
                    }
                    changed = confirm_rx.changed() => {
                        if changed.is_err() {
                            break Err(HyperliquidError::ws_request(
                                "Subscription was lost before the confirmation completed",
                                Some(redact_signature(&payload)),
                            ));
                        }
                    }
                }
            } else if confirm_rx.changed().await.is_err() {
                break Err(HyperliquidError::ws_request(
                    "Subscription was lost before the confirmation completed",
                    Some(redact_signature(&payload)),
                ));
            }
        };

        // 4. Verify lease liveness & mark confirmed, or roll back only what this call owns.
        match wait_result {
            Ok(()) => {
                let live_ok = {
                    let mut mgr = self.inner.subs.lock();
                    if let Some(entry) = mgr.subscriptions.get_mut(&id) {
                        if entry.generation == generation && entry.failure.is_none() {
                            if let Some(lease) = entry.leases.get_mut(&lease_id) {
                                lease.confirmed = true;
                                Ok(())
                            } else {
                                Err("Subscription was lost before the confirmation completed"
                                    .to_owned())
                            }
                        } else {
                            Err(entry.failure.clone().unwrap_or_else(|| {
                                "Subscription was lost before the confirmation completed".to_owned()
                            }))
                        }
                    } else {
                        Err("Subscription was lost before the confirmation completed".to_owned())
                    }
                };
                if let Err(msg) = live_ok {
                    return Err(HyperliquidError::ws_request(
                        msg,
                        Some(redact_signature(&payload)),
                    ));
                }
            }
            Err(err) => {
                let aborted = options
                    .cancel
                    .as_ref()
                    .is_some_and(CancellationToken::is_cancelled);
                if let Some((unsub_id, unsub_payload)) =
                    self.inner.retire_lease(&id, generation, lease_id, aborted)
                {
                    let inner = Arc::clone(&self.inner);
                    tokio::spawn(async move {
                        let _ = inner
                            .execute_request(
                                RequestMethod::Unsubscribe,
                                unsub_payload,
                                None,
                                Some(unsub_id),
                                None,
                                None,
                            )
                            .await;
                    });
                }
                return Err(err);
            }
        }

        // 5. Return refcounted Subscription handle (voluntary unsubscribe never fires failure_signal).
        let inner_unsub = Arc::clone(&self.inner);
        let id_unsub = id;
        Ok(Subscription::new(
            Box::new(move || {
                Box::pin(async move {
                    if let Some((unsub_id, unsub_payload)) =
                        inner_unsub.retire_lease(&id_unsub, generation, lease_id, true)
                    {
                        let _ = inner_unsub
                            .execute_request(
                                RequestMethod::Unsubscribe,
                                unsub_payload,
                                None,
                                Some(unsub_id),
                                None,
                                None,
                            )
                            .await?;
                    }
                    Ok(())
                })
            }),
            failure_token,
            failure_reason,
        ))
    }
}

#[async_trait]
impl SubscriptionTransport for WebSocketTransport {
    fn is_testnet(&self) -> bool {
        self.inner.is_testnet
    }

    async fn subscribe(
        &self,
        channel: &str,
        payload: Value,
        listener: SubscriptionListener,
        options: SubscribeOptions,
    ) -> Result<Subscription> {
        self.subscribe_callback(channel, payload, ListenerCallback::Value(listener), options)
            .await
    }

    async fn subscribe_raw(
        &self,
        channel: &str,
        payload: Value,
        listener: RawSubscriptionListener,
        options: SubscribeOptions,
    ) -> Result<Subscription> {
        self.subscribe_callback(channel, payload, ListenerCallback::Raw(listener), options)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// Spawns a local loopback WebSocket echo server implementing Hyperliquid's wire protocol:
    /// - `ping` -> `pong`
    /// - `subscribe` / `unsubscribe` -> `subscriptionResponse`
    /// - `post` (info/action) -> `post` response
    async fn spawn_mock_hl_server() -> (String, tokio::sync::broadcast::Sender<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (push_tx, _) = tokio::sync::broadcast::channel::<String>(64);
        let push_tx_srv = push_tx.clone();

        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let mut push_rx = push_tx_srv.subscribe();
                tokio::spawn(async move {
                    let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    let (mut sink, mut source) = ws.split();
                    loop {
                        tokio::select! {
                            msg = source.next() => {
                                let Some(Ok(Message::Text(text))) = msg else { break };
                                let Ok(val) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                                match val.get("method").and_then(Value::as_str) {
                                    Some("ping") => {
                                        let _ = sink.send(Message::Text(r#"{"channel":"pong"}"#.into())).await;
                                    }
                                    Some("subscribe") => {
                                        let resp = json!({
                                            "channel": "subscriptionResponse",
                                            "data": {
                                                "method": "subscribe",
                                                "subscription": val["subscription"],
                                            }
                                        });
                                        let _ = sink.send(Message::Text(resp.to_string().into())).await;
                                    }
                                    Some("unsubscribe") => {
                                        let resp = json!({
                                            "channel": "subscriptionResponse",
                                            "data": {
                                                "method": "unsubscribe",
                                                "subscription": val["subscription"],
                                            }
                                        });
                                        let _ = sink.send(Message::Text(resp.to_string().into())).await;
                                    }
                                    Some("post") => {
                                        let id = val["id"].as_u64().unwrap_or(0);
                                        let req_type = val["request"]["type"].as_str().unwrap_or("info");
                                        let resp = if req_type == "action" {
                                            json!({
                                                "channel": "post",
                                                "data": {
                                                    "id": id,
                                                    "response": {
                                                        "type": "action",
                                                        "payload": {
                                                            "status": "ok",
                                                            "response": { "type": "order", "data": { "statuses": ["resting"] } }
                                                        }
                                                    }
                                                }
                                            })
                                        } else {
                                            json!({
                                                "channel": "post",
                                                "data": {
                                                    "id": id,
                                                    "response": {
                                                        "type": "info",
                                                        "payload": {
                                                            "type": "allMids",
                                                            "data": { "BTC": "100000.0" }
                                                        }
                                                    }
                                                }
                                            })
                                        };
                                        let _ = sink.send(Message::Text(resp.to_string().into())).await;
                                    }
                                    _ => {}
                                }
                            }
                            pushed = push_rx.recv() => {
                                if let Ok(frame) = pushed {
                                    if sink.send(Message::Text(frame.into())).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                });
            }
        });

        (format!("ws://{addr}/ws"), push_tx)
    }

    #[tokio::test]
    async fn end_to_end_post_subscribe_dedup_and_close() {
        let (url, push_tx) = spawn_mock_hl_server().await;
        let quota = Arc::new(WebSocketQuota::default());
        let transport = WebSocketTransport::new(WebSocketTransportOptions {
            url: Some(url),
            quota: Some(quota.clone()),
            ..Default::default()
        })
        .unwrap();

        transport.ready(None).await.unwrap();
        assert_eq!(transport.connection_state(), WebSocketConnectionState::Connected);

        // Info POST
        let mids = transport
            .request(Endpoint::Info, &json!({"type": "allMids"}), None)
            .await
            .unwrap();
        assert_eq!(mids["BTC"], json!("100000.0"));

        // Exchange POST via raw JSON fast path
        let exch = transport
            .request_raw_json(
                Endpoint::Exchange,
                r#"{"action":{"type":"noop"},"nonce":1,"signature":{"r":"0x1","s":"0x2","v":27}}"#.into(),
                &json!({}),
                None,
            )
            .await
            .unwrap();
        assert_eq!(exch["status"], json!("ok"));

        // Explorer rejected
        assert!(transport.request(Endpoint::Explorer, &json!({}), None).await.is_err());

        // Deduplicated subscriptions share 1 quota slot!
        let c1 = Arc::new(AtomicU64::new(0));
        let c2 = Arc::new(AtomicU64::new(0));
        let c1_clone = c1.clone();
        let c2_clone = c2.clone();

        let sub1 = transport
            .subscribe(
                "l2Book",
                json!({"type": "l2Book", "coin": "BTC"}),
                Arc::new(move |_| { c1_clone.fetch_add(1, Ordering::Relaxed); }),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        let sub2 = transport
            .subscribe(
                "l2Book",
                json!({"coin": "BTC", "type": "l2Book"}), // different key order, same normalized ID!
                Arc::new(move |_| { c2_clone.fetch_add(1, Ordering::Relaxed); }),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();

        assert_eq!(quota.subscriptions(), 1);

        // Push a BTC book frame -> both listeners receive it
        let _ = push_tx.send(r#"{"channel":"l2Book","data":{"coin":"BTC","time":1}}"#.to_owned());
        for _ in 0..200 {
            if c1.load(Ordering::Relaxed) >= 1 && c2.load(Ordering::Relaxed) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(c1.load(Ordering::Relaxed), 1);
        assert_eq!(c2.load(Ordering::Relaxed), 1);

        // Deduplicated raw listener shares the same quota slot and receives raw JSON directly!
        let raw_hits = Arc::new(AtomicU64::new(0));
        let rh = raw_hits.clone();
        let sub_raw = transport
            .subscribe_raw(
                "l2Book",
                json!({"type": "l2Book", "coin": "BTC"}),
                Arc::new(move |raw| {
                    assert!(raw.contains(r#""coin":"BTC""#));
                    rh.fetch_add(1, Ordering::Relaxed);
                }),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(quota.subscriptions(), 1);

        // Unsubscribing sub1 leaves quota at 1 and sub2 + sub_raw still receiving
        sub1.unsubscribe().await.unwrap();
        assert_eq!(quota.subscriptions(), 1);
        let _ = push_tx.send(r#"{"channel":"l2Book","data":{"coin":"BTC","time":2}}"#.to_owned());
        for _ in 0..200 {
            if c2.load(Ordering::Relaxed) >= 2 && raw_hits.load(Ordering::Relaxed) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(c1.load(Ordering::Relaxed), 1);
        assert_eq!(c2.load(Ordering::Relaxed), 2);
        assert_eq!(raw_hits.load(Ordering::Relaxed), 1);

        // Unsubscribing sub2 leaves quota at 1 (sub_raw still active)
        sub2.unsubscribe().await.unwrap();
        assert_eq!(quota.subscriptions(), 1);

        // Unsubscribing last lease releases quota slot
        sub_raw.unsubscribe().await.unwrap();
        assert_eq!(quota.subscriptions(), 0);

        transport.close().await;
        assert_eq!(transport.connection_state(), WebSocketConnectionState::Disconnected);
        assert_eq!(quota.connections(), 0);
    }

    #[test]
    fn backoff_and_trailing_id_parsing() {
        assert_eq!(compute_backoff_ms(0, 150, 10_000, 0.0), 75);
        assert_eq!(compute_backoff_ms(0, 150, 10_000, 1.0), 150);
        assert_eq!(compute_backoff_ms(10, 150, 10_000, 0.5), 7_500);
        assert_eq!(parse_trailing_post_id("too many pending post requests id=42"), Some(42));
        assert_eq!(parse_trailing_post_id("no id here"), None);
    }

    #[test]
    fn four_tier_echo_matching_and_specificity_tie_breaking() {
        let mut q = RequestQueueState::new();
        let make_pending = |payload: Value| {
            let norm_env = normalize_value(&json!({"method": "subscribe", "subscription": payload}));
            let id = serde_json::to_string(&norm_env).unwrap();
            let (tx, _rx) = oneshot::channel();
            PendingRequest {
                seq: 0,
                method: RequestMethod::Subscribe,
                post_id: None,
                echo: Some(EchoMeta::new(id.clone(), norm_env)),
                frame: id,
                sent: true,
                lifecycle: None,
                tx,
            }
        };

        // Enqueue loose book sub first, then stricter book sub with nSigFigs: 5
        let seq_loose = q.enqueue(make_pending(json!({"type": "l2Book", "coin": "BTC"})));
        let seq_strict = q.enqueue(make_pending(
            json!({"type": "l2Book", "coin": "BTC", "nSigFigs": 5}),
        ));

        // Tier 4 rewritten echo carrying nSigFigs: 5 + extra mantissa: null MUST pick stricter sub!
        let rewritten_strict = json!({
            "method": "subscribe",
            "subscription": {"type": "l2Book", "coin": "BTC", "nSigFigs": 5, "mantissa": null}
        });
        assert_eq!(q.find_by_echo(&rewritten_strict), Some(seq_strict));
        q.dequeue(seq_strict);

        // Tier 2 / Tier 4 rewritten echo for the remaining loose sub (with nSigFigs: null)
        let rewritten_loose = json!({
            "method": "subscribe",
            "subscription": {"type": "l2Book", "coin": "BTC", "nSigFigs": null, "mantissa": null}
        });
        assert_eq!(q.find_by_echo(&rewritten_loose), Some(seq_loose));
        q.dequeue(seq_loose);

        // Tier 2 FIFO head probe with reordered keys & uppercase hex
        let seq_user = q.enqueue(make_pending(json!({"type": "userFills", "user": "0xAbCd"})));
        let reordered = json!({
            "method": "subscribe",
            "subscription": {"user": "0xABCD", "type": "userFills"}
        });
        assert_eq!(q.find_by_echo(&reordered), Some(seq_user));
    }

    #[tokio::test]
    async fn error_frames_and_signature_redaction() {
        let (url, _push_tx) = spawn_mock_hl_server().await;
        let transport = WebSocketTransport::new(WebSocketTransportOptions {
            url: Some(url),
            quota: Some(Arc::new(WebSocketQuota::default())),
            timeout_ms: Some(1_000),
            ..Default::default()
        })
        .unwrap();
        transport.ready(None).await.unwrap();

        // Inject a failed exchange request via timeout/disconnect and verify signature redaction
        let redacted = redact_frame_request(
            r#"{"method":"post","id":1,"request":{"type":"action","payload":{"action":{"type":"order"},"nonce":1,"signature":{"r":"0xsecret","s":"0xsecret2","v":27}}}}"#,
            true,
        )
        .unwrap();
        assert_eq!(redacted["payload"]["signature"], json!("0x<redacted>"));

        // Inject an error frame matching "Already subscribed" for an in-flight subscription
        let (seq, rx) = transport
            .inner
            .send_post_or_sub(
                RequestMethod::Subscribe,
                r#"{"method":"subscribe","subscription":{"coin":"ETH","type":"l2Book"}}"#.to_owned(),
                None,
                Some(EchoMeta::new(
                    r#"{"method":"subscribe","subscription":{"coin":"ETH","type":"l2Book"}}"#.to_owned(),
                    json!({"method": "subscribe", "subscription": {"coin": "ETH", "type": "l2Book"}}),
                )),
                None,
            )
            .unwrap();
        let _ = seq;
        transport.inject_raw_frame_for_test(
            r#"{"channel":"error","data":"Already subscribed: {\"type\":\"l2Book\",\"coin\":\"ETH\"}"}"#,
        );
        let err = rx.await.unwrap().unwrap_err();
        assert!(err.to_string().contains("Already subscribed"));

        transport.close().await;
    }

    #[tokio::test]
    async fn keepalive_blackhole_triggers_reconnect_and_resubscribe() {
        // Server that drops pings on the first connection (blackhole), then answers normally on the second!
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let conn_num = Arc::new(AtomicU64::new(0));
        let sub_count = Arc::new(AtomicU64::new(0));
        let frame_sent = Arc::new(AtomicBool::new(false));
        let conn_num_srv = conn_num.clone();
        let sub_count_srv = sub_count.clone();
        let frame_sent_srv = frame_sent.clone();

        let server_task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let n = conn_num_srv.fetch_add(1, Ordering::SeqCst);
                let sc = sub_count_srv.clone();
                let fs = frame_sent_srv.clone();
                tokio::spawn(async move {
                    let Ok(ws) = tokio_tungstenite::accept_async(stream).await else { return };
                    let (mut sink, mut source) = ws.split();
                    while let Some(Ok(Message::Text(text))) = source.next().await {
                        let Ok(val) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                        match val.get("method").and_then(Value::as_str) {
                            Some("ping") => {
                                // Blackhole pings on connection #0; respond on connection >= 1
                                if n >= 1 {
                                    let _ = sink.send(Message::Text(r#"{"channel":"pong"}"#.into())).await;
                                }
                            }
                            Some("subscribe") => {
                                sc.fetch_add(1, Ordering::SeqCst);
                                let resp = json!({
                                    "channel": "subscriptionResponse",
                                    "data": { "method": "subscribe", "subscription": val["subscription"] }
                                });
                                let _ = sink.send(Message::Text(resp.to_string().into())).await;
                                if n >= 1 && !fs.swap(true, Ordering::SeqCst) {
                                    let _ = sink
                                        .send(Message::Text(
                                            r#"{"channel":"allMids","data":{"mids":{"BTC":"2"}}}"#.into(),
                                        ))
                                        .await;
                                }
                            }
                            _ => {}
                        }
                    }
                });
            }
        });

        let transport = WebSocketTransport::new(WebSocketTransportOptions {
            url: Some(format!("ws://{addr}/ws")),
            quota: Some(Arc::new(WebSocketQuota::default())),
            keep_alive: WebSocketKeepAliveOptions {
                interval_ms: 40,
                timeout_ms: 80,
            },
            resubscribe: true,
            ..Default::default()
        })
        .unwrap();

        transport.ready(None).await.unwrap();
        let frames = Arc::new(AtomicU64::new(0));
        let f_clone = frames.clone();
        let sub = transport
            .subscribe(
                "allMids",
                json!({"type": "allMids"}),
                Arc::new(move |_| { f_clone.fetch_add(1, Ordering::SeqCst); }),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();

        // Wait for keep-alive blackhole detection -> reconnect -> automatic resubscribe -> frame delivery!
        for _ in 0..150 {
            if frames.load(Ordering::SeqCst) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(conn_num.load(Ordering::SeqCst) >= 2, "expected reconnect after blackhole");
        assert!(sub_count.load(Ordering::SeqCst) >= 2, "expected automatic resubscribe");
        assert_eq!(frames.load(Ordering::SeqCst), 1);
        assert!(!sub.failure_signal().is_cancelled());

        // Closing transport permanently triggers failure_signal on surviving confirmed subscriptions!
        transport.close().await;
        server_task.abort();
        assert!(sub.failure_signal().is_cancelled());
        assert!(sub.failure_reason().is_some());
    }
}
