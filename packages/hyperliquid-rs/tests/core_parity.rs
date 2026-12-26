//! Full parity test suite for the HyperCore live read engine (`src/core/*`),
//! mirroring `packages/hyperliquid/tests/core/reader.test.ts` and `transport.test.ts`
//! plus byte-exact binary relay codec verification and edge-case coverage.

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use bytes::Bytes;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use futures_util::{stream, StreamExt};
use hyperliquid::api::subscription::{L2Diff, L2LevelUpdate};
use hyperliquid::core::book::SCALE;
use hyperliquid::core::relay::CONTENT_TYPE;
use hyperliquid::core::{
    apply_l2_diff, decode_regional_stream, decode_relay_frame, encode_relay_frame, format_units,
    project, snapshot, units, BookReadOptions, CoreBook, CoreLevel, CoreReader, CoreReaderOptions,
    CoreSource, EventRace, FreshInfoOptions, FreshInfoTransport, GossipPriorityMonitor,
    HyperCoreNodeOptions, HyperCoreNodeTransport, NodeBookFeed, NodeBookFrame, PendingLevel,
    ReadProvider, RegionalBookRelay, Samples, SpeculativeBooks, StartupMode,
    NODE_SUPPORTED_INFO_TYPES,
};
use hyperliquid::errors::{HyperliquidError, Result};
use hyperliquid::transport::{
    Endpoint, FakeRuntime, RequestTransport, Runtime, SubscribeOptions, Subscription,
    SubscriptionListener, SubscriptionTransport, WebSocketConnectionState,
};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

const USER: &str = "0x1111111111111111111111111111111111111111";

/// Advances virtual time in 1ms steps (under `start_paused = true`) until `cond()` becomes true,
/// draining every ready spawned task on each step without real-time sleep races.
async fn wait_until<F>(max_ms: u64, mut cond: F)
where
    F: FnMut() -> bool,
{
    for _ in 0..max_ms {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(cond(), "condition not satisfied within {max_ms}ms");
}

// =============================================================================
// Shared Test Helpers & Mock Transports
// =============================================================================

fn zip_json(v: &Value) -> String {
    let bytes = serde_json::to_vec(v).expect("serialize");
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&bytes).expect("compress");
    BASE64_STANDARD.encode(enc.finish().expect("finish"))
}

fn lvl(px: &str, sz: &str, n: Option<u32>) -> CoreLevel {
    CoreLevel {
        px: px.to_owned(),
        sz: sz.to_owned(),
        n,
    }
}

fn sample_book(time: u64, bid0: &str) -> CoreBook {
    CoreBook {
        coin: "BTC".to_owned(),
        time,
        levels: [
            vec![
                lvl(bid0, "2", Some(1)),
                lvl("99", "2", Some(1)),
                lvl("98", "2", Some(1)),
            ],
            vec![lvl("102", "2", Some(1))],
        ],
    }
}

fn relay_book(time: u64, sz: &str) -> CoreBook {
    CoreBook {
        coin: "BTC".to_owned(),
        time,
        levels: [
            vec![lvl("101", sz, Some(2))],
            vec![lvl("102", "0.001", Some(1))],
        ],
    }
}

fn sample_diff(t: u64) -> L2Diff {
    L2Diff {
        c: "BTC".to_owned(),
        t,
        r: [vec![0, 2], vec![]],
        l: [
            vec![
                L2LevelUpdate {
                    p: "99.0".to_owned(),
                    s: "1.2".to_owned(),
                },
                L2LevelUpdate {
                    p: "100.01".to_owned(),
                    s: "2.2".to_owned(),
                },
            ],
            vec![],
        ],
        s: None,
    }
}

type MockRequestFn = Arc<
    dyn Fn(&Value, Option<CancellationToken>) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send>>
        + Send
        + Sync,
>;

struct MockRequestTransport {
    testnet: bool,
    handler: MockRequestFn,
}

impl MockRequestTransport {
    fn sync<F>(handler: F) -> Arc<Self>
    where
        F: Fn(&Value) -> Result<Value> + Send + Sync + 'static,
    {
        Self::sync_net(false, handler)
    }

    fn sync_net<F>(testnet: bool, handler: F) -> Arc<Self>
    where
        F: Fn(&Value) -> Result<Value> + Send + Sync + 'static,
    {
        let h = Arc::new(handler);
        Arc::new(Self {
            testnet,
            handler: Arc::new(move |payload, _cancel| {
                let res = h(payload);
                Box::pin(async move { res })
            }),
        })
    }

    fn async_fn<F, Fut>(testnet: bool, handler: F) -> Arc<Self>
    where
        F: Fn(Value, Option<CancellationToken>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Value>> + Send + 'static,
    {
        let h = Arc::new(handler);
        Arc::new(Self {
            testnet,
            handler: Arc::new(move |payload, cancel| Box::pin(h(payload.clone(), cancel))),
        })
    }
}

#[async_trait]
impl RequestTransport for MockRequestTransport {
    fn is_testnet(&self) -> bool {
        self.testnet
    }

    async fn request(
        &self,
        _endpoint: Endpoint,
        payload: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        (self.handler)(payload, cancel).await
    }
}

struct MockSubTransport {
    testnet: bool,
    state_tx: broadcast::Sender<WebSocketConnectionState>,
    next_id: AtomicUsize,
    slots: Arc<Mutex<HashMap<String, Vec<(usize, SubscriptionListener)>>>>,
}

impl MockSubTransport {
    fn new() -> Arc<Self> {
        Self::with_network(false)
    }

    fn with_network(testnet: bool) -> Arc<Self> {
        let (state_tx, _) = broadcast::channel(32);
        Arc::new(Self {
            testnet,
            state_tx,
            next_id: AtomicUsize::new(1),
            slots: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    fn subscribe_state(&self) -> broadcast::Receiver<WebSocketConnectionState> {
        self.state_tx.subscribe()
    }

    fn set_state(&self, state: WebSocketConnectionState) {
        let _ = self.state_tx.send(state);
    }

    fn send(&self, channel: &str, detail: Value) {
        let listeners: Vec<SubscriptionListener> = {
            let map = self.slots.lock();
            map.get(channel)
                .map(|v| v.iter().map(|(_, l)| Arc::clone(l)).collect())
                .unwrap_or_default()
        };
        for l in listeners {
            l(detail.clone());
        }
    }

    fn count(&self) -> usize {
        self.slots.lock().values().map(Vec::len).sum()
    }
}

#[async_trait]
impl SubscriptionTransport for MockSubTransport {
    fn is_testnet(&self) -> bool {
        self.testnet
    }

    async fn subscribe(
        &self,
        channel: &str,
        _payload: Value,
        listener: SubscriptionListener,
        _options: SubscribeOptions,
    ) -> Result<Subscription> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let ch = channel.to_owned();
        self.slots
            .lock()
            .entry(ch.clone())
            .or_default()
            .push((id, listener));

        let slots = Arc::clone(&self.slots);
        Ok(Subscription::from_sync(move || {
            let mut map = slots.lock();
            if let Some(vec) = map.get_mut(&ch) {
                vec.retain(|(eid, _)| *eid != id);
            }
        }))
    }
}

// =============================================================================
// 1. CoreBook: units, format_units, snapshot, apply_l2_diff, project
// =============================================================================

#[test]
fn book_units_and_format_units_exact_8_decimals() {
    assert_eq!(SCALE, 100_000_000);
    assert_eq!(units("0").unwrap(), 0);
    assert_eq!(units("0.00000000").unwrap(), 0);
    assert_eq!(units("0.00000001").unwrap(), 1);
    assert_eq!(units("1").unwrap(), 100_000_000);
    assert_eq!(units("99.0").unwrap(), units("99").unwrap());
    assert_eq!(units("100.01").unwrap(), 10_001_000_000);
    assert_eq!(units("123456789012.12345678").unwrap(), 12_345_678_901_212_345_678);

    // Invalid spellings rejected.
    for bad in [
        "",
        ".5",
        "1.",
        "-1",
        "1.123456789",
        "1.2.3",
        "1e5",
        " 100",
        "100 ",
        "abc",
        "123456789012345678901234567890123", // 33 digits
    ] {
        assert!(units(bad).is_err(), "expected error for '{bad}'");
    }

    assert_eq!(format_units(0), "0");
    assert_eq!(format_units(1), "0.00000001");
    assert_eq!(format_units(10), "0.0000001");
    assert_eq!(format_units(100_000_000), "1");
    assert_eq!(format_units(210_000_000), "2.1");
    assert_eq!(format_units(12_000_001), "0.12000001");
    assert_eq!(format_units(10_000_000_000), "100");
}

#[test]
fn book_snapshot_validation_diff_and_projection() {
    let base = snapshot(sample_book(100, "100")).unwrap();
    let next = apply_l2_diff(&base, &sample_diff(200)).unwrap();

    // Positional removals [0, 2] drop 100 and 98; 99 replaced by 99.0 (exact decimal match) without `n`; 100.01 added.
    assert_eq!(
        next.levels[0],
        vec![lvl("100.01", "2.2", None), lvl("99.0", "1.2", None)]
    );
    // Unchanged ask retains original order count `n = Some(1)`.
    assert_eq!(next.levels[1][0].n, Some(1));
    // Original book is untouched.
    assert_eq!(base.levels[0].len(), 3);

    // Non-advancing timestamp rejected.
    assert!(apply_l2_diff(&base, &sample_diff(100)).is_err());
    // Out-of-bounds removal index rejected.
    let mut bad_idx = sample_diff(200);
    bad_idx.r = [vec![6], vec![]];
    assert!(apply_l2_diff(&base, &bad_idx).is_err());
    // Crossed book rejected.
    let mut crossed = sample_diff(200);
    crossed.l = [
        vec![L2LevelUpdate {
            p: "105".to_owned(),
            s: "2".to_owned(),
        }],
        vec![],
    ];
    assert!(apply_l2_diff(&base, &crossed).is_err());
    // Wrong coin rejected.
    let mut wrong_coin = sample_diff(200);
    wrong_coin.c = "ETH".to_owned();
    assert!(apply_l2_diff(&base, &wrong_coin).is_err());

    // Snapshot invariants: >20 levels, zero order count, wrong ordering, crossed, zero px/sz.
    let too_deep = CoreBook {
        coin: "BTC".to_owned(),
        time: 1,
        levels: [
            (0..21)
                .map(|i| lvl(&(100 - i).to_string(), "1", Some(1)))
                .collect(),
            vec![],
        ],
    };
    assert!(snapshot(too_deep).is_err());

    let zero_n = CoreBook {
        coin: "BTC".to_owned(),
        time: 1,
        levels: [vec![lvl("100", "1", Some(0))], vec![]],
    };
    assert!(snapshot(zero_n).unwrap_err().to_string().contains("count"));

    let bad_order = CoreBook {
        coin: "BTC".to_owned(),
        time: 1,
        levels: [vec![lvl("99", "1", Some(1)), lvl("100", "1", Some(1))], vec![]],
    };
    assert!(snapshot(bad_order).unwrap_err().to_string().contains("order"));

    let crossed_snap = CoreBook {
        coin: "BTC".to_owned(),
        time: 1,
        levels: [vec![lvl("102", "1", Some(1))], vec![lvl("102", "1", Some(1))]],
    };
    assert!(snapshot(crossed_snap).unwrap_err().to_string().contains("Crossed"));

    // Project: adds size, subtracts to zero (deletes), rejects negative ("Insufficient visible size"), truncates to 20.
    let projected = project(
        &base,
        &[
            PendingLevel {
                coin: "BTC".to_owned(),
                side: "B".to_owned(),
                px: "100".to_owned(),
                size_delta: "0.125".to_owned(),
            },
            PendingLevel {
                coin: "BTC".to_owned(),
                side: "B".to_owned(),
                px: "99".to_owned(),
                size_delta: "-2".to_owned(),
            },
        ],
    )
    .unwrap();
    assert_eq!(projected.levels[0].len(), 2);
    assert_eq!(projected.levels[0][0], lvl("100", "2.125", None));
    assert_eq!(projected.levels[0][1], lvl("98", "2", Some(1)));

    let neg = project(
        &base,
        &[PendingLevel {
            coin: "BTC".to_owned(),
            side: "B".to_owned(),
            px: "100".to_owned(),
            size_delta: "-2.00000001".to_owned(),
        }],
    );
    assert!(neg
        .unwrap_err()
        .to_string()
        .contains("Insufficient visible size"));

    // Projection truncates >20 levels to top 20.
    let many_changes: Vec<PendingLevel> = (1..=25)
        .map(|i| PendingLevel {
            coin: "BTC".to_owned(),
            side: "B".to_owned(),
            px: format!("{}", 50 + i),
            size_delta: "1".to_owned(),
        })
        .collect();
    let truncated = project(&base, &many_changes).unwrap();
    assert_eq!(truncated.levels[0].len(), 20);
    assert_eq!(truncated.levels[0][0].px, "100");
}

// =============================================================================
// 2. Metrics: Samples, EventRace, GossipPriorityMonitor
// =============================================================================

#[tokio::test]
async fn metrics_samples_event_race_and_gossip_priority_monitor() {
    // Samples ring buffer (256 slots) + nearest-rank percentiles.
    let mut s = Samples::new();
    assert_eq!(s.summary().count, 0);
    assert_eq!(s.summary().p50, None);
    for i in 1..=300 {
        s.add(i as f64);
    }
    let sum = s.summary();
    assert_eq!(sum.count, 300);
    // Ring holds values 45..=300 (256 values); p50 index = ceil(0.5*256)-1 = 127 => 45+127 = 172.
    assert_eq!(sum.p50, Some(172.0));
    assert_eq!(sum.p95, Some(288.0));
    assert_eq!(sum.p99, Some(298.0));

    // EventRace: monotonic timing, duplicate ignore, wall-clock age.
    let rt = Arc::new(FakeRuntime::new(105));
    rt.advance_ms(5.0); // elapsed = 5, wall = 110
    rt.set_wall_ms(105);
    let race = EventRace::new(Some(rt.clone()));
    race.record("A", "event1", Some(100));
    rt.advance_ms(12.0); // elapsed = 17, wall = 117
    race.record("A", "event1", Some(100)); // duplicate ignored
    race.record("B", "event1", Some(100));
    let stats = race.stats();
    assert_eq!(stats.len(), 2);
    assert_eq!(stats[0].source, "A");
    assert_eq!(stats[0].wins, 1);
    assert_eq!(stats[0].behind_first_ms.count, 1);
    assert_eq!(stats[0].behind_first_ms.p50, Some(0.0));
    assert_eq!(stats[0].age_ms.p50, Some(5.0));
    assert_eq!(stats[1].source, "B");
    assert_eq!(stats[1].wins, 0);
    assert_eq!(stats[1].behind_first_ms.p50, Some(12.0));

    // GossipPriorityMonitor: baseline vs priority slot median savings.
    let winners = Arc::new(Mutex::new(vec![Value::Null]));
    let w_clone = Arc::clone(&winners);
    let transport = MockRequestTransport::sync(move |payload| {
        assert_eq!(payload["type"], "gossipPriorityAuctionStatus");
        Ok(json!([
            w_clone.lock().clone(),
            [{ "startTimeSeconds": 1, "durationSeconds": 180, "startGas": "10", "currentGas": "12", "endGas": null }]
        ]))
    });
    let monitor = GossipPriorityMonitor::new(transport, "192.0.2.1");
    monitor.refresh(None).await.unwrap();
    monitor.record(1500, Some(1550)); // baseline (slot None): age = 50

    *winners.lock() = vec![json!("192.0.2.1")];
    monitor.refresh(None).await.unwrap();
    monitor.record(1700, Some(1730)); // slot Some(0): age = 30
    monitor.record(300_000, Some(300_001)); // outside epoch -> ignored

    let gs = monitor.stats();
    assert!(gs.auctions.is_some());
    assert_eq!(gs.windows.len(), 2);
    assert_eq!(gs.windows[0].slot, None);
    assert_eq!(gs.windows[0].age_ms.p50, Some(50.0));
    assert_eq!(gs.windows[1].slot, Some(0));
    assert_eq!(gs.windows[1].age_ms.count, 1);
    assert_eq!(gs.windows[1].median_savings_ms, Some(20.0));
}

// =============================================================================
// 3. Routing: FreshInfoTransport
// =============================================================================

#[tokio::test(start_paused = true)]
async fn fresh_info_transport_ranking_watermarks_failover_probing_and_abort() {
    let query = json!({ "type": "l2Book", "coin": "BTC" });

    // 3a. Racing compares exchange time, per-market age, and monotonic watermarks.
    let rt = Arc::new(FakeRuntime::new(1000));
    let newest_time = Arc::new(Mutex::new(995u64));
    let nt = Arc::clone(&newest_time);
    let transport = FreshInfoTransport::new(
        vec![
            ReadProvider::new(
                "older",
                MockRequestTransport::sync(|_| Ok(serde_json::to_value(relay_book(900, "1")).unwrap())),
            ),
            ReadProvider::new(
                "newer",
                MockRequestTransport::sync(move |_| {
                    let t = *nt.lock();
                    Ok(serde_json::to_value(relay_book(t, "1")).unwrap())
                }),
            ),
        ],
        FreshInfoOptions {
            hedge_delay_ms: 0,
            selection_window_ms: 30,
            max_age_ms: 200,
            runtime: Some(rt.clone()),
            ..Default::default()
        },
    )
    .unwrap();

    let first = transport.request(Endpoint::Info, &query, None).await.unwrap();
    assert_eq!(first["time"], 995);
    let newer_stat = transport
        .stats()
        .into_iter()
        .find(|s| s.source == "newer")
        .unwrap();
    assert_eq!(newer_stat.age_ms.p50, Some(5.0));

    // Monotonic watermark rejects older timestamp 990.
    *newest_time.lock() = 990;
    let err = transport
        .request(Endpoint::Info, &query, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("timestamp"));
    assert!(transport.stats().iter().all(|s| s.stale > 0));

    // Unversioned info read ("meta") succeeds and tracks separate route.
    let meta = transport
        .request(Endpoint::Info, &json!({ "type": "meta" }), None)
        .await
        .unwrap();
    assert_eq!(meta["time"], 900);
    assert_eq!(transport.stats().len(), 4);

    // 3b. Stale or incapable providers fail over; mixed/duplicate/empty providers fail closed.
    let failover = FreshInfoTransport::new(
        vec![
            ReadProvider::new(
                "old",
                MockRequestTransport::sync(|_| Ok(serde_json::to_value(relay_book(850, "1")).unwrap())),
            ),
            ReadProvider::new(
                "filtered",
                MockRequestTransport::sync(|_| Err(HyperliquidError::transport("wrong endpoint"))),
            )
            .with_info_types(["meta"]),
            ReadProvider::new(
                "fresh",
                MockRequestTransport::sync(|_| Ok(serde_json::to_value(relay_book(995, "1")).unwrap())),
            ),
        ],
        FreshInfoOptions {
            max_age_ms: 20,
            runtime: Some(rt.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let res = failover.request(Endpoint::Info, &query, None).await.unwrap();
    assert_eq!(res["time"], 995);
    assert_eq!(failover.stats()[0].stale, 1);

    assert!(FreshInfoTransport::new(vec![], FreshInfoOptions::default()).is_err());
    assert!(FreshInfoTransport::new(
        vec![
            ReadProvider::new("dup", MockRequestTransport::sync(|_| Ok(json!(0)))),
            ReadProvider::new("dup", MockRequestTransport::sync(|_| Ok(json!(0)))),
        ],
        FreshInfoOptions::default()
    )
    .is_err());
    assert!(FreshInfoTransport::new(
        vec![
            ReadProvider::new("a", MockRequestTransport::sync_net(false, |_| Ok(json!(0)))),
            ReadProvider::new("b", MockRequestTransport::sync_net(true, |_| Ok(json!(0)))),
        ],
        FreshInfoOptions::default()
    )
    .is_err());

    // 3c. Bounded sampling promotes a fresher source; aborted & timed-out requests cancel arms.
    let sampled = Arc::new(AtomicUsize::new(0));
    let sampled_c = Arc::clone(&sampled);
    let probing = FreshInfoTransport::new(
        vec![
            ReadProvider::new(
                "first",
                MockRequestTransport::sync(|_| Ok(serde_json::to_value(relay_book(900, "1")).unwrap())),
            ),
            ReadProvider::new(
                "sample",
                MockRequestTransport::sync(move |_| {
                    sampled_c.fetch_add(1, Ordering::SeqCst);
                    Ok(serde_json::to_value(relay_book(990, "1")).unwrap())
                }),
            ),
        ],
        FreshInfoOptions {
            probe_every: 1,
            runtime: Some(rt.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let _ = probing.request(Endpoint::Info, &query, None).await.unwrap();
    assert_eq!(sampled.load(Ordering::SeqCst), 1);
    let second = probing.request(Endpoint::Info, &query, None).await.unwrap();
    assert_eq!(second["time"], 990);
    assert_eq!(probing.stats()[1].wins, 1);

    // Abort and timeout cancel hung arms.
    let canceled = Arc::new(AtomicUsize::new(0));
    let canceled_c = Arc::clone(&canceled);
    let (entered_tx, mut entered_rx) = watch::channel(false);
    let hung = FreshInfoTransport::new(
        vec![ReadProvider::new(
            "hung",
            MockRequestTransport::async_fn(false, move |_, cancel| {
                let c = Arc::clone(&canceled_c);
                let entered_tx = entered_tx.clone();
                async move {
                    let _ = entered_tx.send(true);
                    if let Some(tok) = cancel {
                        tok.cancelled().await;
                        c.fetch_add(1, Ordering::SeqCst);
                    } else {
                        std::future::pending::<()>().await;
                    }
                    Err(HyperliquidError::transport("aborted"))
                }
            }),
        )],
        FreshInfoOptions {
            timeout_ms: 5_000,
            ..Default::default()
        },
    )
    .unwrap();

    let tok = CancellationToken::new();
    let tok_child = tok.clone();
    let pending = tokio::spawn(async move {
        let q = json!({ "type": "l2Book", "coin": "BTC" });
        hung.request(Endpoint::Info, &q, Some(tok_child)).await
    });
    let _ = entered_rx.wait_for(|&v| v).await;
    tok.cancel();
    assert!(pending.await.unwrap().is_err());

    // Timeout case.
    let canceled2 = Arc::new(AtomicUsize::new(0));
    let canceled2_c = Arc::clone(&canceled2);
    let hung2 = FreshInfoTransport::new(
        vec![ReadProvider::new(
            "hung",
            MockRequestTransport::async_fn(false, move |_, cancel| {
                let c = Arc::clone(&canceled2_c);
                async move {
                    if let Some(tok) = cancel {
                        tok.cancelled().await;
                        c.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(HyperliquidError::transport("aborted"))
                }
            }),
        )],
        FreshInfoOptions {
            timeout_ms: 15,
            ..Default::default()
        },
    )
    .unwrap();
    let timeout_err = hung2.request(Endpoint::Info, &query, None).await.unwrap_err();
    assert!(timeout_err.to_string().contains("timed out"));
    wait_until(10, || {
        canceled.load(Ordering::SeqCst) == 1 && canceled2.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(canceled.load(Ordering::SeqCst), 1);
    assert_eq!(canceled2.load(Ordering::SeqCst), 1);

    // 3d. Delayed hedge releases hung primary as soon as backup wins.
    let aborted_primary = Arc::new(AtomicUsize::new(0));
    let ap = Arc::clone(&aborted_primary);
    let rt_live = Arc::new(FakeRuntime::new(1000));
    let hedged = FreshInfoTransport::new(
        vec![
            ReadProvider::new(
                "slow",
                MockRequestTransport::async_fn(false, move |_, cancel| {
                    let ap = Arc::clone(&ap);
                    async move {
                        if let Some(tok) = cancel {
                            tok.cancelled().await;
                            ap.fetch_add(1, Ordering::SeqCst);
                        }
                        Err(HyperliquidError::transport("aborted"))
                    }
                }),
            ),
            ReadProvider::new(
                "backup",
                MockRequestTransport::sync(|_| Ok(serde_json::to_value(relay_book(1000, "1")).unwrap())),
            ),
        ],
        FreshInfoOptions {
            hedge_delay_ms: 5,
            timeout_ms: 500,
            runtime: Some(rt_live),
            ..Default::default()
        },
    )
    .unwrap();
    let win = hedged.request(Endpoint::Info, &query, None).await.unwrap();
    assert_eq!(win["coin"], "BTC");
    wait_until(10, || aborted_primary.load(Ordering::SeqCst) == 1).await;
    assert_eq!(aborted_primary.load(Ordering::SeqCst), 1);

    // 3e. Selected response expires during selection window.
    let rt_exp = Arc::new(FakeRuntime::new(1000));
    let (hung_entered_tx, mut hung_entered_rx) = watch::channel(false);
    let delayed = Arc::new(
        FreshInfoTransport::new(
            vec![
                ReadProvider::new(
                    "fast",
                    MockRequestTransport::sync(|_| Ok(json!({ "time": 1000 }))),
                ),
                ReadProvider::new(
                    "hung",
                    MockRequestTransport::async_fn(false, move |_, cancel| {
                        let hung_entered_tx = hung_entered_tx.clone();
                        async move {
                            let _ = hung_entered_tx.send(true);
                            if let Some(tok) = cancel {
                                tok.cancelled().await;
                            }
                            Err(HyperliquidError::transport("aborted"))
                        }
                    }),
                ),
            ],
            FreshInfoOptions {
                hedge_delay_ms: 0,
                selection_window_ms: 25,
                max_age_ms: 20,
                runtime: Some(rt_exp.clone()),
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let delayed_c = Arc::clone(&delayed);
    let req_task = tokio::spawn(async move {
        delayed_c
            .request(Endpoint::Info, &json!({ "type": "exchangeStatus" }), None)
            .await
    });
    let _ = hung_entered_rx.wait_for(|&v| v).await;
    // Virtual time advances 5ms (strictly inside the 25ms selection window) after fast has settled.
    tokio::time::sleep(Duration::from_millis(5)).await;
    rt_exp.set_wall_ms(2000);
    let exp_err = req_task.await.unwrap().unwrap_err();
    assert!(exp_err.to_string().contains("expired"));
}

// =============================================================================
// 4. SpeculativeBooks: observe, observe_transaction, observe_action, reconcile, expiry
// =============================================================================

#[test]
fn speculative_books_alo_observe_transaction_reconcile_and_expiry() {
    let confirmed: Arc<Mutex<HashMap<String, CoreBook>>> = Arc::new(Mutex::new(HashMap::new()));
    let rt = Arc::new(FakeRuntime::new(10_000));

    let c_lookup = Arc::clone(&confirmed);
    let spec = SpeculativeBooks::from_fn(
        move |coin| c_lookup.lock().get(coin).cloned(),
        Some(rt.clone()),
    );

    // Missing confirmed base rejected.
    assert!(spec
        .observe(
            PendingLevel {
                coin: "BTC".to_owned(),
                side: "B".to_owned(),
                px: "100".to_owned(),
                size_delta: "1".to_owned(),
            },
            None,
        )
        .is_err());

    confirmed
        .lock()
        .insert("BTC".to_owned(), sample_book(100, "100"));

    // observe_action extracts only non-reduce-only non-crossing ALO orders.
    let order = json!({
        "a": 0, "b": true, "p": "100", "s": "0.1", "r": false, "t": { "limit": { "tif": "Alo" } }
    });
    let reduce_only = json!({
        "a": 0, "b": true, "p": "100", "s": "0.1", "r": true, "t": { "limit": { "tif": "Alo" } }
    });
    let crossing = json!({
        "a": 0, "b": true, "p": "105", "s": "0.1", "r": false, "t": { "limit": { "tif": "Alo" } }
    });
    let ioc = json!({
        "a": 0, "b": true, "p": "100", "s": "0.1", "r": false, "t": { "limit": { "tif": "Ioc" } }
    });

    let count = spec.observe_action(
        &json!({ "type": "order", "orders": [order, reduce_only, crossing, ioc] }),
        |asset| (asset == 0).then(|| "BTC".to_owned()),
    );
    assert_eq!(count, 1);

    let view = spec.book("BTC").unwrap();
    assert!(!view.confirmed);
    assert_eq!(view.base_time, 100);
    assert_eq!(view.data.levels[0][0].sz, "2.1");
    // Confirmed book is unmutated.
    assert_eq!(confirmed.lock()["BTC"].levels[0][0].sz, "2");

    // Reconcile match at +80ms.
    rt.advance_ms(80.0);
    let mut matched_next = sample_book(200, "100");
    matched_next.levels[0][0].sz = "2.1".to_owned();
    spec.reconcile(&matched_next);
    confirmed.lock().insert("BTC".to_owned(), matched_next);

    assert_eq!(spec.stats().matches, 1);
    assert_eq!(spec.stats().divergences, 0);
    assert_eq!(spec.stats().accuracy, Some(1.0));
    assert_eq!(spec.stats().mean_lead_ms, Some(80.0));
    assert!(spec.book("BTC").is_none());

    // TTL expiration.
    spec.observe(
        PendingLevel {
            coin: "BTC".to_owned(),
            side: "B".to_owned(),
            px: "100".to_owned(),
            size_delta: "-0.1".to_owned(),
        },
        Some(10),
    )
    .unwrap();
    rt.advance_ms(20.0);
    assert!(spec.book("BTC").is_none());
    assert_eq!(spec.stats().expired, 1);

    // observe_transaction: rejects invalid timestamp / old timestamp, deduplicates tx_hash, counts divergence.
    let now_wall = rt.now_ms();
    let tx_body = json!({
        "tx_hash": "0xabc1",
        "signed_actions": [{
            "action": {
                "type": "order",
                "orders": [{ "a": 0, "b": true, "p": "100", "s": "1", "r": false, "t": { "limit": { "tif": "Alo" } } }]
            }
        }]
    });
    assert_eq!(
        spec.observe_transaction(&json!([null, tx_body]), |_| Some("BTC".to_owned())),
        0
    );
    assert_eq!(
        spec.observe_transaction(
            &json!([now_wall - 5000, tx_body]),
            |_| Some("BTC".to_owned())
        ),
        0
    );
    assert_eq!(
        spec.observe_transaction(&json!([now_wall, tx_body]), |_| Some("BTC".to_owned())),
        1
    );
    // Duplicate tx_hash ignored.
    assert_eq!(
        spec.observe_transaction(&json!([now_wall, tx_body]), |_| Some("BTC".to_owned())),
        0
    );
    // Reconcile divergence.
    let diverged_next = sample_book(250, "100");
    spec.reconcile(&diverged_next);
    assert_eq!(spec.stats().divergences, 1);
    assert_eq!(spec.stats().accuracy, Some(0.5));
}

// =============================================================================
// 5. Node: NodeBookFeed + HyperCoreNodeTransport
// =============================================================================

#[tokio::test]
async fn node_book_feed_continuity_ndjson_and_node_transport_allowlist_fallback() {
    assert_eq!(NODE_SUPPORTED_INFO_TYPES.len(), 28);
    assert!(!NODE_SUPPORTED_INFO_TYPES.contains(&"fileSnapshot"));
    assert!(!NODE_SUPPORTED_INFO_TYPES.contains(&"l2Book"));
    assert!(!NODE_SUPPORTED_INFO_TYPES.contains(&"userFills"));

    let query = json!({ "type": "l2Book", "coin": "BTC" });
    let rt = Arc::new(FakeRuntime::new(1000));
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let req_c = Arc::clone(&requests);

    let books = Arc::new(NodeBookFeed::new());
    let node = HyperCoreNodeTransport::new(HyperCoreNodeOptions {
        books: Some(Arc::clone(&books)),
        node: Some(MockRequestTransport::sync(move |payload| {
            let t = payload["type"].as_str().unwrap().to_owned();
            req_c.lock().push(t.clone());
            if t == "exchangeStatus" {
                Ok(json!({ "time": 990 }))
            } else {
                Ok(json!("node"))
            }
        })),
        fallback: Some(MockRequestTransport::sync(|_| Ok(json!("upstream")))),
        max_age_ms: Some(100),
        runtime: Some(rt.clone()),
        is_testnet: None,
    })
    .unwrap();

    // Allowlisted read triggers exchangeStatus freshness check then local node.
    assert_eq!(
        node.request(Endpoint::Info, &json!({ "type": "openOrders" }), None)
            .await
            .unwrap(),
        json!("node")
    );
    assert_eq!(*requests.lock(), vec!["exchangeStatus", "openOrders"]);

    // Non-allowlisted RPC transparently falls back.
    assert_eq!(
        node.request(Endpoint::Info, &json!({ "type": "userFills" }), None)
            .await
            .unwrap(),
        json!("upstream")
    );

    // Local NodeBookFeed serves unaggregated l2Book when fresh, falls back when aggregated.
    let b980 = relay_book(980, "1");
    books
        .ingest(NodeBookFrame {
            height: 3,
            coin: b980.coin.clone(),
            time: b980.time,
            levels: b980.levels.clone(),
            spread: None,
        })
        .unwrap();
    let served = node.request(Endpoint::Info, &query, None).await.unwrap();
    assert_eq!(serde_json::from_value::<CoreBook>(served).unwrap(), b980);
    assert_eq!(
        node.request(
            Endpoint::Info,
            &json!({ "type": "l2Book", "coin": "BTC", "nSigFigs": 3 }),
            None
        )
        .await
        .unwrap(),
        json!("upstream")
    );

    // Discontinuity clears feed and causes l2Book to fall back.
    let gap = books.ingest(NodeBookFrame {
        height: 6,
        coin: "BTC".to_owned(),
        time: 990,
        levels: b980.levels.clone(),
        spread: None,
    });
    assert!(gap.unwrap_err().to_string().contains("discontinuous"));
    assert!(books.book("BTC").is_none());
    assert_eq!(
        node.request(Endpoint::Info, &query, None).await.unwrap(),
        json!("upstream")
    );

    // Stale node falls back.
    rt.set_wall_ms(1200);
    assert_eq!(
        node.request(Endpoint::Info, &json!({ "type": "openOrders" }), None)
            .await
            .unwrap(),
        json!("upstream")
    );

    // fileSnapshot is ALWAYS blocked before fallback!
    assert!(node
        .request(Endpoint::Info, &json!({ "type": "fileSnapshot" }), None)
        .await
        .is_err());

    // Without fallback, unsupported l2Book rejects with "Unsupported".
    let bare = HyperCoreNodeTransport::new(HyperCoreNodeOptions::default()).unwrap();
    let err = bare.request(Endpoint::Info, &query, None).await.unwrap_err();
    assert!(err.to_string().contains("Unsupported"));

    // clearinghouseState expired time check without fallback.
    let rt_ch = Arc::new(FakeRuntime::new(1010));
    let ch_node = HyperCoreNodeTransport::new(HyperCoreNodeOptions {
        node: Some(MockRequestTransport::sync(|payload| {
            if payload["type"] == "exchangeStatus" {
                Ok(json!({ "time": 1000 }))
            } else {
                Ok(json!({ "time": 200 }))
            }
        })),
        max_age_ms: Some(50),
        runtime: Some(rt_ch),
        ..Default::default()
    })
    .unwrap();
    let ch_err = ch_node
        .request(Endpoint::Info, &json!({ "type": "clearinghouseState" }), None)
        .await
        .unwrap_err();
    assert!(ch_err.to_string().contains("expired"));

    // Mixed network check.
    assert!(HyperCoreNodeTransport::new(HyperCoreNodeOptions {
        node: Some(MockRequestTransport::sync_net(false, |_| Ok(json!({})))),
        is_testnet: Some(true),
        ..Default::default()
    })
    .is_err());

    // NDJSON streaming consumption + fragmented chunks + clear on EOF + truncated rejection.
    let heights = Arc::new(Mutex::new(Vec::<u64>::new()));
    let h_c = Arc::clone(&heights);
    let ndjson_feed = NodeBookFeed::with_callback(move |frame| h_c.lock().push(frame.height));

    let f1 = NodeBookFrame {
        height: 1,
        coin: "BTC".to_owned(),
        time: 101,
        levels: b980.levels.clone(),
        spread: None,
    };
    let f2 = NodeBookFrame {
        height: 2,
        coin: "BTC".to_owned(),
        time: 102,
        levels: b980.levels.clone(),
        spread: None,
    };
    let payload = format!(
        "{}\n{}\n",
        serde_json::to_string(&f1).unwrap(),
        serde_json::to_string(&f2).unwrap()
    );
    // Feed in fragmented chunks through a duplex stream.
    let (mut writer, reader) = tokio::io::duplex(64);
    let write_task = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        writer.write_all(&payload.as_bytes()[..22]).await.unwrap();
        writer.flush().await.unwrap();
        writer.write_all(&payload.as_bytes()[22..]).await.unwrap();
        writer.shutdown().await.unwrap();
    });
    ndjson_feed
        .consume_reader(tokio::io::BufReader::new(reader))
        .await
        .unwrap();
    write_task.await.unwrap();
    assert_eq!(*heights.lock(), vec![1, 2]);
    assert!(ndjson_feed.book("BTC").is_none()); // Cleared when stream exhausted.

    // Truncated trailing line rejected.
    let trunc = ndjson_feed
        .consume_reader(tokio::io::BufReader::new(&b"partial"[..]))
        .await;
    assert!(trunc.unwrap_err().to_string().contains("Truncated"));

    // Oversized line (> 1 MiB) rejected.
    let huge = vec![b'a'; 1024 * 1024 + 5];
    let over = ndjson_feed
        .consume_reader(tokio::io::BufReader::new(huge.as_slice()))
        .await;
    assert!(over.unwrap_err().to_string().contains("Oversized"));
}

// =============================================================================
// 6. RegionalBookRelay: Byte-Exact Binary v1 Codec, Cold Waiters, Slow Eviction
// =============================================================================

#[tokio::test(start_paused = true)]
async fn relay_binary_v1_byte_exact_codec_fanout_cold_waiters_and_eviction() {
    assert_eq!(CONTENT_TYPE, "application/vnd.hypercore.book-v1");

    // 6a. Verify exact wire byte layout matching TypeScript `relay.ts` `encode`/`decode`.
    let first = relay_book(1000, "1");
    let frame = encode_relay_frame(&first, None);

    let mut expected = Vec::new();
    expected.extend_from_slice(&44u16.to_be_bytes()); // payload_len = 18 + 11 + 15 = 44
    expected.extend_from_slice(&0.0f64.to_be_bytes()); // base_time = 0
    expected.extend_from_slice(&1000.0f64.to_be_bytes()); // book_time = 1000
    expected.push(1); // bids_len = 1
    expected.push(1); // asks_len = 1
    // Bid 0: slot=0, n=2, px="101", sz="1"
    expected.push(0);
    expected.extend_from_slice(&2u32.to_be_bytes());
    expected.push(3);
    expected.extend_from_slice(b"101");
    expected.push(1);
    expected.extend_from_slice(b"1");
    // Ask 0: slot=20, n=1, px="102", sz="0.001"
    expected.push(20);
    expected.extend_from_slice(&1u32.to_be_bytes());
    expected.push(3);
    expected.extend_from_slice(b"102");
    expected.push(5);
    expected.extend_from_slice(b"0.001");

    assert_eq!(frame, expected, "binary v1 full frame must match TS layout byte-for-byte");
    let decoded_first = decode_relay_frame("BTC", &frame[2..], None).unwrap();
    assert_eq!(decoded_first, first);

    // Delta frame omitting unchanged Ask 0 and encoding only changed Bid 0.
    let updated = relay_book(1001, "2");
    let delta = encode_relay_frame(&updated, Some(&first));
    let expected_delta_payload_len: u16 = 18 + 11; // header + Bid 0 only
    assert_eq!(u16::from_be_bytes([delta[0], delta[1]]), expected_delta_payload_len);
    let decoded_updated = decode_relay_frame("BTC", &delta[2..], Some(&first)).unwrap();
    assert_eq!(decoded_updated, updated);

    // Continuity check fails if base doesn't match prior.
    assert!(decode_relay_frame("BTC", &delta[2..], None)
        .unwrap_err()
        .to_string()
        .contains("discontinuity"));

    // 6b. Cold requests share first fresh snapshot and stay subscribed.
    let rt = Arc::new(FakeRuntime::new(50_000));
    let relay = Arc::new(RegionalBookRelay::with_runtime(["BTC"], Some(2000), rt.clone()));

    let r1 = Arc::clone(&relay);
    let r2 = Arc::clone(&relay);
    let first_waiter = tokio::spawn(async move { r1.subscribe_when_ready("BTC", None, None).await });
    let second_waiter = tokio::spawn(async move { r2.subscribe_when_ready("BTC", None, None).await });
    // Under start_paused=true, a 1ms virtual sleep drains all runnable tasks until both waiters park.
    tokio::time::sleep(Duration::from_millis(1)).await;

    // Stale publish rejected.
    assert!(!relay.publish(relay_book(40_000, "1")));

    let base = relay_book(50_000, "1");
    let next = relay_book(50_001, "2");
    assert!(relay.publish(base.clone()));
    let s1 = first_waiter.await.unwrap().unwrap();
    let s2 = second_waiter.await.unwrap().unwrap();
    let s3 = relay.subscribe_when_ready("BTC", None, None).await.unwrap();
    assert_eq!(s1.content_type(), CONTENT_TYPE);
    assert!(relay.publish(next.clone()));
    relay.close();

    for stream in [s1, s2, s3] {
        let books: Vec<CoreBook> = decode_regional_stream("BTC", stream)
            .map(|r| r.unwrap())
            .collect()
            .await;
        assert_eq!(books, vec![base.clone(), next.clone()]);
    }

    // 6c. Partial 3-byte chunks, depth changes, independent late subscribers, truncation detection.
    let relay2 = RegionalBookRelay::with_runtime(["BTC"], Some(2000), rt.clone());
    assert!(relay2.subscribe("ETH").unwrap_err().to_string().contains("404"));
    assert!(relay2.subscribe("BTC").unwrap_err().to_string().contains("503"));

    let b1 = relay_book(50_000, "1");
    assert!(relay2.publish(b1.clone()));
    let s_early = relay2.subscribe("BTC").unwrap();
    let b2 = CoreBook {
        coin: "BTC".to_owned(),
        time: 50_001,
        levels: [vec![lvl("101.00", "0.12000001", None)], vec![]],
    };
    assert!(relay2.publish(b2.clone()));
    let s_late = relay2.subscribe("BTC").unwrap();
    // Non-monotonic rejected.
    assert!(!relay2.publish(b1.clone()));
    let b3 = relay_book(50_002, "2");
    assert!(relay2.publish(b3.clone()));
    relay2.close();

    let mut all_bytes = Vec::new();
    let mut s_early = s_early;
    while let Some(chunk) = s_early.next().await {
        all_bytes.extend_from_slice(&chunk.unwrap());
    }
    let chunks_3: Vec<Result<Bytes>> = all_bytes
        .chunks(3)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    let decoded_early: Vec<CoreBook> = decode_regional_stream("BTC", stream::iter(chunks_3))
        .map(|r| r.unwrap())
        .collect()
        .await;
    assert_eq!(decoded_early, vec![b1, b2.clone(), b3.clone()]);

    let decoded_late: Vec<CoreBook> = decode_regional_stream("BTC", s_late)
        .map(|r| r.unwrap())
        .collect()
        .await;
    assert_eq!(decoded_late, vec![b2, b3]);

    // Truncated stream rejected.
    let truncated = vec![Ok::<Bytes, HyperliquidError>(Bytes::copy_from_slice(
        &all_bytes[..all_bytes.len() - 1],
    ))];
    let mut trunc_stream = decode_regional_stream("BTC", stream::iter(truncated));
    let mut saw_trunc_err = false;
    while let Some(item) = trunc_stream.next().await {
        if let Err(e) = item {
            assert!(e.to_string().contains("Truncated"));
            saw_trunc_err = true;
        }
    }
    assert!(saw_trunc_err);

    // 6d. Cold bounds (timeout, abort, 256 waiter cap, close).
    let relay3 = Arc::new(RegionalBookRelay::with_runtime(["BTC"], Some(2000), rt.clone()));
    assert!(relay3
        .subscribe_when_ready("ETH", None, None)
        .await
        .unwrap_err()
        .to_string()
        .contains("404"));
    assert!(relay3
        .subscribe_when_ready("BTC", Some(2), None)
        .await
        .unwrap_err()
        .to_string()
        .contains("503"));

    let tok = CancellationToken::new();
    let r_abort = Arc::clone(&relay3);
    let tok_c = tok.clone();
    let aborted = tokio::spawn(async move { r_abort.subscribe_when_ready("BTC", Some(5000), Some(tok_c)).await });
    tokio::time::sleep(Duration::from_millis(1)).await;
    tok.cancel();
    assert!(aborted.await.unwrap().unwrap_err().to_string().contains("503"));

    let mut waiters = Vec::with_capacity(256);
    for _ in 0..256 {
        let r = Arc::clone(&relay3);
        waiters.push(tokio::spawn(async move {
            r.subscribe_when_ready("BTC", Some(5000), None).await
        }));
    }
    // Under start_paused=true on current_thread, Tokio drains all 256 spawned tasks into topic.waiting
    // before advancing virtual time by 1ms.
    tokio::time::sleep(Duration::from_millis(1)).await;
    // 257th waiter immediately rejected with 503.
    assert!(relay3
        .subscribe_when_ready("BTC", Some(5000), None)
        .await
        .unwrap_err()
        .to_string()
        .contains("503"));
    relay3.close();
    for h in waiters {
        assert!(h.await.unwrap().unwrap_err().to_string().contains("503"));
    }

    // 6e. Slow consumer eviction (highWaterMark = 32).
    let relay4 = RegionalBookRelay::with_runtime(["BTC"], Some(2000), rt.clone());
    assert!(relay4.publish(relay_book(50_000, "1")));
    let mut stalled = relay4.subscribe("BTC").unwrap();
    for i in 1..=40u64 {
        assert!(relay4.publish(relay_book(50_000 + i, "1")));
    }
    let evicted = stalled.next().await.unwrap();
    assert!(evicted
        .unwrap_err()
        .to_string()
        .contains("Slow regional consumer"));
    relay4.close();
}

// =============================================================================
// 7. CoreReader: Multi-source Depth Chains, Failover, Watermarks, BookFresh, Accounts
// =============================================================================

#[tokio::test]
async fn reader_depth_chains_compressed_patches_and_own_subscription_retirement() {
    let primary = MockSubTransport::new();
    let backup = MockSubTransport::new();

    // Unrelated external subscription on `primary` must NOT be retired when reader closes.
    let other_sub = primary
        .subscribe(
            "bbo",
            json!({ "type": "bbo", "coin": "BTC" }),
            Arc::new(|_| {}),
            SubscribeOptions::default(),
        )
        .await
        .unwrap();

    let mut opts = CoreReaderOptions::new(primary.clone());
    opts.markets = vec!["BTC".to_owned()];
    opts.contexts = true;
    opts.backups = vec![CoreSource::new("other", backup.clone())];

    let reader = CoreReader::create(opts).await.unwrap();
    assert!(reader.book("BTC").is_none());

    primary.send("l2", json!({ "s": sample_book(100, "100") }));
    backup.send("l2", json!({ "s": sample_book(101, "101") }));
    primary.send(
        "l2",
        json!({ "c": zip_json(&serde_json::to_value(sample_diff(110)).unwrap()) }),
    );
    assert_eq!(reader.book("BTC").unwrap().time, 110);
    assert_eq!(reader.book("BTC").unwrap().source, "primary");

    // Backup applies diff onto its OWN snapshot (101 -> 120) without cross-contamination.
    backup.send(
        "l2",
        json!({ "u": { "c": "BTC", "t": 120, "r": [[], []], "l": [[], []] } }),
    );
    let b120 = reader.book("BTC").unwrap();
    assert_eq!(b120.source, "other");
    assert_eq!(b120.data.levels[0][0].px, "101");

    // BBO monotonic filtering.
    primary.send(
        "bbo",
        json!({ "coin": "BTC", "time": 10, "bbo": [null, { "px": "102", "sz": "2", "n": 1 }] }),
    );
    primary.send("bbo", json!({ "coin": "BTC", "time": 9, "bbo": [null, null] }));
    assert_eq!(
        reader.bbo("BTC").unwrap().data.bbo[1].as_ref().unwrap().px,
        "102"
    );

    // Compressed fastAssetCtxs (including explicit midPx: null), pac, sac.
    primary.send(
        "fastAssetCtxs",
        Value::String(zip_json(&json!({ "BTC": { "markPx": "98", "midPx": "99" } }))),
    );
    primary.send(
        "fastAssetCtxs",
        Value::String(zip_json(&json!({ "BTC": { "midPx": null } }))),
    );
    primary.send(
        "pac",
        Value::String(zip_json(&json!([["", [{ "markPx": "9", "funding": "1" }, { "markPx": "2" }]]]))),
    );
    primary.send(
        "pac",
        Value::String(zip_json(&json!([["", [{ "funding": "2" }, {}]]]))),
    );
    primary.send(
        "sac",
        Value::String(zip_json(&json!({ "@0": { "markPx": "10", "midPx": "9" } }))),
    );
    primary.send(
        "sac",
        Value::String(zip_json(&json!({ "@0": { "midPx": null } }))),
    );

    assert_eq!(reader.mark_price("BTC").as_deref(), Some("98"));
    assert_eq!(reader.mid_price("BTC"), None);
    assert_eq!(
        reader.perp_context("", 0).unwrap().data,
        json!({ "markPx": "9", "funding": "2" })
    );
    assert_eq!(reader.perp_context("", 1).unwrap().data["markPx"], "2");
    assert_eq!(
        reader.spot_context("@0").unwrap().data,
        json!({ "markPx": "10", "midPx": null })
    );

    reader.close().await;
    assert_eq!(primary.count(), 1); // Only external `other_sub` remains!
    assert_eq!(backup.count(), 0);
    other_sub.unsubscribe().await.unwrap();
}

#[tokio::test]
async fn reader_accounts_order_updates_fills_dedup_and_validation() {
    let primary = MockSubTransport::new();
    let mut opts = CoreReaderOptions::new(primary.clone());
    opts.users = vec![USER.to_owned()];
    opts.order_updates = true;
    opts.prices = false;

    let reader = CoreReader::create(opts).await.unwrap();
    primary.send(
        "clearinghouseState",
        json!({
            "user": USER,
            "dex": "",
            "clearinghouseState": {
                "assetPositions": [{ "type": "oneWay", "position": { "coin": "BTC", "szi": "1" } }],
                "time": 77
            }
        }),
    );
    assert_eq!(reader.positions(USER).unwrap().len(), 1);
    assert_eq!(reader.account(USER).unwrap().time, Some(77));

    primary.send(
        "openOrders",
        json!({
            "user": USER,
            "dex": "",
            "orders": [{ "coin": "BTC", "oid": 1, "side": "B", "limitPx": "100", "sz": "1", "timestamp": 1, "origSz": "1" }]
        }),
    );
    primary.send(
        "orderUpdates",
        json!([
            { "order": { "coin": "BTC", "oid": 1 }, "status": "filled", "statusTimestamp": 2 },
            { "order": { "coin": "ETH", "oid": 2, "side": "A", "limitPx": "3000", "sz": "1", "timestamp": 2, "origSz": "1" }, "status": "open", "statusTimestamp": 2 },
            { "order": { "coin": "@1", "oid": 3 }, "status": "open", "statusTimestamp": 2 }
        ]),
    );
    let oids: Vec<u64> = reader
        .open_orders(USER)
        .unwrap()
        .data
        .iter()
        .map(|o| o.oid)
        .collect();
    assert_eq!(oids, vec![2]);

    let fill = json!({
        "coin": "ETH", "tid": 1, "oid": 2, "time": 78, "px": "3000", "sz": "1", "side": "B"
    });
    primary.send(
        "userFills",
        json!({ "user": USER, "isSnapshot": true, "fills": [fill] }),
    );
    primary.send(
        "userFills",
        json!({
            "user": USER,
            "fills": [
                fill,
                { "coin": "ETH", "tid": 1, "oid": 2, "time": 79, "px": "3000", "sz": "1", "side": "B" }
            ]
        }),
    );
    assert_eq!(reader.fills(USER).unwrap().data.len(), 2);

    reader.close().await;

    // orderUpdates requires exactly 1 user.
    let mut bad = CoreReaderOptions::new(primary.clone());
    bad.order_updates = true;
    assert!(CoreReader::create(bad).await.is_err());

    // Duplicate transport / mixed networks rejected.
    let mut dup = CoreReaderOptions::new(primary.clone());
    dup.backups = vec![CoreSource::new("same", primary.clone())];
    assert!(CoreReader::create(dup).await.unwrap_err().to_string().contains("distinct"));

    let testnet_sub = MockSubTransport::with_network(true);
    let mut mixed = CoreReaderOptions::new(testnet_sub);
    mixed.info = Some(MockRequestTransport::sync_net(false, |_| Ok(Value::Null)));
    assert!(CoreReader::create(mixed).await.unwrap_err().to_string().contains("Mixed"));
}

#[tokio::test(start_paused = true)]
async fn reader_book_fresh_hedge_cadence_deferral_and_disconnect_watermark_protection() {
    // 7a. REST info fallback and WS compete on exchange time without rebasing L2 chain.
    let primary = MockSubTransport::new();
    let rt = Arc::new(FakeRuntime::new(1100));
    let requests = Arc::new(AtomicUsize::new(0));
    let req_c = Arc::clone(&requests);

    let mut opts = CoreReaderOptions::new(primary.clone());
    opts.markets = vec!["BTC".to_owned()];
    opts.runtime = Some(rt.clone());
    opts.info = Some(MockRequestTransport::sync(move |_| {
        req_c.fetch_add(1, Ordering::SeqCst);
        Ok(serde_json::to_value(sample_book(1050, "101")).unwrap())
    }));

    let reader = CoreReader::create(opts).await.unwrap();
    primary.send("l2", json!({ "s": sample_book(900, "100") }));

    let fresh = reader
        .book_fresh(
            "BTC",
            BookReadOptions {
                max_age_ms: Some(100),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(fresh.source, "info");
    assert_eq!(fresh.time, 1050);

    let after = reader
        .book_fresh(
            "BTC",
            BookReadOptions {
                after_time: Some(900),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(after.time, 1050);
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    // WS diff at 1000 advances WS chain internally without moving reader backwards from 1050!
    primary.send("l2", json!({ "u": sample_diff(1000) }));
    assert_eq!(reader.book("BTC").unwrap().time, 1050);

    // Next WS diff at 1100 overtakes 1050 and preserves the 100.01 bid from diff(1000)!
    let r_wait = Arc::clone(&reader);
    let waiting = tokio::spawn(async move {
        r_wait
            .book_fresh(
                "BTC",
                BookReadOptions {
                    after_time: Some(1050),
                    ..Default::default()
                },
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(1)).await;
    primary.send(
        "l2",
        json!({ "u": { "c": "BTC", "t": 1100, "l": [[], []], "r": [[], []] } }),
    );
    let waited = waiting.await.unwrap().unwrap();
    assert_eq!(waited.data.levels[0][0].px, "100.01");

    // Deadline expiry, abort, and close errors.
    let deadline_err = reader
        .book_fresh(
            "BTC",
            BookReadOptions {
                after_time: Some(1100),
                timeout_ms: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(deadline_err.to_string().contains("deadline"));

    let abort_tok = CancellationToken::new();
    let r_abort = Arc::clone(&reader);
    let abort_c = abort_tok.clone();
    let pending_abort = tokio::spawn(async move {
        r_abort
            .book_fresh(
                "BTC",
                BookReadOptions {
                    after_time: Some(1100),
                    cancel: Some(abort_c),
                    ..Default::default()
                },
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(1)).await;
    abort_tok.cancel();
    assert!(pending_abort.await.unwrap().unwrap_err().is_aborted());

    let r_close = Arc::clone(&reader);
    let pending_close = tokio::spawn(async move {
        r_close
            .book_fresh(
                "BTC",
                BookReadOptions {
                    after_time: Some(1100),
                    ..Default::default()
                },
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(1)).await;
    reader.close().await;
    assert!(pending_close.await.unwrap().is_err());

    // 7b. Cadence-aware deferral cancels REST hedge when stream update arrives in time.
    let rt_cad = Arc::new(FakeRuntime::new(10_000));
    let reads = Arc::new(AtomicUsize::new(0));
    let reads_c = Arc::clone(&reads);
    let sub_cad = MockSubTransport::new();
    let mut opts_cad = CoreReaderOptions::new(sub_cad.clone());
    opts_cad.markets = vec!["BTC".to_owned()];
    opts_cad.runtime = Some(rt_cad.clone());
    opts_cad.info = Some(MockRequestTransport::sync(move |_| {
        reads_c.fetch_add(1, Ordering::SeqCst);
        Ok(serde_json::to_value(sample_book(1200, "101")).unwrap())
    }));
    let reader_cad = CoreReader::create(opts_cad).await.unwrap();
    sub_cad.send("l2", json!({ "s": sample_book(100, "100") }));
    rt_cad.advance_ms(500.0);
    sub_cad.send("l2", json!({ "u": sample_diff(600) }));
    rt_cad.advance_ms(460.0); // elapsed = 960 -> remaining = 40ms < rtt (100ms) -> defer hedge 45ms!

    let rc = Arc::clone(&reader_cad);
    let wait_cad = tokio::spawn(async move {
        rc.book_fresh(
            "BTC",
            BookReadOptions {
                after_time: Some(600),
                ..Default::default()
            },
        )
        .await
    });
    // Advance 5ms of virtual time (strictly before the 45ms deferred hedge timer).
    tokio::time::sleep(Duration::from_millis(5)).await;
    rt_cad.advance_ms(40.0);
    sub_cad.send(
        "l2",
        json!({ "u": { "c": "BTC", "t": 1100, "l": [[], []], "r": [[], []] } }),
    );
    assert_eq!(wait_cad.await.unwrap().unwrap().time, 1100);
    // Advance 60ms of virtual time past the original 45ms hedge deadline to prove cancellation.
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    reader_cad.close().await;

    // 7c. Stale standby cannot move reader back on primary disconnect!
    let p_ws = MockSubTransport::new();
    let b_ws = MockSubTransport::new();
    let mut opts_wm = CoreReaderOptions::new(p_ws.clone());
    opts_wm.state_rx = Some(p_ws.subscribe_state());
    opts_wm.markets = vec!["BTC".to_owned()];
    opts_wm.backups = vec![CoreSource::with_state_rx(
        "standby",
        b_ws.clone(),
        b_ws.subscribe_state(),
    )];
    let reader_wm = CoreReader::create(opts_wm).await.unwrap();
    p_ws.send("l2", json!({ "s": sample_book(100, "100") }));
    b_ws.send("l2", json!({ "s": sample_book(50, "99.5") }));
    p_ws.set_state(WebSocketConnectionState::Disconnected);
    wait_until(100, || reader_wm.book("BTC").is_none()).await;
    assert!(reader_wm.book("BTC").is_none()); // Standby at 50 blocked by watermark 100!
    b_ws.send("l2", json!({ "u": sample_diff(200) }));
    assert_eq!(reader_wm.book("BTC").unwrap().time, 200);
    reader_wm.close().await;
}

#[tokio::test(start_paused = true)]
async fn reader_startup_first_stall_failover_ingest_book_and_reconcile() {
    // 7d. StartupMode::First lets fast backup serve while slow primary connects.
    let (gate_tx, gate_rx) = watch::channel(false);
    let primary_inner = MockSubTransport::new();
    let backup = MockSubTransport::new();

    struct GatedSub {
        inner: Arc<MockSubTransport>,
        gate: watch::Receiver<bool>,
    }
    #[async_trait]
    impl SubscriptionTransport for GatedSub {
        fn is_testnet(&self) -> bool {
            false
        }
        async fn subscribe(
            &self,
            channel: &str,
            payload: Value,
            listener: SubscriptionListener,
            options: SubscribeOptions,
        ) -> Result<Subscription> {
            if channel == "l2" {
                let mut rx = self.gate.clone();
                let _ = rx.wait_for(|&v| v).await;
            }
            self.inner.subscribe(channel, payload, listener, options).await
        }
    }

    let gated = Arc::new(GatedSub {
        inner: Arc::clone(&primary_inner),
        gate: gate_rx,
    });
    let mut opts_first = CoreReaderOptions::new(gated);
    opts_first.markets = vec!["BTC".to_owned()];
    opts_first.prices = false;
    opts_first.startup = StartupMode::First;
    opts_first.backups = vec![CoreSource::new("backup", backup.clone())];

    let reader_first = CoreReader::create(opts_first).await.unwrap();
    backup.send("l2", json!({ "s": sample_book(100, "100") }));
    assert_eq!(reader_first.book("BTC").unwrap().source, "backup");

    let _ = gate_tx.send(true);
    wait_until(100, || primary_inner.count() == 2).await;
    primary_inner.send("l2", json!({ "s": sample_book(101, "101") }));
    assert_eq!(reader_first.book("BTC").unwrap().source, "primary");
    reader_first.close().await;
    assert_eq!(primary_inner.count() + backup.count(), 0);

    // 7e. Untimestamped stall-timeout cutover for fastAssetCtxs.
    let rt_stall = Arc::new(FakeRuntime::new(10_000));
    let p_stall = MockSubTransport::new();
    let b_stall = MockSubTransport::new();
    let mut opts_stall = CoreReaderOptions::new(p_stall.clone());
    opts_stall.backups = vec![CoreSource::new("backup", b_stall.clone())];
    opts_stall.runtime = Some(rt_stall.clone());
    let reader_stall = CoreReader::create(opts_stall).await.unwrap();

    p_stall.send(
        "fastAssetCtxs",
        Value::String(zip_json(&json!({ "BTC": { "markPx": "9", "midPx": "7" } }))),
    );
    rt_stall.advance_ms(200.0);
    b_stall.send(
        "fastAssetCtxs",
        Value::String(zip_json(&json!({ "BTC": { "markPx": "8", "midPx": "6" } }))),
    );
    assert_eq!(reader_stall.mark_price("BTC").as_deref(), Some("9"));

    rt_stall.advance_ms(3300.0); // elapsed = 3500 >= stall_timeout_ms (3000)
    b_stall.send(
        "fastAssetCtxs",
        Value::String(zip_json(&json!({ "BTC": { "markPx": "10" } }))),
    );
    assert_eq!(reader_stall.prices("BTC").unwrap().source, "backup");
    assert_eq!(reader_stall.mark_price("BTC").as_deref(), Some("10"));
    assert_eq!(reader_stall.mid_price("BTC").as_deref(), Some("6"));
    reader_stall.close().await;

    // 7f. ingest_book validation, watermark rejection, and periodic reconciliation.
    let sub_rec = MockSubTransport::new();
    let errors = Arc::new(Mutex::new(Vec::<String>::new()));
    let errs_c = Arc::clone(&errors);
    let book_calls = Arc::new(AtomicUsize::new(0));
    let bc_c = Arc::clone(&book_calls);

    let mut opts_rec = CoreReaderOptions::new(sub_rec.clone());
    opts_rec.markets = vec!["BTC".to_owned()];
    opts_rec.users = vec![USER.to_owned()];
    opts_rec.reconcile_ms = 15;
    opts_rec.info = Some(MockRequestTransport::sync(move |payload| {
        match payload["type"].as_str().unwrap() {
            "openOrders" => Ok(json!([{ "coin": "ETH", "oid": 2 }])),
            "clearinghouseState" => Ok(json!({ "time": 600, "assetPositions": [] })),
            _ => {
                if bc_c.fetch_add(1, Ordering::SeqCst) > 0 {
                    Err(HyperliquidError::transport("offline"))
                } else {
                    Ok(serde_json::to_value(sample_book(500, "100")).unwrap())
                }
            }
        }
    }));
    opts_rec.on_book = Some(Arc::new(|_| panic!("listener boom")));
    opts_rec.on_error = Some(Arc::new(move |err, src| {
        errs_c.lock().push(format!("{src}: {err}"));
    }));

    let reader_rec = CoreReader::create(opts_rec).await.unwrap();
    wait_until(500, || {
        reader_rec.book("BTC").is_some()
            && reader_rec.account(USER).is_some()
            && reader_rec.open_orders(USER).is_some()
            && !errors.lock().is_empty()
    })
    .await;

    assert_eq!(reader_rec.book("BTC").unwrap().time, 500);
    assert_eq!(reader_rec.account(USER).unwrap().time, Some(600));
    assert_eq!(reader_rec.open_orders(USER).unwrap().data[0].oid, 2);
    assert!(!errors.lock().is_empty());

    // ingest_book rejects stale watermark (Ok(false)), accepts newer (Ok(true)), rejects corrupt (Err).
    assert!(!reader_rec.ingest_book("node", sample_book(400, "100")).unwrap());
    assert!(reader_rec.ingest_book("node", sample_book(700, "100")).unwrap());
    assert_eq!(reader_rec.book("BTC").unwrap().source, "node");

    let mut bad_n = sample_book(800, "100");
    bad_n.levels[0][0].n = Some(0);
    assert!(reader_rec.ingest_book("node", bad_n).is_err());

    // Speculative reconciliation wired through CoreReader.
    reader_rec
        .speculative()
        .observe(
            PendingLevel {
                coin: "BTC".to_owned(),
                side: "B".to_owned(),
                px: "100".to_owned(),
                size_delta: "0.5".to_owned(),
            },
            None,
        )
        .unwrap();
    assert_eq!(
        reader_rec.speculative().book("BTC").unwrap().data.levels[0][0].sz,
        "2.5"
    );
    let mut b750 = sample_book(750, "100");
    b750.levels[0][0].sz = "2.5".to_owned();
    assert!(reader_rec.ingest_book("node", b750).unwrap());
    assert_eq!(reader_rec.speculative().stats().matches, 1);

    reader_rec.close().await;
}

#[tokio::test(start_paused = true)]
async fn reader_invalid_diff_reconnect_resume_once_and_partial_startup_cleanup() {
    // 1. Invalid diff invalidates state, triggers on_error, and recovers via 500ms timer.
    let sub = MockSubTransport::new();
    let errors = Arc::new(Mutex::new(Vec::<String>::new()));
    let errs_c = Arc::clone(&errors);
    let mut opts = CoreReaderOptions::new(sub.clone());
    opts.state_rx = Some(sub.subscribe_state());
    opts.markets = vec!["BTC".to_owned()];
    opts.prices = false;
    opts.on_error = Some(Arc::new(move |e, src| {
        errs_c.lock().push(format!("{src}: {e}"));
    }));
    let reader = CoreReader::create(opts).await.unwrap();
    sub.send("l2", json!({ "s": sample_book(100, "100") }));
    assert_eq!(reader.book("BTC").unwrap().time, 100);

    // Out-of-bounds removal triggers feed reset + error.
    let mut bad = sample_diff(200);
    bad.r = [vec![100], vec![]];
    sub.send("l2", json!({ "u": bad }));
    assert!(reader.book("BTC").is_none());
    assert_eq!(errors.lock().len(), 1);

    // Wait deterministically for handle retirement and the 500ms virtual restart timer to re-subscribe both channels.
    wait_until(100, || sub.count() == 0).await;
    wait_until(1000, || sub.count() == 2).await;
    sub.send("l2", json!({ "s": sample_book(300, "100") }));
    assert_eq!(reader.book("BTC").unwrap().time, 300);

    // 2. Reconnecting clears state; multiple Connected events resume only ONCE (2 subs: bbo + l2).
    sub.set_state(WebSocketConnectionState::Reconnecting);
    wait_until(100, || reader.book("BTC").is_none() && sub.count() == 0).await;
    assert!(reader.book("BTC").is_none());
    sub.set_state(WebSocketConnectionState::Connected);
    sub.set_state(WebSocketConnectionState::Connected);
    wait_until(100, || sub.count() == 2).await;
    // Advance past the 500ms fallback timer to verify it does not duplicate subscriptions.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(sub.count(), 2);
    sub.send("l2", json!({ "s": sample_book(310, "100") }));
    assert_eq!(reader.book("BTC").unwrap().time, 310);

    // 3. Invalid negative exchange time on bbo fails feed and emits error.
    sub.send("bbo", json!({ "coin": "BTC", "time": -1, "bbo": [null, null] }));
    assert!(reader.bbo("BTC").is_none());
    assert_eq!(errors.lock().len(), 2);

    // 4. Disconnected supersedes pending reconnect and leaves 0 active subs.
    sub.set_state(WebSocketConnectionState::Disconnected);
    wait_until(100, || sub.count() == 0).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(sub.count(), 0);
    reader.close().await;

    // 5. Partial startup failure cleans up late-confirming sibling subscriptions!
    let released = Arc::new(AtomicUsize::new(0));
    let (late_tx, late_rx) = watch::channel(false);
    struct PartialFailSub {
        released: Arc<AtomicUsize>,
        late_rx: watch::Receiver<bool>,
    }
    #[async_trait]
    impl SubscriptionTransport for PartialFailSub {
        fn is_testnet(&self) -> bool {
            false
        }
        async fn subscribe(
            &self,
            channel: &str,
            _payload: Value,
            _listener: SubscriptionListener,
            _options: SubscribeOptions,
        ) -> Result<Subscription> {
            if channel == "l2" {
                return Err(HyperliquidError::transport("confirmation failed"));
            }
            let mut rx = self.late_rx.clone();
            let _ = rx.wait_for(|&v| v).await;
            let rel = Arc::clone(&self.released);
            Ok(Subscription::from_sync(move || {
                rel.fetch_add(1, Ordering::SeqCst);
            }))
        }
    }

    let mut pf_opts = CoreReaderOptions::new(Arc::new(PartialFailSub {
        released: Arc::clone(&released),
        late_rx,
    }));
    pf_opts.markets = vec!["BTC".to_owned()];
    pf_opts.prices = false;
    assert!(CoreReader::create(pf_opts)
        .await
        .unwrap_err()
        .to_string()
        .contains("confirmation"));
    let _ = late_tx.send(true);
    wait_until(100, || released.load(Ordering::SeqCst) == 1).await;
    assert_eq!(released.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn bounded_rings_fifo_eviction_and_codec_error_bounds() {
    // EventRace 4096 FIFO dedup window.
    let rt = Arc::new(FakeRuntime::new(1000));
    let race = EventRace::new(Some(rt.clone()));
    for i in 0..4100u64 {
        race.record("A", &format!("ev-{i}"), Some(990));
    }
    // "ev-0" was evicted from the 4096 window, so recording it again counts as a new win.
    race.record("A", "ev-0", Some(990));
    assert_eq!(race.stats()[0].wins, 4101);
    // "ev-4099" is still inside the window, so recording it again is deduplicated.
    race.record("A", "ev-4099", Some(990));
    assert_eq!(race.stats()[0].wins, 4101);

    // SpeculativeBooks: > 1024 pending changes rejected & ISO-8601 string timestamp without 'Z'.
    let base = sample_book(100, "100");
    let rt_spec = Arc::new(FakeRuntime::new(1_700_000_000_000));
    let spec = SpeculativeBooks::from_fn(move |_| Some(base.clone()), Some(rt_spec.clone()));
    // 2023-11-14T22:13:20.000 == 1_700_000_000_000 ms epoch (omitting trailing 'Z').
    let iso_record = json!([
        "2023-11-14T22:13:20.000",
        {
            "tx_hash": "0xiso",
            "signed_actions": [{
                "action": {
                    "type": "order",
                    "orders": [{ "a": 0, "b": true, "p": "100", "s": "0.01", "r": false, "t": { "limit": { "tif": "Alo" } } }]
                }
            }]
        }
    ]);
    assert_eq!(
        spec.observe_transaction(&iso_record, |_| Some("BTC".to_owned())),
        1
    );
    for _ in 0..1023 {
        spec.observe(
            PendingLevel {
                coin: "BTC".to_owned(),
                side: "B".to_owned(),
                px: "100".to_owned(),
                size_delta: "0.0001".to_owned(),
            },
            None,
        )
        .unwrap();
    }
    // 1025th pending update fails.
    assert!(spec
        .observe(
            PendingLevel {
                coin: "BTC".to_owned(),
                side: "B".to_owned(),
                px: "100".to_owned(),
                size_delta: "0.0001".to_owned(),
            },
            None,
        )
        .unwrap_err()
        .to_string()
        .contains("Too many"));

    // CoreReader 2000-fill ring cap.
    let sub = MockSubTransport::new();
    let mut opts = CoreReaderOptions::new(sub.clone());
    opts.users = vec![USER.to_owned()];
    opts.prices = false;
    let reader = CoreReader::create(opts).await.unwrap();
    let batch: Vec<Value> = (0..2100u64)
        .map(|i| {
            json!({
                "coin": "BTC", "tid": i, "oid": i, "time": 1000 + i, "px": "100", "sz": "1", "side": "B"
            })
        })
        .collect();
    sub.send(
        "userFills",
        json!({ "user": USER, "isSnapshot": true, "fills": batch }),
    );
    let fills = reader.fills(USER).unwrap().data;
    assert_eq!(fills.len(), 2000);
    assert_eq!(fills[0].tid, 100);
    assert_eq!(fills[1999].tid, 2099);
    reader.close().await;

    // Relay binary codec error checks: invalid frame sizes, depth > 20, slot >= 40.
    assert!(decode_relay_frame("BTC", &[0u8; 17], None)
        .unwrap_err()
        .to_string()
        .contains("size"));
    let mut bad_depth = vec![0u8; 18];
    bad_depth[8..16].copy_from_slice(&10.0f64.to_be_bytes());
    bad_depth[16] = 21;
    assert!(decode_relay_frame("BTC", &bad_depth, None)
        .unwrap_err()
        .to_string()
        .contains("depth"));
    let mut bad_slot = vec![0u8; 25];
    bad_slot[8..16].copy_from_slice(&10.0f64.to_be_bytes());
    bad_slot[16] = 1;
    bad_slot[18] = 40;
    assert!(decode_relay_frame("BTC", &bad_slot, None)
        .unwrap_err()
        .to_string()
        .contains("index"));

    // Stream frame size < 18 rejected.
    let tiny = vec![Ok::<Bytes, HyperliquidError>(Bytes::from_static(&[0, 10]))];
    let mut tiny_stream = decode_regional_stream("BTC", stream::iter(tiny));
    assert!(tiny_stream
        .next()
        .await
        .unwrap()
        .unwrap_err()
        .to_string()
        .contains("frame size"));
}

#[tokio::test]
async fn fuzz_regressions_relay_metrics_book_node_and_routing_boundaries() {
    // 1. RegionalBookRelay: extreme timestamps never panic; max_age_ms = u64::MAX does not sign-wrap.
    let rt = Arc::new(FakeRuntime::new(10_000));
    let relay = RegionalBookRelay::with_runtime(["BTC"], Some(u64::MAX), rt.clone());
    assert_eq!(
        relay
            .try_publish(CoreBook {
                coin: "BTC".to_owned(),
                time: 1u64 << 63,
                levels: [vec![], vec![]],
            })
            .unwrap(),
        false
    );
    assert_eq!(
        relay
            .try_publish(CoreBook {
                coin: "BTC".to_owned(),
                time: u64::MAX,
                levels: [vec![], vec![]],
            })
            .unwrap(),
        false
    );
    assert_eq!(
        relay
            .try_publish(CoreBook {
                coin: "BTC".to_owned(),
                time: 10_000,
                levels: [vec![], vec![]],
            })
            .unwrap(),
        true
    );
    assert!(relay.subscribe("BTC").is_ok());
    assert!(relay
        .subscribe_when_ready("BTC", Some(50), None)
        .await
        .is_ok());
    relay.close();

    // 2. HyperCoreNodeTransport and FreshInfoTransport handle max_age_ms = u64::MAX cleanly.
    let node_transport = HyperCoreNodeTransport::new(HyperCoreNodeOptions {
        node: Some(MockRequestTransport::sync(|payload| {
            if payload.get("type").and_then(Value::as_str) == Some("exchangeStatus") {
                Ok(json!({ "time": 10_000 }))
            } else {
                Ok(json!({ "ok": true }))
            }
        })),
        max_age_ms: Some(u64::MAX),
        runtime: Some(rt.clone()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(
        node_transport
            .request(Endpoint::Info, &json!({ "type": "meta" }), None)
            .await
            .unwrap(),
        json!({ "ok": true })
    );

    let fresh = FreshInfoTransport::new(
        vec![ReadProvider::new(
            "p1",
            MockRequestTransport::sync(|_| Ok(json!({ "time": 10_000 }))),
        )],
        FreshInfoOptions {
            max_age_ms: u64::MAX,
            runtime: Some(rt.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        fresh
            .request(Endpoint::Info, &json!({ "type": "exchangeStatus" }), None)
            .await
            .unwrap(),
        json!({ "time": 10_000 })
    );

    // 3. EventRace::record handles i64::MIN/i64::MAX source_time_ms without overflow, and Samples ignores NaN/Inf.
    let race = EventRace::new(Some(rt.clone()));
    race.record("feed-a", "evt-min", Some(i64::MIN));
    race.record("feed-a", "evt-max", Some(i64::MAX));
    assert_eq!(race.stats()[0].wins, 2);

    let mut samples = Samples::new();
    samples.add(10.0);
    samples.add(f64::NAN);
    samples.add(f64::INFINITY);
    samples.add(f64::NEG_INFINITY);
    samples.add(5.0);
    samples.add(20.0);
    let summary = samples.summary();
    assert_eq!(summary.count, 3);
    assert_eq!(summary.p50, Some(10.0));
    assert_eq!(summary.p95, Some(20.0));
    assert_eq!(summary.p99, Some(20.0));

    // 4. core::book::project rejects mismatched coin deltas.
    let base = sample_book(1000, "100");
    let wrong_coin = project(
        &base,
        &[PendingLevel {
            coin: "ETH".to_owned(),
            side: "B".to_owned(),
            px: "100".to_owned(),
            size_delta: "2".to_owned(),
        }],
    );
    assert!(matches!(wrong_coin, Err(HyperliquidError::Validation(_))));

    // 5. apply_l2_diff enforces MAX_SAFE_INT, depth <= 20, duplicate updates, and zero size/px.
    let mut over_max_time = sample_diff(1u64 << 53);
    over_max_time.r = [vec![], vec![]];
    over_max_time.l = [vec![], vec![]];
    assert_eq!(
        apply_l2_diff(&base, &over_max_time)
            .unwrap_err()
            .to_string(),
        "validation error: Invalid book"
    );

    // Duplicate removal index and duplicate update price on the same side.
    let dup_diff = L2Diff {
        c: "BTC".to_owned(),
        t: 1500,
        s: None,
        r: [vec![2, 2], vec![]],
        l: [
            vec![
                L2LevelUpdate {
                    p: "99".to_owned(),
                    s: "1.1".to_owned(),
                },
                L2LevelUpdate {
                    p: "99.0".to_owned(),
                    s: "3.3".to_owned(),
                },
            ],
            vec![],
        ],
    };
    let merged = apply_l2_diff(&base, &dup_diff).unwrap();
    assert_eq!(merged.levels[0].len(), 2);
    assert_eq!(merged.levels[0][1].px, "99.0");
    assert_eq!(merged.levels[0][1].sz, "3.3");

    // 6. Zero-buffering Leverage Deserialize edge cases (both info and subscription types).
    use hyperliquid::api::info::Leverage as InfoLeverage;
    use hyperliquid::api::subscription::Leverage as SubLeverage;

    // Order-independent fields + unknown extra fields ignored.
    let iso_info: InfoLeverage = serde_json::from_str(
        r#"{"rawUsd":"-50.25","extra":{"ignored":true},"value":10,"type":"isolated"}"#,
    )
    .unwrap();
    assert_eq!(
        iso_info,
        InfoLeverage::Isolated {
            value: 10,
            raw_usd: "-50.25".to_owned()
        }
    );
    // Missing rawUsd: errors on info::Leverage, defaults to "" on subscription::Leverage.
    assert!(serde_json::from_str::<InfoLeverage>(r#"{"type":"isolated","value":5}"#).is_err());
    let iso_sub: SubLeverage =
        serde_json::from_str(r#"{"type":"isolated","value":5}"#).unwrap();
    assert_eq!(
        iso_sub,
        SubLeverage::Isolated {
            value: 5,
            raw_usd: String::new()
        }
    );
    // Cross ignores extra rawUsd field regardless of field order, type, or duplication.
    for cross_json in [
        r#"{"type":"cross","value":20,"rawUsd":123}"#,
        r#"{"type":"cross","rawUsd":"1","rawUsd":"2","value":20}"#,
        r#"{"rawUsd":123,"value":20,"type":"cross"}"#,
        r#"{"rawUsd":null,"value":20,"type":"cross"}"#,
        r#"{"rawUsd":{"nested":[1,true]},"value":20,"type":"cross"}"#,
        r#"{"rawUsd":"1","rawUsd":"2","value":20,"type":"cross"}"#,
        r#"{"rawUsd":123,"rawUsd":"2","value":20,"type":"cross"}"#,
        r#"{"rawUsd":"1","type":"cross","rawUsd":456,"value":20}"#,
    ] {
        let info_cross: InfoLeverage = serde_json::from_str(cross_json).unwrap();
        assert_eq!(info_cross, InfoLeverage::Cross { value: 20 }, "{cross_json}");
        let sub_cross: SubLeverage = serde_json::from_str(cross_json).unwrap();
        assert_eq!(sub_cross, SubLeverage::Cross { value: 20 }, "{cross_json}");
    }
    // Same field-order independence through `serde_json::from_value`.
    assert_eq!(
        serde_json::from_value::<InfoLeverage>(json!({"rawUsd": 123, "value": 20, "type": "cross"}))
            .unwrap(),
        InfoLeverage::Cross { value: 20 }
    );
    assert_eq!(
        serde_json::from_value::<SubLeverage>(json!({"rawUsd": [1, 2], "value": 20, "type": "cross"}))
            .unwrap(),
        SubLeverage::Cross { value: 20 }
    );

    // Isolated validates rawUsd type and rejects duplicates regardless of field order.
    for bad_iso in [
        r#"{"rawUsd":123,"value":5,"type":"isolated"}"#,
        r#"{"type":"isolated","rawUsd":123,"value":5}"#,
        r#"{"rawUsd":null,"value":5,"type":"isolated"}"#,
        r#"{"rawUsd":"1","rawUsd":"2","value":5,"type":"isolated"}"#,
        r#"{"rawUsd":"1","rawUsd":123,"value":5,"type":"isolated"}"#,
        r#"{"rawUsd":"1","type":"isolated","rawUsd":"2","value":5}"#,
        r#"{"type":"isolated","rawUsd":"1","rawUsd":"2","value":5}"#,
        r#"{"rawUsd":123,"type":"isolated","rawUsd":"2","value":5}"#,
    ] {
        assert!(
            serde_json::from_str::<InfoLeverage>(bad_iso).is_err(),
            "info::Leverage should reject {bad_iso}"
        );
        assert!(
            serde_json::from_str::<SubLeverage>(bad_iso).is_err(),
            "subscription::Leverage should reject {bad_iso}"
        );
    }

    // Valid isolated with rawUsd before type succeeds on both info and subscription Leverage.
    let iso_sub_before: SubLeverage =
        serde_json::from_str(r#"{"rawUsd":"-50.25","value":10,"type":"isolated"}"#).unwrap();
    assert_eq!(
        iso_sub_before,
        SubLeverage::Isolated {
            value: 10,
            raw_usd: "-50.25".to_owned()
        }
    );

    // Unknown type and duplicate value/type still error.
    assert!(serde_json::from_str::<SubLeverage>(r#"{"type":"unknown","value":5}"#).is_err());
    assert!(serde_json::from_str::<InfoLeverage>(r#"{"type":"cross","value":5,"value":6}"#).is_err());
    assert!(
        serde_json::from_str::<InfoLeverage>(r#"{"type":"cross","type":"cross","value":5}"#)
            .is_err()
    );
}
