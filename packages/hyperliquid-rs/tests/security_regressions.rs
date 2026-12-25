//! Security regression tests for `bloxwap-hyperliquid`.

use async_trait::async_trait;
use flate2::write::GzEncoder;
use flate2::Compression;
use hyperliquid::api::subscription::client::decompress_raw_deflate_value;
use hyperliquid::errors::{HyperliquidError, Result};
use hyperliquid::signing::{NonceManager, PrivateKeyWallet};
use hyperliquid::transport::base::{
    Endpoint, RequestTransport, SubscribeOptions, Subscription, SubscriptionListener,
    SubscriptionTransport,
};
use hyperliquid::transport::http::{HttpTransport, HttpTransportOptions};
use hyperliquid::transport::multi_ws::{
    MultiWebSocketTransport, MultiWebSocketTransportOptions, MultiWebSocketUpstream,
};
use hyperliquid::transport::runtime::FakeRuntime;
use hyperliquid::transport::websocket::decompress::{
    compress_json_for_test, decompress_json_value, MAX_DECOMPRESSED_BYTES,
};
use hyperliquid::transport::websocket::{
    WebSocketKeepAliveOptions, WebSocketTransport, WebSocketTransportOptions,
};
use hyperliquid::utils::decimal::DecimalParts;
use hyperliquid::utils::format::{format_price, format_size, MarketType};
use hyperliquid::utils::symbol_converter::{RoundPriceOptions, Side, SymbolConverter};
use hyperliquid::{ExchangeClient, ExchangeConfig, ExchangeSigner, Runtime};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::io::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const ANVIL_KEY_0: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

// ---------------------------------------------------------------------------
// 1. DecimalParts UTF-8 soundness (no UB) & scientific-notation DoS cap
// ---------------------------------------------------------------------------

#[test]
fn decimal_parts_never_produces_invalid_utf8_from_public_fields() {
    // Previously triggered UB: 0x7f incremented in-place to invalid UTF-8 byte 0x80.
    let mut del_parts = DecimalParts {
        sign: 1,
        digits: "\x7f6".to_owned(),
        exp: 2,
    };
    del_parts.to_significant_digits_half_even(1);
    assert!(std::str::from_utf8(del_parts.digits.as_bytes()).is_ok());

    // Multi-byte UTF-8 input must neither panic nor corrupt UTF-8.
    let mut utf8_parts = DecimalParts {
        sign: 1,
        digits: "é6".to_owned(),
        exp: 2,
    };
    utf8_parts.to_significant_digits_half_even(1);
    assert!(std::str::from_utf8(utf8_parts.digits.as_bytes()).is_ok());

    // Validating constructor rejects non-ASCII digits and invalid signs.
    assert!(DecimalParts::new(1, "\x7f6".to_owned(), 2).is_err());
    assert!(DecimalParts::new(0, "123".to_owned(), 2).is_err());
    let valid = DecimalParts::new(-1, "12300".to_owned(), 3).unwrap();
    assert_eq!(valid.digits, "123");
    assert_eq!(valid.try_to_fixed().unwrap(), "-123");
}

#[test]
fn scientific_notation_exponent_dos_is_rejected_cleanly() {
    for huge in ["1e5000", "1e500000000", "1e9000000000000000", "-1e2000"] {
        assert!(
            matches!(
                format_price(huge, 0, MarketType::Perp),
                Err(HyperliquidError::Format(_))
            ),
            "expected Format error for format_price({huge})"
        );
        assert!(
            matches!(format_size(huge, 0), Err(HyperliquidError::Format(_))),
            "expected Format error for format_size({huge})"
        );
    }

    // Tiny scientific notation with huge sz_decimals must not allocate thousands of leading zeros.
    assert!(matches!(
        format_size("1e-2000", 5_000),
        Err(HyperliquidError::Format(_))
    ));

    // SymbolConverter tick/round helpers reject extreme exponents cleanly.
    let sc = SymbolConverter::from_raw_metadata(
        &json!({ "universe": [{ "name": "BTC", "szDecimals": 5 }] }),
        &json!({ "tokens": [], "universe": [] }),
        None,
        None,
    )
    .unwrap();
    // Integer tick size is always O(1) "1", while round_price must reject unbounded expansion.
    assert_eq!(sc.get_tick_size("BTC", "1e5000").unwrap().as_deref(), Some("1"));
    assert!(matches!(
        sc.round_price("BTC", Side::Buy, "1e5000", RoundPriceOptions::default()),
        Err(HyperliquidError::Format(_))
    ));
}

// ---------------------------------------------------------------------------
// 2. Decompression bomb caps (both transport::websocket::decompress and subscription client)
// ---------------------------------------------------------------------------

#[test]
fn raw_deflate_bombs_are_rejected_in_both_decompressors() {
    // 17 MiB valid JSON string compresses to ~17 KiB of raw DEFLATE.
    let huge_json = format!("\"{}\"", "A".repeat(MAX_DECOMPRESSED_BYTES + 1024 * 1024));
    let bomb_b64 = compress_json_for_test(&huge_json);
    assert!(bomb_b64.len() < 128 * 1024);

    let err1 = decompress_json_value(&bomb_b64).unwrap_err();
    assert!(
        err1.to_string().contains("safety limit"),
        "unexpected transport decompress error: {err1}"
    );

    let err2 = decompress_raw_deflate_value(&bomb_b64).unwrap_err();
    assert!(
        err2.to_string().contains("safety limit"),
        "unexpected subscription decompress error: {err2}"
    );
}

// ---------------------------------------------------------------------------
// 3. HTTP redirect SSRF disabled & bounded response / gzip bomb protection
// ---------------------------------------------------------------------------

async fn read_http_request(socket: &mut tokio::net::TcpStream) -> Option<String> {
    let mut pending = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = pending.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let n = socket.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        pending.extend_from_slice(&tmp[..n]);
    };
    let header_str = String::from_utf8_lossy(&pending[..header_end]);
    let content_length = header_str
        .lines()
        .find_map(|line| {
            let (name, val) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("content-length") {
                val.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    let total_len = header_end + content_length;
    while pending.len() < total_len {
        let n = socket.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        pending.extend_from_slice(&tmp[..n]);
    }
    Some(String::from_utf8_lossy(&pending[..total_len]).into_owned())
}

async fn spawn_raw_http_server(
    handler: impl Fn(usize, String) -> Vec<u8> + Send + Sync + 'static,
) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let h = Arc::clone(&handler);
            let idx = hits_srv.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let req = read_http_request(&mut socket).await.unwrap_or_default();
                let resp = h(idx, req);
                let _ = socket.write_all(&resp).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    (format!("http://{addr}"), hits)
}

#[tokio::test]
async fn http_transport_blocks_redirects_and_bounds_responses_and_gzip_bombs() {
    // Secondary target that must NEVER be hit via redirect.
    let (target_url, target_hits) = spawn_raw_http_server(|_, _| {
        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"leaked\":1}".to_vec()
    })
    .await;

    let target_for_redirect = target_url.clone();
    let (server_url, _) = spawn_raw_http_server(move |_, req| {
        if req.contains("\"redirectTest\"") {
            return format!(
                "HTTP/1.1 302 Found\r\nLocation: {target_for_redirect}/info\r\nContent-Length: 0\r\n\r\n"
            )
            .into_bytes();
        }
        if req.contains("\"oversizedRaw\"") {
            let body = format!("{{\"data\":\"{}\"}}", "x".repeat(4096));
            return format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            )
            .into_bytes();
        }
        if req.contains("\"gzipBomb\"") {
            let raw = format!("{{\"data\":\"{}\"}}", "z".repeat(128 * 1024));
            let mut enc = GzEncoder::new(Vec::new(), Compression::best());
            enc.write_all(raw.as_bytes()).unwrap();
            let gz = enc.finish().unwrap();
            let mut out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
                gz.len()
            )
            .into_bytes();
            out.extend_from_slice(&gz);
            return out;
        }
        // Oversized 500 error body
        let err_body = "E".repeat(64 * 1024);
        format!(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{}",
            err_body.len(),
            err_body
        )
        .into_bytes()
    })
    .await;

    let transport = HttpTransport::new(HttpTransportOptions {
        api_url: Some(server_url),
        max_response_bytes: 1024,
        ..Default::default()
    })
    .unwrap();

    // 1. 302 redirect is NOT followed and returns 302 error.
    let err = transport
        .request(Endpoint::Info, &json!({ "type": "redirectTest" }), None)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        HyperliquidError::HttpRequest {
            status: Some(302),
            ..
        }
    ));
    assert_eq!(target_hits.load(Ordering::SeqCst), 0);

    // 2. Oversized 2xx JSON body is rejected.
    let err = transport
        .request(Endpoint::Info, &json!({ "type": "oversizedRaw" }), None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("exceeds maximum allowed size"));

    // 3. Transparent gzip bomb expanding beyond max_response_bytes is rejected.
    let err = transport
        .request(Endpoint::Info, &json!({ "type": "gzipBomb" }), None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("exceeds maximum allowed size"));

    // 4. Oversized error body is truncated safely without failing to surface 500.
    let err = transport
        .request(Endpoint::Info, &json!({ "type": "oversizedErr" }), None)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        HyperliquidError::HttpRequest {
            status: Some(500),
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// 4. MultiWebSocketTransport watermark poisoning protection
// ---------------------------------------------------------------------------

struct MockSubUpstream {
    listeners: Mutex<Vec<SubscriptionListener>>,
}

impl MockSubUpstream {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            listeners: Mutex::new(Vec::new()),
        })
    }

    fn listener_count(&self) -> usize {
        self.listeners.lock().len()
    }

    fn emit(&self, val: Value) {
        let ls = self.listeners.lock().clone();
        for l in ls {
            l(val.clone());
        }
    }
}

#[async_trait]
impl SubscriptionTransport for MockSubUpstream {
    fn is_testnet(&self) -> bool {
        false
    }

    async fn subscribe(
        &self,
        _channel: &str,
        _payload: Value,
        listener: SubscriptionListener,
        _options: SubscribeOptions,
    ) -> Result<Subscription> {
        self.listeners.lock().push(listener);
        Ok(Subscription::from_sync(|| {}))
    }
}

#[tokio::test]
async fn multi_ws_rejects_future_and_invalid_watermark_poisoning() {
    let rt = Arc::new(FakeRuntime::default());
    let now = rt.now_ms();
    let healthy = MockSubUpstream::new();
    let malicious = MockSubUpstream::new();

    let multi = MultiWebSocketTransport::new(
        vec![
            MultiWebSocketUpstream::new("healthy", healthy.clone()),
            MultiWebSocketUpstream::new("malicious", malicious.clone()),
        ],
        MultiWebSocketTransportOptions {
            runtime: Some(rt.clone()),
            ..Default::default()
        },
    )
    .unwrap();

    let delivered = Arc::new(Mutex::new(Vec::<Value>::new()));
    let d = Arc::clone(&delivered);
    let sub = multi
        .subscribe(
            "l2Book",
            json!({"type": "l2Book", "coin": "BTC"}),
            Arc::new(move |v| d.lock().push(v)),
            SubscribeOptions::default(),
        )
        .await
        .unwrap();
    for _ in 0..100 {
        if healthy.listener_count() >= 1 && malicious.listener_count() >= 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(healthy.listener_count() >= 1 && malicious.listener_count() >= 1);

    healthy.emit(json!({"coin": "BTC", "time": now}));
    // Malicious upstream tries to poison the shared monotonic watermark with absurd future / invalid timestamps.
    malicious.emit(json!({"coin": "BTC", "time": now + 60_000}));
    malicious.emit(json!({"coin": "BTC", "time": -1}));
    malicious.emit(json!({"coin": "BTC", "time": 123.45}));
    malicious.emit(json!({"coin": "BTC", "time": "999999999999999"}));
    malicious.emit(json!({"coin": "BTC", "time": 9_007_199_254_740_991u64}));

    // Healthy upstream continues delivering normal updates right after!
    healthy.emit(json!({"coin": "BTC", "time": now + 100}));

    let frames = delivered.lock();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["time"], json!(now));
    assert_eq!(frames[1]["time"], json!(now + 100));
    drop(frames);
    sub.unsubscribe().await.unwrap();
}

// ---------------------------------------------------------------------------
// 5. submit_prepared is_testnet parity check
// ---------------------------------------------------------------------------

struct CountingTransport {
    is_testnet: bool,
    calls: AtomicUsize,
}

#[async_trait]
impl RequestTransport for CountingTransport {
    fn is_testnet(&self) -> bool {
        self.is_testnet
    }

    async fn request(
        &self,
        _endpoint: Endpoint,
        _payload: &Value,
        _cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "status": "ok", "response": { "type": "default" } }))
    }
}

#[tokio::test]
async fn submit_prepared_enforces_network_parity() {
    let wallet = Arc::new(PrivateKeyWallet::from_hex(ANVIL_KEY_0).unwrap());
    let mainnet_t = Arc::new(CountingTransport {
        is_testnet: false,
        calls: AtomicUsize::new(0),
    });
    let testnet_t = Arc::new(CountingTransport {
        is_testnet: true,
        calls: AtomicUsize::new(0),
    });

    let mainnet_client = ExchangeClient::new(ExchangeConfig::new(
        mainnet_t.clone(),
        ExchangeSigner::Single(wallet.clone()),
    ))
    .unwrap();
    let testnet_client = ExchangeClient::new(ExchangeConfig::new(
        testnet_t.clone(),
        ExchangeSigner::Single(wallet),
    ))
    .unwrap();

    // Mainnet prepared -> rejected on testnet client without ever touching transport.
    let prepared_main = mainnet_client
        .prepare_request(|c| async move { c.claim_rewards().await })
        .await
        .unwrap();
    let err = testnet_client
        .submit_prepared(&prepared_main, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("network mismatch"));
    assert_eq!(testnet_t.calls.load(Ordering::SeqCst), 0);

    // Testnet prepared -> rejected on mainnet client without ever touching transport.
    let prepared_test = testnet_client
        .prepare_request(|c| async move { c.claim_rewards().await })
        .await
        .unwrap();
    let err = mainnet_client
        .submit_prepared(&prepared_test, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("network mismatch"));
    assert_eq!(mainnet_t.calls.load(Ordering::SeqCst), 0);

    // Same-network submission succeeds.
    mainnet_client
        .submit_prepared(&prepared_main, None)
        .await
        .unwrap();
    assert_eq!(mainnet_t.calls.load(Ordering::SeqCst), 1);
}

// ---------------------------------------------------------------------------
// 6. NonceManager concurrent stale-prune race & count accounting
// ---------------------------------------------------------------------------

#[test]
fn nonce_manager_stays_monotonic_and_never_underflows_under_concurrent_pruning() {
    let rt = Arc::new(FakeRuntime::default());
    let mgr = Arc::new(NonceManager::with_config(4, rt.clone()));

    // First verify deterministic eviction monotonicity across wall-clock regression.
    let n1 = mgr.get_nonce("key_a");
    for i in 0..6 {
        let _ = mgr.get_nonce(&format!("filler_{i}"));
    }
    rt.advance_ms(2_000.0);
    // Triggers stale prune evicting key_a (prune_now = t0 + 2000 > n1 = t0).
    let _ = mgr.get_nonce("trigger");
    assert!(mgr.prune_scans() >= 1);
    // Even if wall clock steps backwards below n1, re-inserting key_a must exceed n1!
    rt.set_wall_ms(n1 as i64 - 500);
    let n2 = mgr.get_nonce("key_a");
    assert!(n2 > n1, "nonce regressed across prune: {n2} <= {n1}");

    // Multi-threaded concurrent churn + pruning stress test.
    let rt_mt = Arc::new(FakeRuntime::default());
    let mgr_mt = Arc::new(NonceManager::with_config(8, rt_mt.clone()));
    let threads = 6usize;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);

    for tid in 0..threads {
        let mgr_c = Arc::clone(&mgr_mt);
        let rt_c = Arc::clone(&rt_mt);
        let bar = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            bar.wait();
            let mut last_for_self = 0u64;
            for step in 0..400usize {
                if tid == 0 && step % 10 == 0 {
                    rt_c.advance_ms(1_500.0);
                }
                let own_key = format!("worker_{tid}");
                let n = mgr_c.get_nonce(&own_key);
                assert!(
                    n > last_for_self,
                    "thread {tid} observed nonce regression: {n} <= {last_for_self}"
                );
                last_for_self = n;
                // Also churn ephemeral keys to constantly trigger pruning.
                let _ = mgr_c.get_nonce(&format!("ephem_{tid}_{}", step % 32));
                // Count must never underflow near usize::MAX.
                assert!(mgr_c.len() < 100_000, "count underflowed: {}", mgr_c.len());
            }
        }));
    }

    for h in handles {
        h.join().unwrap();
    }
    assert!(mgr_mt.prune_scans() > 0);
    assert!(mgr_mt.len() < 100_000);
}

// ---------------------------------------------------------------------------
// 7. WebSocketTransport sink write timeout does not wedge close()/reconnect()
// ---------------------------------------------------------------------------

#[tokio::test]
async fn websocket_transport_does_not_wedge_on_stalled_peer() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // Server accepts WS handshake then stops reading completely (half-open blackhole).
    let server = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let _ws = tokio_tungstenite::accept_async(stream).await;
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });

    let ws = WebSocketTransport::new(WebSocketTransportOptions {
        url: Some(format!("ws://{addr}/ws")),
        timeout_ms: Some(1_000),
        keep_alive: WebSocketKeepAliveOptions {
            interval_ms: 80,
            timeout_ms: 120,
        },
        ..Default::default()
    })
    .unwrap();

    ws.ready(None).await.unwrap();
    // close() must finish quickly even while keep-alive/sink writes are active against a blackholed peer.
    tokio::time::timeout(Duration::from_secs(2), ws.close())
        .await
        .expect("WebSocketTransport::close wedged on stalled peer");

    server.abort();
}

// ---------------------------------------------------------------------------
// 8. Fuzz regressions: SymbolConverter/DecimalParts/time/FakeRuntime/format overflow safety
// ---------------------------------------------------------------------------

#[test]
fn symbol_converter_skips_overflowing_spot_and_outcome_asset_ids_without_panicking() {
    let empty_meta = json!({ "universe": [] });
    let empty_spot = json!({ "tokens": [], "universe": [] });

    let spot = json!({
        "tokens": [
            { "index": 0, "name": "USDC", "szDecimals": 2 },
            { "index": 1, "name": "HYPE", "szDecimals": 2 }
        ],
        "universe": [
            { "index": u64::MAX, "name": "@overflow", "tokens": [1, 0] },
            { "index": 1, "name": "@1", "tokens": [1, 0] }
        ]
    });
    let sc_spot = SymbolConverter::from_raw_metadata(&empty_meta, &spot, None, None).unwrap();
    assert_eq!(sc_spot.get_asset_id("HYPE/USDC"), Some(10_001));

    let outcome = json!({
        "outcomes": [
            {
                "outcome": u64::MAX / 10,
                "name": "OverflowAdd",
                "description": "plain",
                "sideSpecs": [{ "name": "Yes" }]
            },
            {
                "outcome": u64::MAX,
                "name": "OverflowMul",
                "description": "plain",
                "sideSpecs": [{ "name": "Yes" }]
            },
            {
                "outcome": 42,
                "name": "Valid",
                "description": "plain",
                "sideSpecs": [{ "name": "Yes" }]
            }
        ],
        "questions": []
    });
    let sc_out =
        SymbolConverter::from_raw_metadata(&empty_meta, &empty_spot, Some(&outcome), None).unwrap();
    assert_eq!(sc_out.get_asset_id("overflowadd-yes"), None);
    assert_eq!(sc_out.get_asset_id("overflowmul-yes"), None);
    assert_eq!(sc_out.get_asset_id("valid-yes"), Some(100_000_420));
}

#[test]
fn decimal_parts_half_even_rounding_saturates_extreme_exponents_without_panicking() {
    let mut d1 = DecimalParts::new(1, "6".to_owned(), i64::MAX).unwrap();
    d1.to_decimal_places_half_even(-i64::MAX);
    assert!(matches!(d1.try_to_fixed(), Err(HyperliquidError::Format(_))));

    let mut d2 = DecimalParts::new(1, "99".to_owned(), i64::MAX).unwrap();
    d2.to_significant_digits_half_even(1);
    assert!(matches!(d2.try_to_fixed(), Err(HyperliquidError::Format(_))));

    let mut d3 = DecimalParts::new(1, "6".to_owned(), i64::MAX).unwrap();
    d3.to_significant_digits_half_even(0);
    assert!(matches!(d3.try_to_fixed(), Err(HyperliquidError::Format(_))));

    // Plain integer fast path enforces MAX_FIXED_EXPONENT identically to the slow path.
    let huge_int = format!("1{}", "0".repeat(1_500));
    assert!(matches!(
        format_price(&huge_int, 0, MarketType::Perp),
        Err(HyperliquidError::Format(_))
    ));
    assert!(matches!(
        format_size(&huge_int, 0),
        Err(HyperliquidError::Format(_))
    ));
}

#[test]
fn time_calendar_helpers_and_fake_runtime_do_not_overflow_at_i64_extremes() {
    use hyperliquid::utils::time::{civil_from_days, days_from_civil, weekday_from_days};

    assert_eq!(days_from_civil(i64::MIN, 1, 1), None);
    assert_eq!(days_from_civil(i64::MAX, 12, 31), None);

    let (max_y, max_m, max_d) = civil_from_days(i64::MAX);
    assert!(max_y > 0 && (1..=12).contains(&max_m) && (1..=31).contains(&max_d));
    assert_eq!(days_from_civil(max_y, max_m, max_d), Some(i64::MAX));

    let (min_y, min_m, min_d) = civil_from_days(i64::MIN);
    assert!(min_y < 0 && (1..=12).contains(&min_m) && (1..=31).contains(&min_d));
    assert_eq!(days_from_civil(min_y, min_m, min_d), Some(i64::MIN));

    assert!(weekday_from_days(i64::MAX) < 7);
    assert!(weekday_from_days(i64::MIN) < 7);

    let rt = FakeRuntime::new(i64::MAX);
    rt.advance_ms(100.0);
    assert_eq!(rt.now_ms(), i64::MAX);
    rt.advance_ms(f64::NAN);
    assert!(rt.monotonic_ms().is_finite());
}

#[test]
fn decimal_utf8_boundaries_exact_decimal_non_finite_and_symbol_sz_decimals_overflow() {
    use hyperliquid::utils::format::exact_decimal_parts;

    // Multi-byte UTF-8 in public DecimalParts.digits must never panic on truncate or slice.
    let mut d1 = DecimalParts {
        sign: 1,
        digits: "é6".to_owned(),
        exp: 1,
    };
    d1.to_decimal_places(0);
    assert!(std::str::from_utf8(d1.digits.as_bytes()).is_ok());

    let mut d2 = DecimalParts {
        sign: 1,
        digits: "é6".to_owned(),
        exp: 1,
    };
    d2.to_significant_digits(1);
    assert!(std::str::from_utf8(d2.digits.as_bytes()).is_ok());

    let d3 = DecimalParts {
        sign: 1,
        digits: "é6".to_owned(),
        exp: 1,
    };
    assert!(matches!(d3.try_to_fixed(), Err(HyperliquidError::Format(_))));

    // exact_decimal_parts guards NaN / Infinity cleanly.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let parts = exact_decimal_parts(bad);
        assert!(parts.digits.is_empty());
        assert_eq!(parts.exp, 0);
    }

    // SymbolConverter skips szDecimals > u32::MAX instead of truncating to 0.
    let meta = json!({
        "universe": [
            { "name": "WRAP", "szDecimals": (u32::MAX as u64) + 1 },
            { "name": "BTC", "szDecimals": 5 }
        ]
    });
    let spot = json!({
        "tokens": [
            { "index": 0, "name": "BAD", "szDecimals": (u32::MAX as u64) + 1 },
            { "index": 1, "name": "USDC", "szDecimals": 8 }
        ],
        "universe": [{ "index": 0, "name": "@0", "tokens": [0, 1] }]
    });
    let sc = SymbolConverter::from_raw_metadata(&meta, &spot, None, None).unwrap();
    assert_eq!(sc.get_asset_id("WRAP"), None);
    assert_eq!(sc.get_asset_id("BTC"), Some(1));
    assert_eq!(sc.get_asset_id("BAD/USDC"), None);
}

#[test]
fn msgpack_depth_limit_nonce_i64_max_and_routing_deep_trees_do_not_panic() {
    use hyperliquid::signing::msgpack::encode_l1_to_vec;
    use hyperliquid::signing::user_signed::hyperliquid_sign_domain_separator;
    use hyperliquid::transport::websocket::routing::{
        is_subset, normalize_value, normalized_equals, specificity,
    };

    // Deeply nested JSON returns Err instead of overflowing the stack.
    let mut deep = json!(1);
    for _ in 0..300 {
        deep = json!({ "a": deep });
    }
    assert!(matches!(
        encode_l1_to_vec(&deep),
        Err(HyperliquidError::Validation(_))
    ));

    // Routing helpers handle deep JSON trees without stack overflow.
    assert_eq!(specificity(&deep), 1);
    assert!(normalized_equals(&deep, &deep));
    assert!(is_subset(&deep, &deep));
    let _ = normalize_value(&deep);

    // NonceManager at i64::MAX saturates safely without debug-mode overflow panic.
    let rt = Arc::new(FakeRuntime::new(i64::MAX));
    let nm = NonceManager::with_config(64, rt);
    let n1 = nm.get_nonce("k");
    let n2 = nm.get_nonce("k");
    assert_eq!(n1, i64::MAX as u64);
    assert_eq!(n2, i64::MAX as u64);

    // Domain separator cache remains bounded under high chain_id cardinality.
    for cid in 1..400u64 {
        let sep = hyperliquid_sign_domain_separator(cid);
        assert_ne!(sep, [0u8; 32]);
    }
}

#[tokio::test]
async fn transport_option_validation_extreme_timeouts_and_reader_clock_bounds() {
    use hyperliquid::core::book::{snapshot, CoreBook, CoreLevel};
    use hyperliquid::core::reader::{BookReadOptions, CoreReader, CoreReaderOptions};
    use hyperliquid::transport::hedged::{HedgedTransport, HedgedTransportOptions, HedgedUpstream};
    use hyperliquid::transport::info_cache::{InfoCacheOptions, InfoCacheTransport};

    struct DummyReq;
    #[async_trait]
    impl RequestTransport for DummyReq {
        fn is_testnet(&self) -> bool {
            true
        }
        async fn request(
            &self,
            _: Endpoint,
            _: &Value,
            _: Option<CancellationToken>,
        ) -> Result<Value> {
            Ok(json!({ "ok": true }))
        }
    }

    struct DummySub;
    #[async_trait]
    impl SubscriptionTransport for DummySub {
        fn is_testnet(&self) -> bool {
            true
        }
        async fn subscribe(
            &self,
            _: &str,
            _: Value,
            _: SubscriptionListener,
            _: SubscribeOptions,
        ) -> Result<Subscription> {
            Ok(Subscription::new(
                Box::new(|| Box::pin(async { Ok(()) })),
                CancellationToken::new(),
                Arc::new(Mutex::new(None)),
            ))
        }
    }

    // HedgedTransport rejects invalid numeric options instead of poisoning EWMA with NaN.
    for opts in [
        HedgedTransportOptions {
            ewma_alpha: f64::NAN,
            ..Default::default()
        },
        HedgedTransportOptions {
            ewma_alpha: 0.0,
            ..Default::default()
        },
        HedgedTransportOptions {
            hedge_factor: f64::INFINITY,
            ..Default::default()
        },
        HedgedTransportOptions {
            failure_threshold: 0,
            ..Default::default()
        },
        HedgedTransportOptions {
            min_hedge_delay_ms: 500,
            max_hedge_delay_ms: 100,
            ..Default::default()
        },
    ] {
        assert!(HedgedTransport::new(
            vec![HedgedUpstream {
                name: "a".into(),
                transport: Arc::new(DummyReq),
                endpoints: None,
                info_types: None,
            }],
            opts,
        )
        .is_err());
    }

    // MultiWebSocketTransport rejects absurd dedup_cache_size instead of OOM-aborting.
    assert!(MultiWebSocketTransport::new(
        vec![MultiWebSocketUpstream {
            name: "a".into(),
            transport: Arc::new(DummySub),
        }],
        MultiWebSocketTransportOptions {
            dedup_cache_size: usize::MAX,
            ..Default::default()
        },
    )
    .is_err());

    // InfoCacheTransport handles deeply nested keys iteratively without stack overflow.
    let cache = InfoCacheTransport::new(Arc::new(DummyReq), InfoCacheOptions::default()).unwrap();
    let mut deep = json!({ "type": "allMids" });
    for _ in 0..300 {
        deep = json!({ "nested": deep, "type": "allMids" });
    }
    assert!(cache.request(Endpoint::Info, &deep, None).await.is_ok());

    // HttpTransport with u64::MAX timeout_ms never panics on Instant + Duration.
    let http = HttpTransport::new(HttpTransportOptions {
        is_testnet: Some(true),
        timeout_ms: Some(u64::MAX),
        api_url: Some("http://127.0.0.1:1".into()),
        ..Default::default()
    })
    .unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(http
        .request(Endpoint::Info, &json!({ "type": "allMids" }), Some(cancel))
        .await
        .is_err());

    // CoreReader does not overflow i64 at i64::MAX / i64::MIN or u64::MAX reconcile/max_age.
    for now in [i64::MAX, i64::MIN] {
        let mut opts = CoreReaderOptions::new(Arc::new(DummySub));
        opts.markets = vec!["BTC".into()];
        opts.runtime = Some(Arc::new(FakeRuntime::new(now)));
        opts.reconcile_ms = u64::MAX;
        let reader = CoreReader::create(opts).await.unwrap();
        let book = snapshot(CoreBook {
            coin: "BTC".into(),
            time: 1000,
            levels: [
                vec![CoreLevel {
                    px: "100".into(),
                    sz: "1".into(),
                    n: Some(1),
                }],
                vec![CoreLevel {
                    px: "101".into(),
                    sz: "1".into(),
                    n: Some(1),
                }],
            ],
        })
        .unwrap();
        let _ = reader.ingest_book("s", book);
        let cancel = CancellationToken::new();
        cancel.cancel();
        let _ = reader
            .book_fresh(
                "BTC",
                BookReadOptions {
                    max_age_ms: Some(u64::MAX),
                    after_time: None,
                    timeout_ms: u64::MAX,
                    cancel: Some(cancel),
                },
            )
            .await;
        reader.close().await;
    }
}
