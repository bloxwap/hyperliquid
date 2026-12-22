//! Tier 2 live TCP/HTTP/WebSocket RPC loopback load benchmark for `bloxwap-hyperliquid`.
//!
//! Runs real `HttpTransport`, `WebSocketTransport`, `InfoClient`, `ExchangeClient`, and
//! `SubscriptionClient` workloads over real localhost TCP (`127.0.0.1`) sockets with zero mocks.
//!
//! Can target either:
//! - An embedded high-speed `tokio` + `tokio-tungstenite` Hyperliquid loopback server on
//!   `127.0.0.1:0` (default), or
//! - An external loopback server (e.g. `packages/hyperliquid/.dev/perf/_loopbackServer.ts`) via
//!   `--http-url` and `--ws-url` for apples-to-apples TS-vs-Rust head-to-head runs.

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use clap::Parser;
use dashmap::DashMap;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use futures_util::future::try_join_all;
use futures_util::{SinkExt, StreamExt};
use hyperliquid::api::exchange::{
    OrderGrouping, OrderParams, OrderRequestParams, OrderType, Tif,
};
use hyperliquid::api::subscription::{
    ActiveAssetCtxParams, AllMidsParams, BboParams, CandleParams, ClearinghouseStateParams,
    L2BookParams, SpotStateParams, TradesParams,
};
use hyperliquid::{
    DispatchPolicy, Endpoint, ExchangeClient, ExchangeConfig, ExchangeSigner,
    HttpRateLimitRetryOptions, HttpTransport, HttpTransportOptions, HyperliquidError, InfoClient,
    NonceManager, PrivateKeyWallet, RequestTransport, Result, Runtime, SubscribeOptions,
    SubscriptionClient, SubscriptionTransport, SystemRuntime, WebSocketKeepAliveOptions,
    WebSocketQuota, WebSocketQuotaOptions, WebSocketTransport, WebSocketTransportOptions,
};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{self, Write as _};
use std::path::Path;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{Message, Utf8Bytes};
use tokio_util::sync::CancellationToken;

/// Deterministic synthetic unfunded secp256k1 private key for offline loopback signing benchmarks.
const TEST_PRIVATE_KEY: &str =
    "0x1111111111111111111111111111111111111111111111111111111111111111";

const ALL_SUITES: [&str; 6] = [
    "connect",
    "http",
    "ws_post",
    "exchange_http",
    "firehose",
    "fast_asset_ctxs",
];

const DEFAULT_INFO_BODY: &str = r#"{"BTC":"97000.0","ETH":"3400.5","SOL":"180.25"}"#;
const ORDER_SUCCESS_BODY: &str =
    r#"{"status":"ok","response":{"type":"order","data":{"statuses":[{"resting":{"oid":1}}]}}}"#;

// =============================================================================
// CLI Arguments
// =============================================================================

#[derive(Debug, Parser)]
#[command(
    name = "loopback_load",
    version,
    about = "Tier 2 live HTTP + WebSocket RPC loopback load benchmark for bloxwap-hyperliquid"
)]
struct Cli {
    /// Connect HTTP suites to an existing loopback HTTP server (e.g. http://127.0.0.1:PORT).
    /// When omitted, an embedded tokio HTTP/1.1 + WebSocket server is started on 127.0.0.1:0.
    #[arg(long, value_name = "URL")]
    http_url: Option<String>,

    /// Connect WebSocket suites to an existing loopback WS server (e.g. ws://127.0.0.1:PORT/ws).
    /// When omitted, an embedded tokio HTTP/1.1 + WebSocket server is started on 127.0.0.1:0.
    #[arg(long, value_name = "URL")]
    ws_url: Option<String>,

    /// Quick mode matching loopback_load.ts --quick (smaller counts for fast iteration).
    #[arg(long, default_value_t = false)]
    quick: bool,

    /// Write machine-readable JSON report to this path.
    #[arg(long, value_name = "PATH")]
    out: Option<String>,

    /// Optional comma-separated subset of suites:
    /// connect,http,ws_post,exchange_http,firehose,fast_asset_ctxs
    #[arg(long, value_name = "CSV")]
    suite: Option<String>,
}

// =============================================================================
// Report Schema & Statistics
// =============================================================================

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportMeta {
    runtime: String,
    cpu: String,
    os: String,
    date: String,
    quick: bool,
    http_url: String,
    ws_url: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LoopbackReport {
    schema: u32,
    meta: ReportMeta,
    suites: SuitesReport,
}

#[derive(Debug, Default, Serialize)]
struct SuitesReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    connect: Option<ConnectSuiteResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    http: Option<HttpSuiteResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ws_post: Option<WsPostSuiteResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exchange_http: Option<ExchangeHttpSuiteResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    firehose: Option<FirehoseSuiteResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fast_asset_ctxs: Option<FastAssetCtxsSuiteResult>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConnectSuiteResult {
    rounds: usize,
    cold_connect_ms: f64,
    connect_p50_ms: f64,
    connect_p95_ms: f64,
    connect_max_ms: f64,
    first_sub_p50_ms: f64,
    first_sub_p95_ms: f64,
    first_sub_max_ms: f64,
    first_post_p50_ms: f64,
    first_post_p95_ms: f64,
    first_post_max_ms: f64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct HttpSuiteResult {
    seq_count: usize,
    seq_elapsed_ms: f64,
    seq_p50_ms: f64,
    seq_p95_ms: f64,
    seq_p99_ms: f64,
    seq_req_per_sec: f64,
    conc_count: usize,
    conc_elapsed_ms: f64,
    conc_req_per_sec: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    keep_alive_reuse_ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    storm_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    storm_succeeded: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    http_429_emitted: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    storm_elapsed_ms: Option<f64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WsPostSuiteResult {
    seq_count: usize,
    seq_elapsed_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    req_per_sec: f64,
    conc_100_count: usize,
    conc_100_elapsed_ms: f64,
    conc_100_req_per_sec: f64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExchangeBurstPoint {
    size: usize,
    elapsed_ms: f64,
    orders_per_sec: f64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExchangeHttpSuiteResult {
    seq_count: usize,
    seq_elapsed_ms: f64,
    seq_p50_ms: f64,
    seq_p95_ms: f64,
    seq_p99_ms: f64,
    orders_per_sec: f64,
    burst_50_elapsed_ms: f64,
    burst_50_orders_per_sec: f64,
    bursts: Vec<ExchangeBurstPoint>,
    batch_100_iterations: usize,
    batch_100_p50_ms: f64,
    batch_100_p95_ms: f64,
    batch_100_orders_per_sec: f64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FirehoseSuiteResult {
    subscriptions: usize,
    total_frames: usize,
    expected_deliveries: u64,
    delivered: u64,
    elapsed_sec: f64,
    goodput_frames_per_sec: f64,
    goodput_mb_per_sec: f64,
    interleaved_post_count: usize,
    interleaved_post_p50_ms: f64,
    interleaved_post_p99_ms: f64,
    interleaved_order_count: usize,
    interleaved_order_p50_ms: f64,
    interleaved_order_p99_ms: f64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FastAssetCtxsSuiteResult {
    frames: usize,
    listeners: usize,
    expected_deliveries: u64,
    deliveries: u64,
    elapsed_ms: f64,
    frames_per_sec: f64,
    p50_us_per_frame: f64,
    p95_us_per_frame: f64,
    avg_us_per_frame: f64,
}

/// Nearest-rank percentile of a numeric slice (non-mutating).
fn percentile(values: &[f64], q: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let rank = ((q * sorted.len() as f64).ceil() as isize - 1).clamp(0, (sorted.len() - 1) as isize);
    sorted[rank as usize]
}

fn max_val(values: &[f64]) -> f64 {
    values.iter().copied().fold(0.0_f64, f64::max)
}

#[inline]
fn round2(n: f64) -> f64 {
    if n.is_finite() {
        (n * 100.0).round() / 100.0
    } else {
        0.0
    }
}

#[inline]
fn round3(n: f64) -> f64 {
    if n.is_finite() {
        (n * 1_000.0).round() / 1_000.0
    } else {
        0.0
    }
}

/// Deterministic zero-jitter runtime for 429 retry-storm benchmarks (delegates clocks to `SystemRuntime`).
struct ZeroJitterRuntime {
    inner: Arc<dyn Runtime>,
}

impl ZeroJitterRuntime {
    fn new() -> Self {
        Self {
            inner: SystemRuntime::shared(),
        }
    }
}

impl Runtime for ZeroJitterRuntime {
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }

    fn monotonic_ms(&self) -> f64 {
        self.inner.monotonic_ms()
    }

    fn random(&self) -> f64 {
        0.0
    }
}

// =============================================================================
// Embedded High-Speed HTTP/1.1 Keep-Alive + WebSocket Loopback Server
// =============================================================================

/// Replays already-read HTTP upgrade bytes before reading from the underlying `TcpStream`.
struct PrefixedStream {
    prefix: Vec<u8>,
    pos: usize,
    inner: TcpStream,
}

impl PrefixedStream {
    fn new(prefix: Vec<u8>, inner: TcpStream) -> Self {
        Self {
            prefix,
            pos: 0,
            inner,
        }
    }
}

impl AsyncRead for PrefixedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.pos < self.prefix.len() {
            let remaining = &self.prefix[self.pos..];
            let to_copy = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..to_copy]);
            self.pos += to_copy;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for PrefixedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[derive(Clone)]
struct WsConnHandle {
    stream_tx: mpsc::Sender<Message>,
}

impl WsConnHandle {
    #[inline]
    async fn send_text(&self, text: Utf8Bytes) -> bool {
        self.stream_tx.send(Message::Text(text)).await.is_ok()
    }
}

struct EmbeddedServerState {
    tcp_connections: AtomicU64,
    http_requests: AtomicU64,
    http_429_emitted: AtomicU64,
    http_429_attempts: DashMap<String, u32>,
    http_429_global_counter: AtomicU64,
    error_429_response: Vec<u8>,
    info_200_response: Vec<u8>,
    exchange_200_response: Vec<u8>,
    head_200_response: Vec<u8>,
    last_ws_conn: Mutex<Option<WsConnHandle>>,
}

impl EmbeddedServerState {
    fn new() -> Self {
        let error_429_body = format!("rate limit exceeded: {}", "x".repeat(16_384));
        let error_429_response = format!(
            "HTTP/1.1 429 Too Many Requests\r\nContent-Type: text/plain\r\nRetry-After: 0\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
            error_429_body.len(),
            error_429_body
        )
        .into_bytes();

        let info_200_response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
            DEFAULT_INFO_BODY.len(),
            DEFAULT_INFO_BODY
        )
        .into_bytes();

        let exchange_200_response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
            ORDER_SUCCESS_BODY.len(),
            ORDER_SUCCESS_BODY
        )
        .into_bytes();

        let head_200_response =
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n".to_vec();

        Self {
            tcp_connections: AtomicU64::new(0),
            http_requests: AtomicU64::new(0),
            http_429_emitted: AtomicU64::new(0),
            http_429_attempts: DashMap::new(),
            http_429_global_counter: AtomicU64::new(0),
            error_429_response,
            info_200_response,
            exchange_200_response,
            head_200_response,
            last_ws_conn: Mutex::new(None),
        }
    }

    fn reset_http_counters(&self) {
        self.tcp_connections.store(0, Ordering::Relaxed);
        self.http_requests.store(0, Ordering::Relaxed);
        self.http_429_emitted.store(0, Ordering::Relaxed);
        self.http_429_attempts.clear();
        self.http_429_global_counter.store(0, Ordering::Relaxed);
    }

    fn should_return_429(&self, body: &[u8]) -> bool {
        let req_key = serde_json::from_slice::<Value>(body).ok().and_then(|v| {
            v.get("reqId").and_then(|id| {
                if let Some(s) = id.as_str() {
                    Some(s.to_owned())
                } else {
                    id.as_u64().map(|n| n.to_string())
                }
            })
        });

        if let Some(key) = req_key {
            let mut entry = self.http_429_attempts.entry(key).or_insert(0);
            let seen = *entry;
            *entry = seen + 1;
            seen < 2
        } else {
            let n = self.http_429_global_counter.fetch_add(1, Ordering::Relaxed);
            n % 3 < 2
        }
    }
}

struct EmbeddedLoopbackServer {
    http_url: String,
    ws_url: String,
    state: Arc<EmbeddedServerState>,
    shutdown: CancellationToken,
    join_handle: tokio::task::JoinHandle<()>,
}

impl EmbeddedLoopbackServer {
    async fn start() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let state = Arc::new(EmbeddedServerState::new());
        let shutdown = CancellationToken::new();

        let accept_state = Arc::clone(&state);
        let accept_shutdown = shutdown.clone();
        let join_handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = accept_shutdown.cancelled() => break,
                    res = listener.accept() => {
                        let Ok((stream, _)) = res else {
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        accept_state.tcp_connections.fetch_add(1, Ordering::Relaxed);
                        let conn_state = Arc::clone(&accept_state);
                        let conn_shutdown = accept_shutdown.clone();
                        tokio::spawn(async move {
                            handle_embedded_connection(stream, conn_state, conn_shutdown).await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            http_url: format!("http://127.0.0.1:{}", addr.port()),
            ws_url: format!("ws://127.0.0.1:{}/ws", addr.port()),
            state,
            shutdown,
            join_handle,
        })
    }

    fn last_ws_conn(&self) -> Option<WsConnHandle> {
        self.state.last_ws_conn.lock().clone()
    }

    async fn close(self) {
        self.shutdown.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), self.join_handle).await;
    }
}

/// Serve persistent HTTP/1.1 keep-alive requests or upgrade to RFC 6455 WebSocket on `/ws`.
async fn handle_embedded_connection(
    mut stream: TcpStream,
    state: Arc<EmbeddedServerState>,
    shutdown: CancellationToken,
) {
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];

    loop {
        // 1. Read until complete HTTP headers (`\r\n\r\n`).
        let header_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            let n = tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                res = stream.read(&mut tmp) => match res {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                }
            };
            buf.extend_from_slice(&tmp[..n]);
            if buf.len() > 64 * 1024 {
                return;
            }
        };

        // 2. Parse request line + Content-Length / Upgrade / Connection headers.
        let Ok(head_str) = std::str::from_utf8(&buf[..header_end]) else {
            return;
        };
        let mut lines = head_str.split("\r\n");
        let Some(req_line) = lines.next() else {
            return;
        };
        let mut parts = req_line.split_whitespace();
        let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
            return;
        };
        let method = method.to_owned();
        let path = target.split('?').next().unwrap_or(target).to_owned();

        let mut content_length = 0usize;
        let mut is_ws_upgrade = false;
        let mut wants_close = false;
        for line in lines {
            if line.is_empty() {
                break;
            }
            if let Some((name, val)) = line.split_once(':') {
                let val = val.trim();
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = val.parse::<usize>().unwrap_or(0);
                } else if name.eq_ignore_ascii_case("upgrade")
                    && val.eq_ignore_ascii_case("websocket")
                {
                    is_ws_upgrade = true;
                } else if name.eq_ignore_ascii_case("connection")
                    && val.eq_ignore_ascii_case("close")
                {
                    wants_close = true;
                }
            }
        }

        // 3. WebSocket upgrade branch.
        if method == "GET" && is_ws_upgrade {
            let prefixed = PrefixedStream::new(buf, stream);
            handle_embedded_ws(prefixed, state, shutdown).await;
            return;
        }

        // 4. Read exact HTTP request body.
        let total_needed = header_end + content_length;
        while buf.len() < total_needed {
            let n = tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                res = stream.read(&mut tmp) => match res {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                }
            };
            buf.extend_from_slice(&tmp[..n]);
        }

        state.http_requests.fetch_add(1, Ordering::Relaxed);
        let body = &buf[header_end..total_needed];

        let response: &[u8] = if method == "HEAD" {
            &state.head_200_response
        } else if path.starts_with("/429") {
            if state.should_return_429(body) {
                state.http_429_emitted.fetch_add(1, Ordering::Relaxed);
                &state.error_429_response
            } else {
                &state.info_200_response
            }
        } else if path == "/exchange" {
            &state.exchange_200_response
        } else {
            &state.info_200_response
        };

        if stream.write_all(response).await.is_err() {
            return;
        }

        // Preserve any pipelined bytes for the next HTTP/1.1 keep-alive request.
        buf.drain(..total_needed);
        if wants_close {
            return;
        }
    }
}

async fn handle_embedded_ws(
    stream: PrefixedStream,
    state: Arc<EmbeddedServerState>,
    shutdown: CancellationToken,
) {
    let Ok(ws_stream) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    let (mut ws_sink, mut ws_source) = ws_stream.split();
    let (priority_tx, mut priority_rx) = mpsc::unbounded_channel::<Message>();
    let (stream_tx, mut stream_rx) = mpsc::channel::<Message>(256);

    let handle = WsConnHandle { stream_tx };
    *state.last_ws_conn.lock() = Some(handle);

    // Writer task prioritizes RPC replies (`post`, `subscribe`, `pong`) ahead of market-data
    // firehose frames and coalesces bursty frames with `feed()` + `flush()`.
    let writer_shutdown = shutdown.clone();
    let writer = tokio::spawn(async move {
        loop {
            let (first, is_priority) = tokio::select! {
                biased;
                _ = writer_shutdown.cancelled() => break,
                msg = priority_rx.recv() => match msg {
                    Some(m) => (m, true),
                    None => break,
                },
                msg = stream_rx.recv() => match msg {
                    Some(m) => (m, false),
                    None => break,
                }
            };
            if ws_sink.feed(first).await.is_err() {
                break;
            }
            let mut batched = 0usize;
            while batched < 64 {
                if let Ok(next) = priority_rx.try_recv() {
                    if ws_sink.feed(next).await.is_err() {
                        return;
                    }
                    batched += 1;
                    continue;
                }
                if is_priority {
                    break;
                }
                match stream_rx.try_recv() {
                    Ok(next) => {
                        if ws_sink.feed(next).await.is_err() {
                            return;
                        }
                        batched += 1;
                    }
                    Err(_) => break,
                }
            }
            if ws_sink.flush().await.is_err() {
                break;
            }
        }
    });

    let pong_text = Utf8Bytes::from_static(r#"{"channel":"pong"}"#);

    loop {
        let next = tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            item = ws_source.next() => item,
        };
        let Some(Ok(msg)) = next else {
            break;
        };
        match msg {
            Message::Text(text) => {
                let Ok(val) = serde_json::from_str::<Value>(text.as_str()) else {
                    continue;
                };
                let Some(method) = val.get("method").and_then(Value::as_str) else {
                    continue;
                };
                match method {
                    "ping" => {
                        let _ = priority_tx.send(Message::Text(pong_text.clone()));
                    }
                    "subscribe" | "unsubscribe" => {
                        let sub = val.get("subscription").cloned().unwrap_or(Value::Null);
                        let reply = json!({
                            "channel": "subscriptionResponse",
                            "data": {
                                "method": method,
                                "subscription": sub,
                            }
                        });
                        if let Ok(s) = serde_json::to_string(&reply) {
                            let _ = priority_tx.send(Message::Text(s.into()));
                        }
                    }
                    "post" => {
                        let Some(id) = val.get("id").and_then(Value::as_u64) else {
                            continue;
                        };
                        let req_type = val
                            .get("request")
                            .and_then(|r| r.get("type"))
                            .and_then(Value::as_str)
                            .unwrap_or("info");
                        let reply_str = if req_type == "action" {
                            format!(
                                r#"{{"channel":"post","data":{{"id":{id},"response":{{"type":"action","payload":{ORDER_SUCCESS_BODY}}}}}}}"#
                            )
                        } else {
                            let payload_type = val
                                .get("request")
                                .and_then(|r| r.get("payload"))
                                .and_then(|p| p.get("type"))
                                .and_then(Value::as_str)
                                .unwrap_or("allMids");
                            format!(
                                r#"{{"channel":"post","data":{{"id":{id},"response":{{"type":"info","payload":{{"type":"{payload_type}","data":{DEFAULT_INFO_BODY}}}}}}}}}"#
                            )
                        };
                        let _ = priority_tx.send(Message::Text(reply_str.into()));
                    }
                    _ => {}
                }
            }
            Message::Ping(payload) => {
                let _ = priority_tx.send(Message::Pong(payload));
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    drop(priority_tx);
    let _ = writer.await;
}

// =============================================================================
// Order Helpers
// =============================================================================

fn make_single_order(i: usize) -> OrderRequestParams {
    OrderRequestParams {
        orders: vec![OrderParams {
            a: (i % 200) as u64,
            coin: None,
            b: i % 2 == 0,
            p: "97000".to_owned(),
            s: "0.01".to_owned(),
            r: false,
            t: OrderType::Limit { tif: Tif::Gtc },
            c: None,
        }],
        grouping: Some(OrderGrouping::Na),
        builder: None,
    }
}

fn make_batch_orders(count: usize) -> OrderRequestParams {
    let orders = (0..count)
        .map(|i| OrderParams {
            a: (i % 200) as u64,
            coin: None,
            b: i % 2 == 0,
            p: "97000".to_owned(),
            s: "0.01".to_owned(),
            r: false,
            t: OrderType::Limit { tif: Tif::Gtc },
            c: None,
        })
        .collect();
    OrderRequestParams {
        orders,
        grouping: Some(OrderGrouping::Na),
        builder: None,
    }
}

fn make_unthrottled_quota() -> Result<Arc<WebSocketQuota>> {
    Ok(Arc::new(WebSocketQuota::new(WebSocketQuotaOptions {
        max_connections: Some(64),
        max_connection_attempts_per_minute: None,
        max_subscriptions: Some(1_000),
        max_unique_users: Some(14),
        rate_limit: None,
        runtime: None,
    })?))
}

fn make_compressed_fast_asset_ctxs_frame(coin_count: usize) -> Result<Utf8Bytes> {
    let mut ctxs = serde_json::Map::with_capacity(coin_count);
    for i in 0..coin_count {
        ctxs.insert(
            format!("COIN{i}"),
            json!({
                "markPx": format!("{:.2}", 1000.0 + (i as f64) * 1.37),
                "midPx": format!("{:.2}", 1000.0 + (i as f64) * 1.36),
            }),
        );
    }
    let raw_json = serde_json::to_vec(&Value::Object(ctxs))?;
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&raw_json)?;
    let deflated = encoder.finish()?;
    let b64 = BASE64_STANDARD.encode(&deflated);
    let envelope = format!(r#"{{"channel":"fastAssetCtxs","data":"{b64}"}}"#);
    Ok(Utf8Bytes::from(envelope))
}

async fn wait_until_at_least(counter: &AtomicU64, target: u64, timeout: Duration, label: &str) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while counter.load(Ordering::Acquire) < target {
        if Instant::now() >= deadline {
            return Err(HyperliquidError::transport(format!(
                "Timed out after {} ms waiting for {label} ({}/{})",
                timeout.as_millis(),
                counter.load(Ordering::Acquire),
                target
            )));
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    Ok(())
}

// =============================================================================
// Suite 1: Connect + First Subscribe + First Post
// =============================================================================

async fn run_connect_suite(ws_url: &str, quick: bool) -> Result<ConnectSuiteResult> {
    let rounds = if quick { 5 } else { 15 };
    let mut connect_ms = Vec::with_capacity(rounds);
    let mut first_sub_ms = Vec::with_capacity(rounds);
    let mut first_post_ms = Vec::with_capacity(rounds);
    let all_mids_payload = json!({ "type": "allMids" });

    for _ in 0..rounds {
        let quota = make_unthrottled_quota()?;
        let t0 = Instant::now();
        let transport = Arc::new(WebSocketTransport::new(WebSocketTransportOptions {
            url: Some(ws_url.to_owned()),
            quota: Some(quota),
            ..Default::default()
        })?);
        transport.ready(None).await?;
        let t_open = Instant::now();

        let sub_client =
            SubscriptionClient::new(Arc::clone(&transport) as Arc<dyn SubscriptionTransport>);
        let sub = sub_client
            .l2_book(L2BookParams::new("BTC"), |_| {}, SubscribeOptions::default())
            .await?;
        let t_sub = Instant::now();

        let _ = transport
            .request(Endpoint::Info, &all_mids_payload, None)
            .await?;
        let t_post = Instant::now();

        connect_ms.push((t_open - t0).as_secs_f64() * 1000.0);
        first_sub_ms.push((t_sub - t_open).as_secs_f64() * 1000.0);
        first_post_ms.push((t_post - t_sub).as_secs_f64() * 1000.0);

        let _ = sub.unsubscribe().await;
        transport.close().await;
    }

    let warm_connect = if connect_ms.len() > 1 {
        &connect_ms[1..]
    } else {
        &connect_ms[..]
    };
    let warm_sub = if first_sub_ms.len() > 1 {
        &first_sub_ms[1..]
    } else {
        &first_sub_ms[..]
    };
    let warm_post = if first_post_ms.len() > 1 {
        &first_post_ms[1..]
    } else {
        &first_post_ms[..]
    };

    Ok(ConnectSuiteResult {
        rounds,
        cold_connect_ms: round3(connect_ms[0]),
        connect_p50_ms: round3(percentile(warm_connect, 0.50)),
        connect_p95_ms: round3(percentile(warm_connect, 0.95)),
        connect_max_ms: round3(max_val(warm_connect)),
        first_sub_p50_ms: round3(percentile(warm_sub, 0.50)),
        first_sub_p95_ms: round3(percentile(warm_sub, 0.95)),
        first_sub_max_ms: round3(max_val(warm_sub)),
        first_post_p50_ms: round3(percentile(warm_post, 0.50)),
        first_post_p95_ms: round3(percentile(warm_post, 0.95)),
        first_post_max_ms: round3(max_val(warm_post)),
    })
}

// =============================================================================
// Suite 2: HTTP Keep-Alive Sequential, Concurrent & 429 Retry Storm
// =============================================================================

async fn run_http_suite(
    http_url: &str,
    embedded: Option<&EmbeddedLoopbackServer>,
    quick: bool,
) -> Result<HttpSuiteResult> {
    let seq_count = if quick { 50 } else { 150 };
    let conc_count = if quick { 30 } else { 60 };
    let storm_count = if quick { 30 } else { 60 };

    if let Some(srv) = embedded {
        srv.state.reset_http_counters();
    }

    let transport = Arc::new(HttpTransport::new(HttpTransportOptions {
        api_url: Some(http_url.to_owned()),
        ..Default::default()
    })?);
    let info = InfoClient::new(Arc::clone(&transport) as Arc<dyn RequestTransport>);

    // Warm up keep-alive TCP connection(s).
    let warmup_count = 5usize;
    for _ in 0..warmup_count {
        let _ = info.all_mids(None).await?;
    }

    // Sequential allMids POSTs.
    let mut seq_latencies_ms = Vec::with_capacity(seq_count);
    let t_seq_start = Instant::now();
    for _ in 0..seq_count {
        let t0 = Instant::now();
        let _ = info.all_mids(None).await?;
        seq_latencies_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let seq_elapsed_ms = t_seq_start.elapsed().as_secs_f64() * 1000.0;
    let seq_req_per_sec = (seq_count as f64) / (seq_elapsed_ms / 1000.0);

    // Concurrent allMids POSTs.
    let t_conc_start = Instant::now();
    let futs = (0..conc_count).map(|_| info.all_mids(None));
    let _ = try_join_all(futs).await?;
    let conc_elapsed_ms = t_conc_start.elapsed().as_secs_f64() * 1000.0;
    let conc_req_per_sec = (conc_count as f64) / (conc_elapsed_ms / 1000.0);

    let mut keep_alive_reuse_ratio = None;
    let mut storm_count_out = None;
    let mut storm_succeeded_out = None;
    let mut http_429_emitted_out = None;
    let mut storm_elapsed_ms_out = None;

    // 429 retry storm against embedded server's `/429` route (verifies keep-alive + retry recovery).
    if let Some(srv) = embedded {
        let total_conns = srv.state.tcp_connections.load(Ordering::Relaxed).max(1);
        let total_reqs = (warmup_count + seq_count + conc_count) as f64;
        keep_alive_reuse_ratio = Some(round2(total_reqs / (total_conns as f64)));

        srv.state.reset_http_counters();
        let retry_transport = Arc::new(HttpTransport::new(HttpTransportOptions {
            api_url: Some(format!("{}/429", srv.http_url)),
            retry_on_rate_limit: Some(HttpRateLimitRetryOptions {
                max_retries: 3,
                max_delay_ms: 500,
            }),
            runtime: Some(Arc::new(ZeroJitterRuntime::new())),
            ..Default::default()
        })?);

        let t_storm = Instant::now();
        let storm_futs = (0..storm_count).map(|i| {
            let t = Arc::clone(&retry_transport);
            async move {
                let payload = json!({ "type": "allMids", "reqId": i });
                t.request(Endpoint::Info, &payload, None).await
            }
        });
        let outcomes = futures_util::future::join_all(storm_futs).await;
        let storm_elapsed_ms = t_storm.elapsed().as_secs_f64() * 1000.0;
        let succeeded = outcomes.iter().filter(|r| r.is_ok()).count();
        let emitted_429 = srv.state.http_429_emitted.load(Ordering::Relaxed);

        if succeeded != storm_count || emitted_429 == 0 {
            return Err(HyperliquidError::transport(format!(
                "429 retry storm failed: {succeeded}/{storm_count} succeeded ({emitted_429} 429s emitted)"
            )));
        }

        storm_count_out = Some(storm_count);
        storm_succeeded_out = Some(succeeded);
        http_429_emitted_out = Some(emitted_429);
        storm_elapsed_ms_out = Some(round3(storm_elapsed_ms));
    }

    Ok(HttpSuiteResult {
        seq_count,
        seq_elapsed_ms: round3(seq_elapsed_ms),
        seq_p50_ms: round3(percentile(&seq_latencies_ms, 0.50)),
        seq_p95_ms: round3(percentile(&seq_latencies_ms, 0.95)),
        seq_p99_ms: round3(percentile(&seq_latencies_ms, 0.99)),
        seq_req_per_sec: round2(seq_req_per_sec),
        conc_count,
        conc_elapsed_ms: round3(conc_elapsed_ms),
        conc_req_per_sec: round2(conc_req_per_sec),
        keep_alive_reuse_ratio,
        storm_count: storm_count_out,
        storm_succeeded: storm_succeeded_out,
        http_429_emitted: http_429_emitted_out,
        storm_elapsed_ms: storm_elapsed_ms_out,
    })
}

// =============================================================================
// Suite 3: WebSocket `post` Sequential & 100-Concurrent In-Flight
// =============================================================================

async fn run_ws_post_suite(ws_url: &str, quick: bool) -> Result<WsPostSuiteResult> {
    let seq_count = if quick { 100 } else { 300 };
    let conc_count = 100usize;

    let quota = make_unthrottled_quota()?;
    let transport = Arc::new(WebSocketTransport::new(WebSocketTransportOptions {
        url: Some(ws_url.to_owned()),
        quota: Some(quota),
        ..Default::default()
    })?);
    transport.ready(None).await?;

    let info = InfoClient::new(Arc::clone(&transport) as Arc<dyn RequestTransport>);

    // Warmup.
    for _ in 0..5 {
        let _ = info.all_mids(None).await?;
    }

    // Sequential WS post round-trips.
    let mut seq_latencies_ms = Vec::with_capacity(seq_count);
    let t_seq_start = Instant::now();
    for _ in 0..seq_count {
        let t0 = Instant::now();
        let _ = info.all_mids(None).await?;
        seq_latencies_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let seq_elapsed_ms = t_seq_start.elapsed().as_secs_f64() * 1000.0;
    let req_per_sec = (seq_count as f64) / (seq_elapsed_ms / 1000.0);

    // 100 concurrent in-flight WS posts.
    let t_conc_start = Instant::now();
    let futs = (0..conc_count).map(|_| info.all_mids(None));
    let _ = try_join_all(futs).await?;
    let conc_elapsed_ms = t_conc_start.elapsed().as_secs_f64() * 1000.0;
    let conc_req_per_sec = (conc_count as f64) / (conc_elapsed_ms / 1000.0);

    transport.close().await;

    Ok(WsPostSuiteResult {
        seq_count,
        seq_elapsed_ms: round3(seq_elapsed_ms),
        p50_ms: round3(percentile(&seq_latencies_ms, 0.50)),
        p95_ms: round3(percentile(&seq_latencies_ms, 0.95)),
        p99_ms: round3(percentile(&seq_latencies_ms, 0.99)),
        req_per_sec: round2(req_per_sec),
        conc_100_count: conc_count,
        conc_100_elapsed_ms: round3(conc_elapsed_ms),
        conc_100_req_per_sec: round2(conc_req_per_sec),
    })
}

// =============================================================================
// Suite 4: Signed ExchangeClient Orders over Live HTTP Keep-Alive
// =============================================================================

async fn run_exchange_http_suite(http_url: &str, quick: bool) -> Result<ExchangeHttpSuiteResult> {
    let seq_count = if quick { 100 } else { 300 };
    let burst_sizes: &[usize] = &[1, 10, 25, 50];
    let batch_iters = 20usize;

    let transport = Arc::new(HttpTransport::new(HttpTransportOptions {
        api_url: Some(http_url.to_owned()),
        ..Default::default()
    })?);
    let wallet = Arc::new(PrivateKeyWallet::from_hex(TEST_PRIVATE_KEY)?);
    let config = ExchangeConfig::new(
        Arc::clone(&transport) as Arc<dyn RequestTransport>,
        ExchangeSigner::Single(wallet),
    )
    .with_dispatch_policy(DispatchPolicy::Ordered)
    .with_nonce_manager(Arc::new(NonceManager::new()));
    let exchange = ExchangeClient::new(config)?;
    exchange.warmup().await?;

    // Warm up keep-alive pool.
    for i in 0..5 {
        let _ = exchange.order(make_single_order(i)).await?;
    }

    // 1. Sequential signed orders.
    let mut seq_latencies_ms = Vec::with_capacity(seq_count);
    let t_seq_start = Instant::now();
    for i in 0..seq_count {
        let t0 = Instant::now();
        let _ = exchange.order(make_single_order(i)).await?;
        seq_latencies_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let seq_elapsed_ms = t_seq_start.elapsed().as_secs_f64() * 1000.0;
    let orders_per_sec = (seq_count as f64) / (seq_elapsed_ms / 1000.0);

    // 2. Concurrent bursts (`Ordered` dispatch, overlapping on the wire).
    let mut bursts = Vec::with_capacity(burst_sizes.len());
    let mut burst_50_elapsed_ms = 0.0;
    let mut burst_50_orders_per_sec = 0.0;
    for &size in burst_sizes {
        let t0 = Instant::now();
        let futs = (0..size).map(|i| exchange.order(make_single_order(i)));
        let _ = try_join_all(futs).await?;
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let ops = (size as f64) / (elapsed_ms / 1000.0);
        if size == 50 {
            burst_50_elapsed_ms = elapsed_ms;
            burst_50_orders_per_sec = ops;
        }
        bursts.push(ExchangeBurstPoint {
            size,
            elapsed_ms: round3(elapsed_ms),
            orders_per_sec: round2(ops),
        });
    }

    // 3. Batch of 100 orders in 1 signed request (20 iterations).
    let batch_template = make_batch_orders(100);
    let mut batch_latencies_ms = Vec::with_capacity(batch_iters);
    let t_batch_start = Instant::now();
    for _ in 0..batch_iters {
        let t0 = Instant::now();
        let _ = exchange.order(batch_template.clone()).await?;
        batch_latencies_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let batch_total_sec = t_batch_start.elapsed().as_secs_f64();
    let batch_100_orders_per_sec = ((batch_iters * 100) as f64) / batch_total_sec;

    Ok(ExchangeHttpSuiteResult {
        seq_count,
        seq_elapsed_ms: round3(seq_elapsed_ms),
        seq_p50_ms: round3(percentile(&seq_latencies_ms, 0.50)),
        seq_p95_ms: round3(percentile(&seq_latencies_ms, 0.95)),
        seq_p99_ms: round3(percentile(&seq_latencies_ms, 0.99)),
        orders_per_sec: round2(orders_per_sec),
        burst_50_elapsed_ms: round3(burst_50_elapsed_ms),
        burst_50_orders_per_sec: round2(burst_50_orders_per_sec),
        bursts,
        batch_100_iterations: batch_iters,
        batch_100_p50_ms: round3(percentile(&batch_latencies_ms, 0.50)),
        batch_100_p95_ms: round3(percentile(&batch_latencies_ms, 0.95)),
        batch_100_orders_per_sec: round2(batch_100_orders_per_sec),
    })
}

// =============================================================================
// Suite 5: 100-Subscription Mixed-Channel Firehose + Interleaved Orders & Posts
// =============================================================================

async fn run_firehose_suite(
    server: &EmbeddedLoopbackServer,
    quick: bool,
) -> Result<FirehoseSuiteResult> {
    let total_frames = if quick { 10_000 } else { 30_000 };

    let quota = make_unthrottled_quota()?;
    let transport = Arc::new(WebSocketTransport::new(WebSocketTransportOptions {
        url: Some(server.ws_url.clone()),
        quota: Some(quota),
        keep_alive: WebSocketKeepAliveOptions {
            interval_ms: 250,
            timeout_ms: 750,
        },
        ..Default::default()
    })?);
    transport.ready(None).await?;

    let sub_client =
        SubscriptionClient::new(Arc::clone(&transport) as Arc<dyn SubscriptionTransport>);
    let wallet = Arc::new(PrivateKeyWallet::from_hex(TEST_PRIVATE_KEY)?);
    let exchange_cfg = ExchangeConfig::new(
        Arc::clone(&transport) as Arc<dyn RequestTransport>,
        ExchangeSigner::Single(wallet),
    )
    .with_nonce_manager(Arc::new(NonceManager::new()));
    let exchange = ExchangeClient::new(exchange_cfg)?;
    exchange.warmup().await?;

    let delivered = Arc::new(AtomicU64::new(0));
    let users: Vec<String> = (1..=3).map(|i| format!("0x{i:040x}")).collect();

    // Register 100 subscriptions:
    // 40 l2Book, 20 trades, 20 bbo, 10 candle, 5 activeAssetCtx, 3 clearinghouseState, 1 spotState, 1 allMids.
    let mut sub_handles = Vec::with_capacity(100);
    for i in 0..40 {
        let d = Arc::clone(&delivered);
        sub_handles.push(
            sub_client
                .l2_book(
                    L2BookParams::new(format!("FH{i}")),
                    move |_| {
                        d.fetch_add(1, Ordering::Release);
                    },
                    SubscribeOptions::default(),
                )
                .await?,
        );
    }
    for i in 0..20 {
        let d = Arc::clone(&delivered);
        sub_handles.push(
            sub_client
                .trades(
                    TradesParams::new(format!("FH{i}")),
                    move |_| {
                        d.fetch_add(1, Ordering::Release);
                    },
                    SubscribeOptions::default(),
                )
                .await?,
        );
    }
    for i in 0..20 {
        let d = Arc::clone(&delivered);
        sub_handles.push(
            sub_client
                .bbo(
                    BboParams::new(format!("FH{i}")),
                    move |_| {
                        d.fetch_add(1, Ordering::Release);
                    },
                    SubscribeOptions::default(),
                )
                .await?,
        );
    }
    for i in 0..10 {
        let d = Arc::clone(&delivered);
        sub_handles.push(
            sub_client
                .candle(
                    CandleParams::new(format!("FH{i}"), "1m"),
                    move |_| {
                        d.fetch_add(1, Ordering::Release);
                    },
                    SubscribeOptions::default(),
                )
                .await?,
        );
    }
    for i in 0..5 {
        let d = Arc::clone(&delivered);
        sub_handles.push(
            sub_client
                .active_asset_ctx(
                    ActiveAssetCtxParams::new(format!("FH{i}")),
                    move |_| {
                        d.fetch_add(1, Ordering::Release);
                    },
                    SubscribeOptions::default(),
                )
                .await?,
        );
    }
    for u in &users {
        let d = Arc::clone(&delivered);
        sub_handles.push(
            sub_client
                .clearinghouse_state(
                    ClearinghouseStateParams::new(u.clone()),
                    move |_| {
                        d.fetch_add(1, Ordering::Release);
                    },
                    SubscribeOptions::default(),
                )
                .await?,
        );
    }
    {
        let d = Arc::clone(&delivered);
        sub_handles.push(
            sub_client
                .spot_state(
                    SpotStateParams::new(users[0].clone()),
                    move |_| {
                        d.fetch_add(1, Ordering::Release);
                    },
                    SubscribeOptions::default(),
                )
                .await?,
        );
    }
    {
        let d = Arc::clone(&delivered);
        sub_handles.push(
            sub_client
                .all_mids(
                    AllMidsParams::new(),
                    move |_| {
                        d.fetch_add(1, Ordering::Release);
                    },
                    SubscribeOptions::default(),
                )
                .await?,
        );
    }
    let subscriptions_count = sub_handles.len();

    // Build 20-frame mixed ring (17 matched = 85%, 3 noise = 15%, matching loopback_load.ts).
    let bids: Vec<Value> = (0..10)
        .map(|k| json!({ "px": format!("{}", 97_000 + k), "sz": "1.5", "n": 2 }))
        .collect();
    let asks: Vec<Value> = (0..10)
        .map(|k| json!({ "px": format!("{}", 97_010 + k), "sz": "1.2", "n": 2 }))
        .collect();
    let levels = json!([bids, asks]);

    struct RingSlot {
        msg: Utf8Bytes,
        bytes: usize,
        matched: bool,
    }

    let mut ring = Vec::with_capacity(20);
    for i in 0..20usize {
        let (val, matched) = match i {
            0 | 5 | 10 | 15 => (
                json!({ "channel": "l2Book", "data": { "coin": format!("FH{}", i % 40), "time": 1_700_000_000_000u64, "levels": levels } }),
                true,
            ),
            1 | 6 | 11 => (
                json!({
                    "channel": "trades",
                    "data": [{
                        "coin": format!("FH{}", i % 20),
                        "side": "B",
                        "px": "97000",
                        "sz": "0.1",
                        "time": 1_700_000_000_000u64,
                        "hash": "0x0",
                        "tid": i as u64
                    }]
                }),
                true,
            ),
            2 | 7 | 12 => (
                json!({
                    "channel": "bbo",
                    "data": {
                        "coin": format!("FH{}", i % 20),
                        "time": 1_700_000_000_000u64,
                        "bbo": [
                            { "px": "97000", "sz": "1", "n": 1 },
                            { "px": "97001", "sz": "1", "n": 1 }
                        ]
                    }
                }),
                true,
            ),
            3 | 13 => (
                json!({
                    "channel": "candle",
                    "data": {
                        "t": 1u64, "T": 2u64, "s": format!("FH{}", i % 10), "i": "1m",
                        "o": "1", "c": "2", "h": "3", "l": "1", "v": "10", "n": 5u64
                    }
                }),
                true,
            ),
            4 | 14 => (
                json!({
                    "channel": "activeAssetCtx",
                    "data": { "coin": format!("FH{}", i % 5), "ctx": { "markPx": "97005" } }
                }),
                true,
            ),
            8 => (
                json!({
                    "channel": "clearinghouseState",
                    "data": {
                        "dex": "",
                        "user": users[0],
                        "clearinghouseState": { "assetPositions": [], "withdrawable": "1000", "time": 1u64 }
                    }
                }),
                true,
            ),
            16 => (
                json!({
                    "channel": "spotState",
                    "data": {
                        "user": users[0],
                        "spotState": { "balances": [{ "coin": "USDC", "token": 0u64, "total": "1000", "hold": "0", "entryNtl": "0" }] }
                    }
                }),
                true,
            ),
            17 => (
                json!({
                    "channel": "allMids",
                    "data": { "mids": { "BTC": "97000", "ETH": "3400" } }
                }),
                true,
            ),
            9 => (
                json!({ "channel": "orderUpdates", "data": [{ "status": "open" }] }),
                false,
            ),
            _ => (
                json!({ "channel": "l2Book", "data": { "coin": "UNSUB", "time": 0u64, "levels": levels } }),
                false,
            ),
        };
        let text = serde_json::to_string(&val)?;
        let bytes = text.len() + 4; // approximate RFC 6455 frame header + UTF-8 payload
        ring.push(RingSlot {
            msg: Utf8Bytes::from(text),
            bytes,
            matched,
        });
    }

    let conn = server
        .last_ws_conn()
        .ok_or_else(|| HyperliquidError::transport("Embedded server has no active WS connection"))?;

    let firehose_active = Arc::new(AtomicBool::new(true));
    let active_for_priority = Arc::clone(&firehose_active);
    let transport_for_priority = Arc::clone(&transport);
    let exchange_for_priority = exchange.clone();

    let priority_task = tokio::spawn(async move {
        let mut post_lats = Vec::new();
        let mut order_lats = Vec::new();
        let all_mids_payload = json!({ "type": "allMids" });
        let mut step = 0usize;

        while active_for_priority.load(Ordering::Acquire) || (order_lats.is_empty() || post_lats.is_empty()) {
            let t0 = Instant::now();
            if step % 3 == 0 {
                if exchange_for_priority.order(make_single_order(step)).await.is_ok() {
                    order_lats.push(t0.elapsed().as_secs_f64() * 1000.0);
                }
            } else if transport_for_priority
                .request(Endpoint::Info, &all_mids_payload, None)
                .await
                .is_ok()
            {
                post_lats.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            step += 1;
            if !active_for_priority.load(Ordering::Acquire)
                && !order_lats.is_empty()
                && !post_lats.is_empty()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        (post_lats, order_lats)
    });

    let mut total_bytes_sent = 0usize;
    let mut expected_deliveries = 0u64;
    let t_start = Instant::now();

    for i in 0..total_frames {
        let slot = &ring[i % ring.len()];
        if slot.matched {
            expected_deliveries += 1;
        }
        total_bytes_sent += slot.bytes;
        if !conn.send_text(slot.msg.clone()).await {
            return Err(HyperliquidError::transport(
                "Firehose server WS channel closed unexpectedly",
            ));
        }
        if i % 256 == 255 {
            tokio::task::yield_now().await;
        }
    }

    wait_until_at_least(
        &delivered,
        expected_deliveries,
        Duration::from_secs(15),
        "firehose delivery drain",
    )
    .await?;
    let elapsed_sec = t_start.elapsed().as_secs_f64();

    firehose_active.store(false, Ordering::Release);
    let (post_lats, order_lats) = priority_task
        .await
        .map_err(|e| HyperliquidError::transport(format!("Priority task join error: {e}")))?;

    let delivered_count = delivered.load(Ordering::Acquire);
    drop(sub_handles);
    transport.close().await;

    let goodput_frames_per_sec = (total_frames as f64) / elapsed_sec;
    let goodput_mb_per_sec = (total_bytes_sent as f64) / (1024.0 * 1024.0) / elapsed_sec;

    Ok(FirehoseSuiteResult {
        subscriptions: subscriptions_count,
        total_frames,
        expected_deliveries,
        delivered: delivered_count,
        elapsed_sec: round3(elapsed_sec),
        goodput_frames_per_sec: round2(goodput_frames_per_sec),
        goodput_mb_per_sec: round2(goodput_mb_per_sec),
        interleaved_post_count: post_lats.len(),
        interleaved_post_p50_ms: round3(percentile(&post_lats, 0.50)),
        interleaved_post_p99_ms: round3(percentile(&post_lats, 0.99)),
        interleaved_order_count: order_lats.len(),
        interleaved_order_p50_ms: round3(percentile(&order_lats, 0.50)),
        interleaved_order_p99_ms: round3(percentile(&order_lats, 0.99)),
    })
}

// =============================================================================
// Suite 6: Compressed `fastAssetCtxs` Burst to 5 Listeners (Single-Decode Fan-Out)
// =============================================================================

async fn run_fast_asset_ctxs_suite(
    server: &EmbeddedLoopbackServer,
    quick: bool,
) -> Result<FastAssetCtxsSuiteResult> {
    let frames = if quick { 200 } else { 600 };
    let listeners = 5usize;
    let expected_deliveries = (frames * listeners) as u64;

    let snapshot_msg = make_compressed_fast_asset_ctxs_frame(320)?;
    let delta_msg = make_compressed_fast_asset_ctxs_frame(10)?;

    let quota = make_unthrottled_quota()?;
    let transport = Arc::new(WebSocketTransport::new(WebSocketTransportOptions {
        url: Some(server.ws_url.clone()),
        quota: Some(quota),
        ..Default::default()
    })?);
    transport.ready(None).await?;

    let client = SubscriptionClient::new(Arc::clone(&transport) as Arc<dyn SubscriptionTransport>);
    let deliveries = Arc::new(AtomicU64::new(0));
    let settled = Arc::new(AtomicU64::new(0));
    let first_decode_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let frame_timestamps = Arc::new(Mutex::new(Vec::<Instant>::with_capacity(frames + 1)));

    let mut subs = Vec::with_capacity(listeners);
    for _ in 0..listeners {
        let d = Arc::clone(&deliveries);
        let s = Arc::clone(&settled);
        let s_err = Arc::clone(&settled);
        let err_slot = Arc::clone(&first_decode_error);
        let ts = Arc::clone(&frame_timestamps);
        subs.push(
            client
                .fast_asset_ctxs(
                    move |_ev| {
                        let count = d.fetch_add(1, Ordering::AcqRel) + 1;
                        s.fetch_add(1, Ordering::Release);
                        if count % (listeners as u64) == 0 {
                            ts.lock().push(Instant::now());
                        }
                    },
                    SubscribeOptions {
                        on_decode_error: Some(Arc::new(move |err| {
                            let mut guard = err_slot.lock();
                            if guard.is_none() {
                                *guard = Some(err.to_string());
                            }
                            s_err.fetch_add(1, Ordering::Release);
                        })),
                        ..Default::default()
                    },
                )
                .await?,
        );
    }

    let conn = server
        .last_ws_conn()
        .ok_or_else(|| HyperliquidError::transport("Embedded server has no active WS connection"))?;

    let t_start = Instant::now();
    for i in 0..frames {
        let msg = if i % 10 == 0 {
            snapshot_msg.clone()
        } else {
            delta_msg.clone()
        };
        if !conn.send_text(msg).await {
            return Err(HyperliquidError::transport(
                "fastAssetCtxs server WS channel closed unexpectedly",
            ));
        }
        if i % 32 == 31 {
            tokio::task::yield_now().await;
        }
    }

    wait_until_at_least(
        &settled,
        expected_deliveries,
        Duration::from_secs(15),
        "fastAssetCtxs delivery drain",
    )
    .await?;
    let elapsed_ms = t_start.elapsed().as_secs_f64() * 1000.0;
    let total_deliveries = deliveries.load(Ordering::Acquire);
    let maybe_decode_error = first_decode_error.lock().take();
    if let Some(err_msg) = maybe_decode_error {
        drop(subs);
        transport.close().await;
        return Err(HyperliquidError::transport(format!(
            "fastAssetCtxs decode error ({total_deliveries}/{expected_deliveries} delivered): {err_msg}"
        )));
    }

    let per_frame_us: Vec<f64> = {
        let stamps = frame_timestamps.lock();
        stamps
            .windows(2)
            .map(|w| (w[1] - w[0]).as_secs_f64() * 1_000_000.0)
            .collect()
    };

    drop(subs);
    transport.close().await;

    let frames_per_sec = (frames as f64) / (elapsed_ms / 1000.0);
    let avg_us_per_frame = (elapsed_ms * 1000.0) / (frames as f64);
    let p50_us_per_frame = if per_frame_us.is_empty() {
        avg_us_per_frame
    } else {
        percentile(&per_frame_us, 0.50)
    };
    let p95_us_per_frame = if per_frame_us.is_empty() {
        avg_us_per_frame
    } else {
        percentile(&per_frame_us, 0.95)
    };

    Ok(FastAssetCtxsSuiteResult {
        frames,
        listeners,
        expected_deliveries,
        deliveries: total_deliveries,
        elapsed_ms: round3(elapsed_ms),
        frames_per_sec: round2(frames_per_sec),
        p50_us_per_frame: round2(p50_us_per_frame),
        p95_us_per_frame: round2(p95_us_per_frame),
        avg_us_per_frame: round2(avg_us_per_frame),
    })
}

// =============================================================================
// Environment Metadata & Human-Readable Summary Table
// =============================================================================

fn detect_cpu_name() -> String {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("sysctl")
            .args(["-n", "machdep.cpu.brand_string"])
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                if !s.is_empty() {
                    return s;
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(info) = std::fs::read_to_string("/proc/cpuinfo") {
            for line in info.lines() {
                if let Some(rest) = line.strip_prefix("model name") {
                    if let Some((_, val)) = rest.split_once(':') {
                        let s = val.trim();
                        if !s.is_empty() {
                            return s.to_owned();
                        }
                    }
                }
            }
        }
    }
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    format!("{} ({cores} cores)", std::env::consts::ARCH)
}

fn render_summary(report: &LoopbackReport) -> String {
    let mut rows: Vec<[String; 3]> = Vec::new();

    if let Some(ref c) = report.suites.connect {
        rows.push([
            "connect".to_owned(),
            "ws connect (warm p50 / p95 / max)".to_owned(),
            format!(
                "{:.3} / {:.3} / {:.3} ms (cold {:.3} ms, {} rounds)",
                c.connect_p50_ms, c.connect_p95_ms, c.connect_max_ms, c.cold_connect_ms, c.rounds
            ),
        ]);
        rows.push([
            "connect".to_owned(),
            "first l2Book subscribe (p50 / p95 / max)".to_owned(),
            format!(
                "{:.3} / {:.3} / {:.3} ms",
                c.first_sub_p50_ms, c.first_sub_p95_ms, c.first_sub_max_ms
            ),
        ]);
        rows.push([
            "connect".to_owned(),
            "first allMids WS post (p50 / p95 / max)".to_owned(),
            format!(
                "{:.3} / {:.3} / {:.3} ms",
                c.first_post_p50_ms, c.first_post_p95_ms, c.first_post_max_ms
            ),
        ]);
    }

    if let Some(ref h) = report.suites.http {
        rows.push([
            "http".to_owned(),
            format!("sequential allMids ({} reqs)", h.seq_count),
            format!(
                "p50 {:.3} ms | p95 {:.3} ms | p99 {:.3} ms | {:.1} req/s",
                h.seq_p50_ms, h.seq_p95_ms, h.seq_p99_ms, h.seq_req_per_sec
            ),
        ]);
        rows.push([
            "http".to_owned(),
            format!("concurrent allMids ({} reqs)", h.conc_count),
            format!("{:.3} ms | {:.1} req/s", h.conc_elapsed_ms, h.conc_req_per_sec),
        ]);
        if let (Some(sc), Some(ok), Some(r429), Some(ms)) = (
            h.storm_count,
            h.storm_succeeded,
            h.http_429_emitted,
            h.storm_elapsed_ms,
        ) {
            let reuse = h
                .keep_alive_reuse_ratio
                .map(|r| format!(" | keep-alive {r:.1}x"))
                .unwrap_or_default();
            rows.push([
                "http".to_owned(),
                format!("429 retry storm ({sc} reqs)"),
                format!("{ok}/{sc} ok ({r429} 429s) in {ms:.2} ms{reuse}"),
            ]);
        }
    }

    if let Some(ref w) = report.suites.ws_post {
        rows.push([
            "ws_post".to_owned(),
            format!("sequential WS post ({} reqs)", w.seq_count),
            format!(
                "p50 {:.3} ms | p99 {:.3} ms | {:.1} req/s",
                w.p50_ms, w.p99_ms, w.req_per_sec
            ),
        ]);
        rows.push([
            "ws_post".to_owned(),
            format!("{} concurrent WS posts", w.conc_100_count),
            format!(
                "{:.3} ms | {:.1} req/s",
                w.conc_100_elapsed_ms, w.conc_100_req_per_sec
            ),
        ]);
    }

    if let Some(ref e) = report.suites.exchange_http {
        rows.push([
            "exchange_http".to_owned(),
            format!("sequential signed order ({} orders)", e.seq_count),
            format!(
                "p50 {:.3} ms | p95 {:.3} ms | {:.1} orders/s",
                e.seq_p50_ms, e.seq_p95_ms, e.orders_per_sec
            ),
        ]);
        rows.push([
            "exchange_http".to_owned(),
            "50-concurrent signed orders".to_owned(),
            format!(
                "{:.3} ms | {:.1} orders/s",
                e.burst_50_elapsed_ms, e.burst_50_orders_per_sec
            ),
        ]);
        rows.push([
            "exchange_http".to_owned(),
            format!("100-order signed batch ({} iters)", e.batch_100_iterations),
            format!(
                "p50 {:.3} ms | {:.1} orders/s",
                e.batch_100_p50_ms, e.batch_100_orders_per_sec
            ),
        ]);
    }

    if let Some(ref f) = report.suites.firehose {
        rows.push([
            "firehose".to_owned(),
            format!("{} frames across {} subs", f.total_frames, f.subscriptions),
            format!(
                "{:.0} frames/s ({:.2} MB/s) | delivered {}/{}",
                f.goodput_frames_per_sec, f.goodput_mb_per_sec, f.delivered, f.expected_deliveries
            ),
        ]);
        rows.push([
            "firehose".to_owned(),
            "interleaved post / order p50".to_owned(),
            format!(
                "post {:.3} ms (n={}) | order {:.3} ms (n={})",
                f.interleaved_post_p50_ms,
                f.interleaved_post_count,
                f.interleaved_order_p50_ms,
                f.interleaved_order_count
            ),
        ]);
    }

    if let Some(ref fa) = report.suites.fast_asset_ctxs {
        rows.push([
            "fast_asset_ctxs".to_owned(),
            format!("{} frames x {} listeners", fa.frames, fa.listeners),
            format!(
                "{:.0} frames/s | p50 {:.1} us/frame | delivered {}/{}",
                fa.frames_per_sec, fa.p50_us_per_frame, fa.deliveries, fa.expected_deliveries
            ),
        ]);
    }

    let head = ["suite", "metric", "result"];
    let mut widths = [head[0].len(), head[1].len(), head[2].len()];
    for row in &rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.len());
        }
    }

    let mut out = String::new();
    out.push_str("# Rust Tier 2 Loopback Load Report\n\n");
    out.push_str(&format!(
        "{} on {} ({})\n",
        report.meta.runtime, report.meta.cpu, report.meta.os
    ));
    out.push_str(&format!(
        "profile: {} | http={} | ws={}\n\n",
        if report.meta.quick { "quick" } else { "default" },
        report.meta.http_url,
        report.meta.ws_url
    ));
    out.push_str(&format!(
        "{:<w0$}  {:<w1$}  {}\n",
        head[0],
        head[1],
        head[2],
        w0 = widths[0],
        w1 = widths[1]
    ));
    out.push_str(&format!(
        "{}  {}  {}\n",
        "-".repeat(widths[0]),
        "-".repeat(widths[1]),
        "-".repeat(widths[2])
    ));
    for row in &rows {
        out.push_str(&format!(
            "{:<w0$}  {:<w1$}  {}\n",
            row[0],
            row[1],
            row[2],
            w0 = widths[0],
            w1 = widths[1]
        ));
    }
    out
}

// =============================================================================
// Entry Point
// =============================================================================

fn parse_suites(arg: Option<&str>) -> Result<Vec<String>> {
    let Some(csv) = arg else {
        return Ok(ALL_SUITES.iter().map(|s| (*s).to_owned()).collect());
    };
    let mut selected = Vec::new();
    for raw in csv.split(',') {
        let name = raw.trim();
        if name.is_empty() {
            continue;
        }
        if !ALL_SUITES.contains(&name) {
            return Err(HyperliquidError::validation(format!(
                "Unknown suite '{name}'. Valid suites: {}",
                ALL_SUITES.join(", ")
            )));
        }
        if !selected.iter().any(|s| s == name) {
            selected.push(name.to_owned());
        }
    }
    if selected.is_empty() {
        return Err(HyperliquidError::validation(format!(
            "No suites selected. Valid suites: {}",
            ALL_SUITES.join(", ")
        )));
    }
    Ok(selected)
}

async fn run(cli: Cli) -> Result<()> {
    let selected = parse_suites(cli.suite.as_deref())?;
    let needs_embedded = cli.http_url.is_none()
        || cli.ws_url.is_none()
        || selected
            .iter()
            .any(|s| s == "firehose" || s == "fast_asset_ctxs");

    let embedded = if needs_embedded {
        Some(EmbeddedLoopbackServer::start().await?)
    } else {
        None
    };

    let http_url = cli
        .http_url
        .clone()
        .unwrap_or_else(|| embedded.as_ref().expect("embedded server started").http_url.clone());
    let ws_url = cli
        .ws_url
        .clone()
        .unwrap_or_else(|| embedded.as_ref().expect("embedded server started").ws_url.clone());

    let embedded_for_http = if cli.http_url.is_none() {
        embedded.as_ref()
    } else {
        None
    };

    let mut suites = SuitesReport::default();

    for name in &selected {
        match name.as_str() {
            "connect" => {
                suites.connect = Some(run_connect_suite(&ws_url, cli.quick).await?);
            }
            "http" => {
                suites.http = Some(run_http_suite(&http_url, embedded_for_http, cli.quick).await?);
            }
            "ws_post" => {
                suites.ws_post = Some(run_ws_post_suite(&ws_url, cli.quick).await?);
            }
            "exchange_http" => {
                suites.exchange_http = Some(run_exchange_http_suite(&http_url, cli.quick).await?);
            }
            "firehose" => {
                let srv = embedded.as_ref().expect("embedded server started for firehose");
                suites.firehose = Some(run_firehose_suite(srv, cli.quick).await?);
            }
            "fast_asset_ctxs" => {
                let srv = embedded
                    .as_ref()
                    .expect("embedded server started for fast_asset_ctxs");
                suites.fast_asset_ctxs = Some(run_fast_asset_ctxs_suite(srv, cli.quick).await?);
            }
            _ => unreachable!("validated suite names"),
        }
    }

    if let Some(srv) = embedded {
        srv.close().await;
    }

    let report = LoopbackReport {
        schema: 1,
        meta: ReportMeta {
            runtime: format!("Rust {} (tokio + reqwest + tungstenite)", env!("CARGO_PKG_VERSION")),
            cpu: detect_cpu_name(),
            os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
            date: hyperliquid::utils::time::now_rfc3339_millis(),
            quick: cli.quick,
            http_url,
            ws_url,
        },
        suites,
    };

    print!("{}", render_summary(&report));

    if let Some(out_path) = cli.out {
        let path = Path::new(&out_path);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let json_out = format!("{}\n", serde_json::to_string_pretty(&report)?);
        std::fs::write(path, json_out)?;
        println!("\nWrote {out_path}");
    }

    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
