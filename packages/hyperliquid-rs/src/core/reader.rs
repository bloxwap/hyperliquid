//! Multi-source live HyperCore read model (`CoreReader`) combining WebSocket subscriptions,
//! monotonic watermarks across cutovers, stall-timeout failover, cadence-aware REST hedging,
//! speculative ALO projections, and optional periodic reconciliation.
//!
//! Mirrors `packages/hyperliquid/src/core/reader.ts` 1:1.

use crate::api::info::{AssetPosition, ClearinghouseStateResponse, OpenOrder};
use crate::api::subscription::{
    decompress_raw_deflate_value, BboEvent, FastAssetCtx, L2Diff, OrderProcessingStatus,
    OrderUpdatesEvent, UserFill, UserFillsEvent,
};
use crate::core::book::{apply_l2_diff, snapshot, CoreBook, MAX_SAFE_INT};
use crate::core::metrics::EventRace;
use crate::core::speculative::SpeculativeBooks;
use crate::errors::{HyperliquidError, Result};
use crate::transport::base::{
    Endpoint, RequestTransport, SubscribeOptions, Subscription, SubscriptionListener,
    SubscriptionTransport,
};
use crate::transport::runtime::{delay_ms, Runtime, SystemRuntime};
use crate::transport::websocket::{WebSocketConnectionState, WebSocketTransport};
use crate::types::normalize_address;
use futures_util::future::join_all;
use futures_util::stream::FuturesUnordered;
use futures_util::StreamExt;
use indexmap::{IndexMap, IndexSet};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{broadcast, watch, Notify};
use tokio_util::sync::CancellationToken;

/// Independent WebSocket subscription source participating in a [`CoreReader`].
pub struct CoreSource {
    pub name: String,
    pub transport: Arc<dyn SubscriptionTransport>,
    /// Optional connection lifecycle receiver (e.g. from [`WebSocketTransport::subscribe_connection_state`]).
    pub state_rx: Option<broadcast::Receiver<WebSocketConnectionState>>,
}

impl CoreSource {
    /// Construct a `CoreSource` without a connection-state receiver.
    pub fn new(name: impl Into<String>, transport: Arc<dyn SubscriptionTransport>) -> Self {
        Self {
            name: name.into(),
            transport,
            state_rx: None,
        }
    }

    /// Construct a `CoreSource` with an explicit connection-state receiver.
    pub fn with_state_rx(
        name: impl Into<String>,
        transport: Arc<dyn SubscriptionTransport>,
        state_rx: broadcast::Receiver<WebSocketConnectionState>,
    ) -> Self {
        Self {
            name: name.into(),
            transport,
            state_rx: Some(state_rx),
        }
    }

    /// Construct a `CoreSource` directly from a [`WebSocketTransport`], automatically wiring
    /// its connection-state broadcast receiver.
    pub fn from_ws(name: impl Into<String>, transport: Arc<WebSocketTransport>) -> Self {
        let state_rx = transport.subscribe_connection_state();
        Self {
            name: name.into(),
            transport,
            state_rx: Some(state_rx),
        }
    }
}

/// Feed readiness policy for [`CoreReader::create`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StartupMode {
    /// Wait for every feed's initial subscriptions to settle; succeed if at least one feed succeeds.
    #[default]
    All,
    /// Resolve as soon as the fastest feed completes all initial subscriptions while slower feeds keep connecting.
    First,
}

/// Callback invoked whenever a confirmed book advances past its previous watermark.
pub type OnBookCallback = Arc<dyn Fn(&BookValue) + Send + Sync>;

/// Callback invoked on feed, decode, listener, or reconciliation errors.
pub type OnErrorCallback = Arc<dyn Fn(&HyperliquidError, &str) + Send + Sync>;

/// Configuration options for [`CoreReader::create`].
pub struct CoreReaderOptions {
    /// Primary WebSocket subscription transport.
    pub transport: Arc<dyn SubscriptionTransport>,
    /// Optional connection-state receiver for the primary transport.
    pub state_rx: Option<broadcast::Receiver<WebSocketConnectionState>>,
    /// Primary feed name (defaults to `"primary"`).
    pub name: Option<String>,
    /// Independent standby/backup WebSocket feeds.
    pub backups: Vec<CoreSource>,
    /// Startup settlement strategy (`All` or `First`). Default: [`StartupMode::All`].
    pub startup: StartupMode,
    /// Markets (coin symbols) to subscribe for `bbo` and `l2` books.
    pub markets: Vec<String>,
    /// User addresses to subscribe for account state, open orders, and fills.
    pub users: Vec<String>,
    /// Subscribe to `fastAssetCtxs` for market-wide mark/mid prices. Default: `true`.
    pub prices: bool,
    /// Also subscribe to compressed `pac` and `sac` contexts. Default: `false`.
    pub contexts: bool,
    /// Channel silence threshold in ms before untimestamped feeds fail over to a live backup. Default: `3000`.
    pub stall_timeout_ms: u64,
    /// Subscribe to `orderUpdates` (requires `users.len() == 1`). Default: `false`.
    pub order_updates: bool,
    /// Optional `RequestTransport` for `book_fresh` REST hedging and periodic reconciliation.
    pub info: Option<Arc<dyn RequestTransport>>,
    /// Periodic reconciliation interval in ms (`0` disables polling). Default: `0`.
    pub reconcile_ms: u64,
    /// Optional clock runtime (defaults to [`SystemRuntime::shared`]).
    pub runtime: Option<Arc<dyn Runtime>>,
    /// Optional callback invoked when a market's confirmed book advances.
    pub on_book: Option<OnBookCallback>,
    /// Optional callback invoked on feed/decode/reconciliation errors.
    pub on_error: Option<OnErrorCallback>,
}

impl CoreReaderOptions {
    /// Create `CoreReaderOptions` with sensible defaults for `transport`.
    pub fn new(transport: Arc<dyn SubscriptionTransport>) -> Self {
        Self {
            transport,
            state_rx: None,
            name: None,
            backups: Vec::new(),
            startup: StartupMode::All,
            markets: Vec::new(),
            users: Vec::new(),
            prices: true,
            contexts: false,
            stall_timeout_ms: 3000,
            order_updates: false,
            info: None,
            reconcile_ms: 0,
            runtime: None,
            on_book: None,
            on_error: None,
        }
    }

    /// Create `CoreReaderOptions` directly from a [`WebSocketTransport`], wiring `state_rx`.
    pub fn from_ws(transport: Arc<WebSocketTransport>) -> Self {
        let state_rx = transport.subscribe_connection_state();
        let mut opts = Self::new(transport);
        opts.state_rx = Some(state_rx);
        opts
    }
}

/// Timestamped, source-attributed value stored inside [`CoreReader`].
#[derive(Debug, Clone, PartialEq)]
pub struct CoreValue<T> {
    pub data: T,
    pub source: String,
    /// Exchange timestamp in ms, if supplied by the channel.
    pub time: Option<u64>,
    /// Local wall-clock receipt timestamp in ms.
    pub received_at: i64,
}

/// Freshness-bounded read parameters for [`CoreReader::book_fresh`].
#[derive(Debug, Clone)]
pub struct BookReadOptions {
    /// Maximum age in ms since exchange time (not local receipt).
    pub max_age_ms: Option<u64>,
    /// Strict lower bound on the exchange timestamp (`book.time > after_time`).
    pub after_time: Option<u64>,
    /// Deadline in ms to wait for a fresh book. Default: `3000`.
    pub timeout_ms: u64,
    /// Optional cancellation token aborting the wait.
    pub cancel: Option<CancellationToken>,
}

impl Default for BookReadOptions {
    fn default() -> Self {
        Self {
            max_age_ms: None,
            after_time: None,
            timeout_ms: 3000,
            cancel: None,
        }
    }
}

/// Confirmed L2 order book value with mandatory exchange timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookValue {
    pub data: CoreBook,
    pub source: String,
    pub time: u64,
    pub received_at: i64,
}

impl From<BookValue> for CoreValue<CoreBook> {
    fn from(v: BookValue) -> Self {
        Self {
            data: v.data,
            source: v.source,
            time: Some(v.time),
            received_at: v.received_at,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResetReason {
    Reconnecting,
    Disconnected,
    Failure,
}

struct FeedMeta {
    name: String,
    transport: Arc<dyn SubscriptionTransport>,
}

struct FeedState {
    generation: u64,
    books: HashMap<String, CoreBook>,
    book_values: HashMap<String, BookValue>,
    bbo: HashMap<String, CoreValue<BboEvent>>,
    prices: HashMap<String, CoreValue<FastAssetCtx>>,
    perp_ctx: HashMap<(String, usize), CoreValue<Value>>,
    spot_ctx: HashMap<String, CoreValue<Value>>,
    accounts: HashMap<String, CoreValue<ClearinghouseStateResponse>>,
    orders: HashMap<String, (u64, CoreValue<Vec<OpenOrder>>)>,
    fills: HashMap<String, CoreValue<Vec<UserFill>>>,
    activity: HashMap<&'static str, f64>,
    handles: Vec<Arc<Subscription>>,
    abort: CancellationToken,
    retry_cancel: CancellationToken,
    awaiting_open: bool,
    restart_started: bool,
    retired_rx: Option<watch::Receiver<bool>>,
}

impl FeedState {
    fn new() -> Self {
        Self {
            generation: 0,
            books: HashMap::new(),
            book_values: HashMap::new(),
            bbo: HashMap::new(),
            prices: HashMap::new(),
            perp_ctx: HashMap::new(),
            spot_ctx: HashMap::new(),
            accounts: HashMap::new(),
            orders: HashMap::new(),
            fills: HashMap::new(),
            activity: HashMap::new(),
            handles: Vec::new(),
            abort: CancellationToken::new(),
            retry_cancel: CancellationToken::new(),
            awaiting_open: false,
            restart_started: false,
            retired_rx: None,
        }
    }
}

struct Cadence {
    last: f64,
    interval: Option<f64>,
}

struct ReaderState {
    feeds: Vec<FeedState>,
    watermarks: HashMap<String, u64>,
    snapshots: HashMap<String, BookValue>,
    cadence: HashMap<String, Cadence>,
    waiting: HashMap<String, HashMap<u64, Arc<Notify>>>,
    next_waiter_id: u64,
    next_orders_rev: u64,
    rtt: f64,
    closed: bool,
}

impl ReaderState {
    fn new(feed_count: usize) -> Self {
        let mut feeds = Vec::with_capacity(feed_count);
        for _ in 0..feed_count {
            feeds.push(FeedState::new());
        }
        Self {
            feeds,
            watermarks: HashMap::new(),
            snapshots: HashMap::new(),
            cadence: HashMap::new(),
            waiting: HashMap::new(),
            next_waiter_id: 1,
            next_orders_rev: 1,
            rtt: 100.0,
            closed: false,
        }
    }

    fn alloc_waiter_id(&mut self) -> u64 {
        let id = self.next_waiter_id;
        self.next_waiter_id = self.next_waiter_id.wrapping_add(1).max(1);
        id
    }

    fn alloc_orders_rev(&mut self) -> u64 {
        let rev = self.next_orders_rev;
        self.next_orders_rev = self.next_orders_rev.wrapping_add(1).max(1);
        rev
    }

    fn notify_coin(&self, coin: &str) {
        if let Some(waiters) = self.waiting.get(coin) {
            for notify in waiters.values() {
                notify.notify_waiters();
            }
        }
    }
}

struct BookWaiterGuard {
    reader: Arc<CoreReader>,
    coin: String,
    waiter_id: u64,
    hedge_cancel: Option<CancellationToken>,
}

impl Drop for BookWaiterGuard {
    fn drop(&mut self) {
        if let Some(ref tok) = self.hedge_cancel {
            tok.cancel();
        }
        let mut st = self.reader.state.lock();
        if let Some(map) = st.waiting.get_mut(&self.coin) {
            map.remove(&self.waiter_id);
            if map.is_empty() {
                st.waiting.remove(&self.coin);
            }
        }
    }
}

/// In-process live HyperCore read model.
///
/// Maintains per-feed incremental L2 depth chains, monotonic watermarks across source
/// cutovers, compressed price/context patches, user account/order/fill state, speculative
/// ALO book projections, and delivery-race telemetry.
pub struct CoreReader {
    weak_self: Weak<CoreReader>,
    speculative: SpeculativeBooks,
    race: EventRace,
    runtime: Arc<dyn Runtime>,
    feeds: Vec<FeedMeta>,
    markets_list: Vec<String>,
    markets: HashSet<String>,
    users_list: Vec<String>,
    prices_enabled: bool,
    contexts_enabled: bool,
    stall_timeout_ms: u64,
    order_updates_enabled: bool,
    info: Option<Arc<dyn RequestTransport>>,
    reconcile_ms: u64,
    on_book: Option<OnBookCallback>,
    on_error: Option<OnErrorCallback>,
    lifetime: CancellationToken,
    state: Mutex<ReaderState>,
}

impl std::fmt::Debug for CoreReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreReader")
            .field("feeds", &self.feeds.len())
            .field("markets", &self.markets_list)
            .field("users", &self.users_list)
            .field("closed", &self.state.lock().closed)
            .finish()
    }
}

impl CoreReader {
    /// Create and subscribe a [`CoreReader`], resolving after feed confirmation according to
    /// `options.startup` (`All` or `First`).
    pub async fn create(options: CoreReaderOptions) -> Result<Arc<Self>> {
        let primary_name = options.name.unwrap_or_else(|| "primary".to_owned());
        let mut raw_sources: Vec<CoreSource> = Vec::with_capacity(1 + options.backups.len());
        raw_sources.push(CoreSource {
            name: primary_name,
            transport: options.transport,
            state_rx: options.state_rx,
        });
        raw_sources.extend(options.backups);

        let mut seen_names = HashSet::with_capacity(raw_sources.len());
        let mut seen_identities = HashSet::with_capacity(raw_sources.len());
        for src in &raw_sources {
            if !seen_names.insert(src.name.as_str())
                || !seen_identities.insert(src.transport.transport_identity())
            {
                return Err(HyperliquidError::validation("Expected distinct feeds"));
            }
        }

        let is_testnet = raw_sources[0].transport.is_testnet();
        if raw_sources
            .iter()
            .any(|s| s.transport.is_testnet() != is_testnet)
            || options
                .info
                .as_ref()
                .is_some_and(|info| info.is_testnet() != is_testnet)
        {
            return Err(HyperliquidError::validation("Mixed networks"));
        }

        let mut markets_set = IndexSet::new();
        for m in options.markets {
            markets_set.insert(m);
        }
        let markets_list: Vec<String> = markets_set.iter().cloned().collect();
        let markets: HashSet<String> = markets_set.into_iter().collect();

        let mut users_set = IndexSet::new();
        for u in options.users {
            let norm = normalize_address(&u)?;
            users_set.insert(norm);
        }
        let users_list: Vec<String> = users_set.into_iter().collect();

        if options.order_updates && users_list.len() != 1 {
            return Err(HyperliquidError::validation(
                "orderUpdates requires a dedicated single-user feed",
            ));
        }

        let runtime = options.runtime.unwrap_or_else(SystemRuntime::shared);
        let feed_count = raw_sources.len();

        let mut state_receivers: Vec<(usize, broadcast::Receiver<WebSocketConnectionState>)> =
            Vec::new();
        let mut feed_metas = Vec::with_capacity(feed_count);
        for (idx, src) in raw_sources.into_iter().enumerate() {
            if let Some(rx) = src.state_rx {
                state_receivers.push((idx, rx));
            }
            feed_metas.push(FeedMeta {
                name: src.name,
                transport: src.transport,
            });
        }

        let reader = Arc::new_cyclic(|weak: &Weak<CoreReader>| {
            let weak_for_spec = weak.clone();
            let speculative = SpeculativeBooks::new(
                Arc::new(move |coin: &str| {
                    weak_for_spec
                        .upgrade()
                        .and_then(|r| r.current(coin).map(|v| v.data))
                }),
                Some(Arc::clone(&runtime)),
            );
            let race = EventRace::new(Some(Arc::clone(&runtime)));
            CoreReader {
                weak_self: weak.clone(),
                speculative,
                race,
                runtime: Arc::clone(&runtime),
                feeds: feed_metas,
                markets_list,
                markets,
                users_list,
                prices_enabled: options.prices,
                contexts_enabled: options.contexts,
                stall_timeout_ms: options.stall_timeout_ms,
                order_updates_enabled: options.order_updates,
                info: options.info,
                reconcile_ms: options.reconcile_ms,
                on_book: options.on_book,
                on_error: options.on_error,
                lifetime: CancellationToken::new(),
                state: Mutex::new(ReaderState::new(feed_count)),
            }
        });

        // Attach connection-state watchers before subscribing so disconnects during startup are observed.
        for (idx, rx) in state_receivers {
            reader.spawn_state_watcher(idx, rx);
        }

        let startup_res = match options.startup {
            StartupMode::All => {
                let futs = (0..feed_count).map(|idx| {
                    let r = Arc::clone(&reader);
                    async move { (idx, r.start_feed(idx, 0).await) }
                });
                let results = join_all(futs).await;
                if results.iter().all(|(_, res)| res.is_err()) {
                    let first_err = results
                        .into_iter()
                        .find_map(|(_, res)| res.err())
                        .unwrap_or_else(|| HyperliquidError::transport("All feeds failed"));
                    Err(first_err)
                } else {
                    for (idx, res) in results {
                        if let Err(err) = res {
                            let is_initial_gen = reader.state.lock().feeds[idx].generation == 0;
                            if is_initial_gen {
                                reader.failed(idx, err);
                            }
                        }
                    }
                    Ok(())
                }
            }
            StartupMode::First => {
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(usize, Result<()>)>();
                for idx in 0..feed_count {
                    let r = Arc::clone(&reader);
                    let tx = tx.clone();
                    tokio::spawn(async move {
                        let res = r.start_feed(idx, 0).await;
                        if let Err(ref err) = res {
                            let should_fail = {
                                let st = r.state.lock();
                                !st.closed && st.feeds[idx].generation == 0
                            };
                            if should_fail {
                                r.failed(idx, clone_error_simple(err));
                            }
                        }
                        let _ = tx.send((idx, res));
                    });
                }
                drop(tx);

                let mut first_err: Option<HyperliquidError> = None;
                let mut succeeded = false;
                while let Some((_, res)) = rx.recv().await {
                    match res {
                        Ok(()) => {
                            succeeded = true;
                            break;
                        }
                        Err(err) => {
                            if first_err.is_none() {
                                first_err = Some(err);
                            }
                        }
                    }
                }
                if succeeded {
                    Ok(())
                } else {
                    Err(first_err.unwrap_or_else(|| {
                        HyperliquidError::transport("All feeds failed to start")
                    }))
                }
            }
        };

        if let Err(err) = startup_res {
            reader.close().await;
            return Err(err);
        }

        reader.schedule_reconcile();
        Ok(reader)
    }

    /// Access the speculative ALO order book engine attached to this reader.
    pub fn speculative(&self) -> &SpeculativeBooks {
        &self.speculative
    }

    /// Access the multi-source delivery race telemetry tracker.
    pub fn race(&self) -> &EventRace {
        &self.race
    }

    /// Latest confirmed [`BookValue`] for `coin`, if available.
    pub fn book(&self, coin: &str) -> Option<BookValue> {
        self.current(coin)
    }

    /// Wait for a confirmed [`BookValue`] satisfying `options` (`max_age_ms`, `after_time`),
    /// launching a cadence-aware REST `l2Book` hedge when `info` is configured.
    pub async fn book_fresh(&self, coin: &str, options: BookReadOptions) -> Result<BookValue> {
        if options
            .cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(HyperliquidError::transport("Request aborted"));
        }

        if self.state.lock().closed || !self.markets.contains(coin) {
            return Err(HyperliquidError::transport(
                "Reader closed or market not tracked",
            ));
        }

        let acceptable = |val: &BookValue| -> bool {
            let after_ok = options
                .after_time
                .map_or(true, |after| val.time > after);
            let age_ok = options.max_age_ms.map_or(true, |max_age| {
                (i128::from(self.runtime.now_ms()) - i128::from(val.time)) <= i128::from(max_age)
            });
            after_ok && age_ok
        };

        if let Some(cached) = self.current(coin) {
            if acceptable(&cached) {
                return Ok(cached);
            }
        }

        let Some(arc_self) = self.weak_self.upgrade() else {
            return Err(HyperliquidError::transport("Reader closed"));
        };

        let notify = Arc::new(Notify::new());
        let (waiter_id, hedge_delay_ms) = {
            let mut st = self.state.lock();
            if st.closed {
                return Err(HyperliquidError::transport("Reader closed"));
            }
            let wid = st.alloc_waiter_id();
            st.waiting
                .entry(coin.to_owned())
                .or_default()
                .insert(wid, Arc::clone(&notify));

            let delay = if self.info.is_some() {
                let remaining = st
                    .cadence
                    .get(coin)
                    .and_then(|c| c.interval.map(|iv| c.last + iv - self.runtime.monotonic_ms()))
                    .unwrap_or(0.0);
                if remaining > 0.0 && remaining < st.rtt {
                    let max_wait = (options.timeout_ms as f64 - st.rtt).max(0.0);
                    (remaining + 5.0).min(max_wait).max(0.0) as u64
                } else {
                    0
                }
            } else {
                0
            };
            (wid, delay)
        };

        let hedge_cancel = self.info.as_ref().map(|_| CancellationToken::new());
        let last_cause: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let _guard = BookWaiterGuard {
            reader: Arc::clone(&arc_self),
            coin: coin.to_owned(),
            waiter_id,
            hedge_cancel: hedge_cancel.clone(),
        };

        // Re-check after registering waiter so no concurrent notification is missed.
        if let Some(cached) = self.current(coin) {
            if acceptable(&cached) {
                return Ok(cached);
            }
        }

        if let Some(tok) = hedge_cancel {
            let r = Arc::clone(&arc_self);
            let coin_owned = coin.to_owned();
            let cause_slot = Arc::clone(&last_cause);
            tokio::spawn(async move {
                if hedge_delay_ms > 0 && !delay_ms(hedge_delay_ms, Some(&tok)).await {
                    return;
                }
                if tok.is_cancelled() {
                    return;
                }
                if let Err(err) = r.refresh_coin(&coin_owned, Some(tok)).await {
                    *cause_slot.lock() = Some(err.to_string());
                }
            });
        }

        let deadline = tokio::time::sleep(Duration::from_millis(options.timeout_ms));
        tokio::pin!(deadline);

        loop {
            let notified = notify.notified();
            tokio::pin!(notified);

            if self.state.lock().closed {
                return Err(HyperliquidError::transport("Reader closed"));
            }
            if let Some(val) = self.current(coin) {
                if acceptable(&val) {
                    return Ok(val);
                }
            }

            tokio::select! {
                biased;
                _ = async {
                    match options.cancel.as_ref() {
                        Some(tok) => tok.cancelled().await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    return Err(HyperliquidError::transport("Request aborted"));
                }
                _ = &mut notified => {
                    if self.state.lock().closed {
                        return Err(HyperliquidError::transport("Reader closed"));
                    }
                    if let Some(val) = self.current(coin) {
                        if acceptable(&val) {
                            return Ok(val);
                        }
                    }
                }
                _ = &mut deadline => {
                    if let Some(val) = self.current(coin) {
                        if acceptable(&val) {
                            return Ok(val);
                        }
                    }
                    let msg = match last_cause.lock().as_deref() {
                        Some(c) => format!("No fresh book before deadline: {c}"),
                        None => "No fresh book before deadline".to_owned(),
                    };
                    return Err(HyperliquidError::transport(msg));
                }
            }
        }
    }

    /// Latest BBO event for `coin`.
    pub fn bbo(&self, coin: &str) -> Option<CoreValue<BboEvent>> {
        let st = self.state.lock();
        let wm = st
            .watermarks
            .get(&format!("bbo:{coin}"))
            .copied()
            .unwrap_or(0);
        let mut best: Option<&CoreValue<BboEvent>> = None;
        for feed in &st.feeds {
            let Some(next) = feed.bbo.get(coin) else {
                continue;
            };
            let take = match best {
                None => true,
                Some(cur) => next.time.unwrap_or(0) > cur.time.unwrap_or(0),
            };
            if take {
                best = Some(next);
            }
        }
        let val = best?;
        if val.time.is_some_and(|t| t < wm) {
            return None;
        }
        Some(val.clone())
    }

    /// Latest merged `fastAssetCtxs` price entry for `coin`.
    pub fn prices(&self, coin: &str) -> Option<CoreValue<FastAssetCtx>> {
        let st = self.state.lock();
        let now = self.runtime.monotonic_ms();
        let mut best: Option<&CoreValue<FastAssetCtx>> = None;
        let mut last = f64::NEG_INFINITY;
        for feed in &st.feeds {
            let Some(next) = feed.prices.get(coin) else {
                continue;
            };
            let at = feed.activity.get("price").copied().unwrap_or(f64::NEG_INFINITY);
            if best.is_none() || (at > last && now - last >= self.stall_timeout_ms as f64) {
                best = Some(next);
                last = at;
            }
        }
        best.cloned()
    }

    /// Latest mark price for `coin` from `fastAssetCtxs`.
    pub fn mark_price(&self, coin: &str) -> Option<String> {
        self.prices(coin).and_then(|v| v.data.mark_px)
    }

    /// Latest mid price for `coin` from `fastAssetCtxs` (`None` if absent or explicitly `null`).
    pub fn mid_price(&self, coin: &str) -> Option<String> {
        self.prices(coin).and_then(|v| v.data.mid_px)
    }

    /// Latest merged compressed perpetual asset context (`pac`) for `(dex, index)`.
    pub fn perp_context(&self, dex: &str, index: usize) -> Option<CoreValue<Value>> {
        let st = self.state.lock();
        let now = self.runtime.monotonic_ms();
        let key = (dex.to_owned(), index);
        let mut best: Option<&CoreValue<Value>> = None;
        let mut last = f64::NEG_INFINITY;
        for feed in &st.feeds {
            let Some(next) = feed.perp_ctx.get(&key) else {
                continue;
            };
            let at = feed.activity.get("perp").copied().unwrap_or(f64::NEG_INFINITY);
            if best.is_none() || (at > last && now - last >= self.stall_timeout_ms as f64) {
                best = Some(next);
                last = at;
            }
        }
        best.cloned()
    }

    /// Latest merged compressed spot asset context (`sac`) for `coin`.
    pub fn spot_context(&self, coin: &str) -> Option<CoreValue<Value>> {
        let st = self.state.lock();
        let now = self.runtime.monotonic_ms();
        let mut best: Option<&CoreValue<Value>> = None;
        let mut last = f64::NEG_INFINITY;
        for feed in &st.feeds {
            let Some(next) = feed.spot_ctx.get(coin) else {
                continue;
            };
            let at = feed.activity.get("spot").copied().unwrap_or(f64::NEG_INFINITY);
            if best.is_none() || (at > last && now - last >= self.stall_timeout_ms as f64) {
                best = Some(next);
                last = at;
            }
        }
        best.cloned()
    }

    /// Latest `clearinghouseState` for `user`.
    pub fn account(&self, user: &str) -> Option<CoreValue<ClearinghouseStateResponse>> {
        let key_user = user.to_ascii_lowercase();
        let st = self.state.lock();
        let wm = st
            .watermarks
            .get(&format!("account:{key_user}"))
            .copied()
            .unwrap_or(0);
        let mut best: Option<&CoreValue<ClearinghouseStateResponse>> = None;
        for feed in &st.feeds {
            let Some(next) = feed.accounts.get(&key_user) else {
                continue;
            };
            let take = match best {
                None => true,
                Some(cur) => next.time.unwrap_or(0) > cur.time.unwrap_or(0),
            };
            if take {
                best = Some(next);
            }
        }
        let val = best?;
        if val.time.is_some_and(|t| t < wm) {
            return None;
        }
        Some(val.clone())
    }

    /// Latest perpetual `asset_positions` for `user`.
    pub fn positions(&self, user: &str) -> Option<Vec<AssetPosition>> {
        self.account(user).map(|v| v.data.asset_positions)
    }

    /// Latest open orders snapshot (and merged `orderUpdates`, when enabled) for `user`.
    pub fn open_orders(&self, user: &str) -> Option<CoreValue<Vec<OpenOrder>>> {
        let key_user = user.to_ascii_lowercase();
        let st = self.state.lock();
        for feed in &st.feeds {
            if let Some((_, val)) = feed.orders.get(&key_user) {
                return Some(val.clone());
            }
        }
        None
    }

    /// Latest deduplicated fills ring (up to 2000 fills) for `user`.
    pub fn fills(&self, user: &str) -> Option<CoreValue<Vec<UserFill>>> {
        let key_user = user.to_ascii_lowercase();
        let st = self.state.lock();
        for feed in &st.feeds {
            if let Some(val) = feed.fills.get(&key_user) {
                return Some(val.clone());
            }
        }
        None
    }

    /// Ingest a complete, confirmed book snapshot from an external trusted source (e.g. a
    /// local node feed, regional relay, or REST `info` snapshot).
    ///
    /// Returns `Ok(false)` when closed, market is untracked, timestamp is > 1000ms in the
    /// future, or timestamp is behind the current watermark; returns `Err` when the book fails
    /// [`snapshot`] validation.
    pub fn ingest_book(&self, source: impl Into<String>, book: CoreBook) -> Result<bool> {
        let source = source.into();
        let coin = book.coin.clone();
        let now = self.runtime.now_ms();

        let (key, pre_wm) = {
            let st = self.state.lock();
            if st.closed
                || !self.markets.contains(&coin)
                || i128::from(book.time) > i128::from(now) + 1000
            {
                return Ok(false);
            }
            let key = format!("book:{coin}");
            let wm = st.watermarks.get(&key).copied();
            if wm.is_some_and(|w| book.time < w) {
                return Ok(false);
            }
            (key, wm)
        };

        let data = snapshot(book)?;

        // Reconcile speculative prediction before advancing confirmed state.
        self.speculative.reconcile(&data);

        let received_at = self.runtime.now_ms();
        let value = BookValue {
            data: data.clone(),
            source: source.clone(),
            time: data.time,
            received_at,
        };

        let should_publish = {
            let mut st = self.state.lock();
            if st.closed {
                return Ok(false);
            }
            let cur_wm = st.watermarks.get(&key).copied();
            if cur_wm.is_some_and(|w| data.time < w) {
                return Ok(false);
            }
            let advanced = cur_wm.map_or(true, |w| data.time > w)
                && pre_wm.map_or(true, |w| data.time > w);
            st.watermarks.insert(key, data.time);
            st.snapshots.insert(coin.clone(), value.clone());
            // Never rebase an incremental WS chain onto a different publication time.
            if source == "info" {
                for feed in &mut st.feeds {
                    if feed.books.get(&coin).is_some_and(|b| b.time == data.time) {
                        feed.books.insert(coin.clone(), data.clone());
                    }
                }
            }
            st.notify_coin(&coin);
            advanced
        };

        if should_publish {
            self.publish(&value);
        }
        Ok(true)
    }

    /// Close the reader, aborting reconciliation/waiters and unsubscribing only the handles
    /// opened by this reader.
    pub async fn close(&self) {
        let already_closed = {
            let mut st = self.state.lock();
            if st.closed {
                true
            } else {
                st.closed = true;
                st.snapshots.clear();
                for waiters in st.waiting.values() {
                    for notify in waiters.values() {
                        notify.notify_waiters();
                    }
                }
                false
            }
        };
        if already_closed {
            return;
        }
        self.lifetime.cancel();

        let futs = (0..self.feeds.len()).map(|idx| self.reset_feed_async(idx, ResetReason::Disconnected));
        join_all(futs).await;
    }

    // =========================================================================
    // Internal Helpers
    // =========================================================================

    fn current(&self, coin: &str) -> Option<BookValue> {
        let st = self.state.lock();
        self.current_locked(&st, coin)
    }

    fn current_locked(&self, st: &ReaderState, coin: &str) -> Option<BookValue> {
        let key = format!("book:{coin}");
        let wm = st.watermarks.get(&key).copied().unwrap_or(0);

        let mut ws: Option<&BookValue> = None;
        for feed in &st.feeds {
            let Some(next) = feed.book_values.get(coin) else {
                continue;
            };
            if ws.map_or(true, |cur| next.time > cur.time) {
                ws = Some(next);
            }
        }
        let ws = ws.filter(|v| v.time >= wm);

        if let Some(info) = st.snapshots.get(coin) {
            if info.time >= wm && ws.map_or(true, |w| info.time >= w.time) {
                return Some(info.clone());
            }
        }
        ws.cloned()
    }

    fn is_live(&self, feed_idx: usize, generation: u64) -> bool {
        let st = self.state.lock();
        !st.closed && st.feeds[feed_idx].generation == generation
    }

    fn publish(&self, value: &BookValue) {
        let Some(ref cb) = self.on_book else {
            return;
        };
        if let Err(panic_payload) = catch_unwind(AssertUnwindSafe(|| cb(value))) {
            let msg = panic_message(&panic_payload);
            let err = HyperliquidError::general(format!("on_book listener panicked: {msg}"));
            self.emit_error(&err, &value.source);
        }
    }

    fn emit_error(&self, err: &HyperliquidError, source: &str) {
        if let Some(ref cb) = self.on_error {
            let _ = catch_unwind(AssertUnwindSafe(|| cb(err, source)));
        }
    }

    fn failed(&self, feed_idx: usize, err: HyperliquidError) {
        let source_name = self.feeds[feed_idx].name.clone();
        self.trigger_reset(feed_idx, ResetReason::Failure);
        self.emit_error(&err, &source_name);
    }

    fn trigger_reset(&self, feed_idx: usize, reason: ResetReason) {
        let (generation, handles, retry_cancel, retired_tx) =
            self.prepare_reset(feed_idx, reason);
        let Some(arc_self) = self.weak_self.upgrade() else {
            return;
        };
        tokio::spawn(async move {
            arc_self
                .finish_reset(feed_idx, generation, reason, handles, retry_cancel, retired_tx)
                .await;
        });
    }

    async fn reset_feed_async(&self, feed_idx: usize, reason: ResetReason) {
        let (generation, handles, retry_cancel, retired_tx) =
            self.prepare_reset(feed_idx, reason);
        self.finish_reset(feed_idx, generation, reason, handles, retry_cancel, retired_tx)
            .await;
    }

    /// Synchronously clears feed state and bumps generation so concurrent readers immediately
    /// observe invalidated state (matching TS synchronous prefix of `reset()`).
    fn prepare_reset(
        &self,
        feed_idx: usize,
        reason: ResetReason,
    ) -> (
        u64,
        Vec<Arc<Subscription>>,
        CancellationToken,
        watch::Sender<bool>,
    ) {
        let (generation, handles, retry_cancel, retired_tx) = {
            let mut st = self.state.lock();
            let feed = &mut st.feeds[feed_idx];
            feed.generation = feed.generation.wrapping_add(1);
            let generation = feed.generation;
            feed.retry_cancel.cancel();
            feed.retry_cancel = CancellationToken::new();
            feed.awaiting_open = reason == ResetReason::Reconnecting;
            feed.restart_started = false;
            feed.books.clear();
            feed.book_values.clear();
            feed.bbo.clear();
            feed.prices.clear();
            feed.perp_ctx.clear();
            feed.spot_ctx.clear();
            feed.accounts.clear();
            feed.orders.clear();
            feed.fills.clear();
            feed.activity.clear();
            feed.abort.cancel();
            let handles = std::mem::take(&mut feed.handles);
            let (retired_tx, retired_rx) = watch::channel(false);
            feed.retired_rx = Some(retired_rx);
            let retry_cancel = feed.retry_cancel.clone();
            st.cadence.clear();
            (generation, handles, retry_cancel, retired_tx)
        };

        self.speculative.clear();
        (generation, handles, retry_cancel, retired_tx)
    }

    async fn finish_reset(
        &self,
        feed_idx: usize,
        generation: u64,
        reason: ResetReason,
        handles: Vec<Arc<Subscription>>,
        retry_cancel: CancellationToken,
        retired_tx: watch::Sender<bool>,
    ) {
        if reason != ResetReason::Disconnected {
            if let Some(arc_self) = self.weak_self.upgrade() {
                let timer_cancel = retry_cancel.clone();
                tokio::spawn(async move {
                    if delay_ms(500, Some(&timer_cancel)).await {
                        arc_self.trigger_restart_if_pending(feed_idx, generation);
                    }
                });
            }
        }

        if !handles.is_empty() {
            let _ = join_all(handles.iter().map(|h| h.unsubscribe())).await;
        }
        let _ = retired_tx.send(true);
    }

    fn trigger_restart_if_pending(&self, feed_idx: usize, generation: u64) {
        let retired_rx = {
            let mut st = self.state.lock();
            if st.closed {
                return;
            }
            let feed = &mut st.feeds[feed_idx];
            if feed.generation != generation || feed.restart_started {
                return;
            }
            feed.restart_started = true;
            feed.awaiting_open = false;
            feed.retry_cancel.cancel();
            feed.retired_rx.clone()
        };

        let Some(arc_self) = self.weak_self.upgrade() else {
            return;
        };
        tokio::spawn(async move {
            if let Some(mut rx) = retired_rx {
                while !*rx.borrow() {
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            }
            if !arc_self.is_live(feed_idx, generation) {
                return;
            }
            if let Err(err) = arc_self.start_feed(feed_idx, generation).await {
                if arc_self.is_live(feed_idx, generation) {
                    arc_self.failed(feed_idx, err);
                }
            }
        });
    }

    fn spawn_state_watcher(
        self: &Arc<Self>,
        feed_idx: usize,
        mut rx: broadcast::Receiver<WebSocketConnectionState>,
    ) {
        let weak = Arc::downgrade(self);
        let lifetime = self.lifetime.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = lifetime.cancelled() => break,
                    recv = rx.recv() => {
                        let Some(reader) = weak.upgrade() else {
                            break;
                        };
                        match recv {
                            Ok(WebSocketConnectionState::Connected) => {
                                let maybe_gen = {
                                    let st = reader.state.lock();
                                    let feed = &st.feeds[feed_idx];
                                    if !st.closed && feed.awaiting_open && !feed.restart_started {
                                        Some(feed.generation)
                                    } else {
                                        None
                                    }
                                };
                                if let Some(gen) = maybe_gen {
                                    reader.trigger_restart_if_pending(feed_idx, gen);
                                }
                            }
                            Ok(WebSocketConnectionState::Reconnecting) => {
                                reader.trigger_reset(feed_idx, ResetReason::Reconnecting);
                            }
                            Ok(WebSocketConnectionState::Disconnected) => {
                                reader.trigger_reset(feed_idx, ResetReason::Disconnected);
                            }
                            Ok(WebSocketConnectionState::Connecting) => {}
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                reader.trigger_reset(feed_idx, ResetReason::Reconnecting);
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        });
    }

    fn attach_handle_if_live(
        &self,
        feed_idx: usize,
        generation: u64,
        handle: Arc<Subscription>,
    ) -> bool {
        let mut st = self.state.lock();
        if st.closed || st.feeds[feed_idx].generation != generation {
            return false;
        }
        st.feeds[feed_idx].handles.push(handle);
        true
    }

    async fn start_feed(self: &Arc<Self>, feed_idx: usize, generation: u64) -> Result<()> {
        let abort_tok = {
            let mut st = self.state.lock();
            if st.closed || st.feeds[feed_idx].generation != generation {
                return Err(HyperliquidError::transport(
                    "Feed closed before subscriptions were confirmed",
                ));
            }
            let tok = CancellationToken::new();
            st.feeds[feed_idx].abort = tok.clone();
            tok
        };

        let transport = Arc::clone(&self.feeds[feed_idx].transport);
        let source_name = self.feeds[feed_idx].name.clone();

        let make_opts = || {
            let weak_err = Arc::downgrade(self);
            let weak_dec = Arc::downgrade(self);
            SubscribeOptions {
                cancel: Some(abort_tok.clone()),
                on_error: Some(Arc::new(move |err: &HyperliquidError| {
                    if let Some(r) = weak_err.upgrade() {
                        if r.is_live(feed_idx, generation) {
                            r.failed(feed_idx, clone_error_simple(err));
                        }
                    }
                })),
                on_decode_error: Some(Arc::new(move |err: &HyperliquidError| {
                    if let Some(r) = weak_dec.upgrade() {
                        if r.is_live(feed_idx, generation) {
                            r.failed(feed_idx, clone_error_simple(err));
                        }
                    }
                })),
            }
        };

        let mut pending: FuturesUnordered<tokio::task::JoinHandle<Result<()>>> =
            FuturesUnordered::new();

        let spawn_sub = |pending: &mut FuturesUnordered<tokio::task::JoinHandle<Result<()>>>,
                         channel: &'static str,
                         payload: Value,
                         listener: SubscriptionListener| {
            let r = Arc::clone(self);
            let t = Arc::clone(&transport);
            let opts = make_opts();
            pending.push(tokio::spawn(async move {
                let handle = t.subscribe(channel, payload, listener, opts).await?;
                let handle = Arc::new(handle);
                if !r.attach_handle_if_live(feed_idx, generation, Arc::clone(&handle)) {
                    let _ = handle.unsubscribe().await;
                }
                Ok(())
            }));
        };

        // 1. Markets: `bbo` + `l2`
        for coin in &self.markets_list {
            // bbo
            {
                let weak = Arc::downgrade(self);
                let expected_coin = coin.clone();
                let src = source_name.clone();
                let listener: SubscriptionListener = Arc::new(move |val: Value| {
                    let Some(r) = weak.upgrade() else { return };
                    if !r.is_live(feed_idx, generation) {
                        return;
                    }
                    if val.get("coin").and_then(Value::as_str) != Some(expected_coin.as_str()) {
                        return;
                    }
                    let Some(t) = extract_valid_exchange_time(&val, "time", r.runtime.now_ms())
                    else {
                        r.failed(
                            feed_idx,
                            HyperliquidError::validation("Invalid exchange time"),
                        );
                        return;
                    };
                    let Ok(event) = serde_json::from_value::<BboEvent>(val) else {
                        return;
                    };
                    if let Ok(event_id) =
                        serde_json::to_string(&("bbo", &expected_coin, event.time, &event.bbo))
                    {
                        r.race.record(&src, &event_id, Some(t as i64));
                    }
                    let now = r.runtime.now_ms();
                    let mut st = r.state.lock();
                    if st.closed || st.feeds[feed_idx].generation != generation {
                        return;
                    }
                    if st.feeds[feed_idx]
                        .bbo
                        .get(&expected_coin)
                        .and_then(|p| p.time)
                        .is_some_and(|prev_t| t < prev_t)
                    {
                        return;
                    }
                    let wm_key = format!("bbo:{expected_coin}");
                    let wm = st.watermarks.get(&wm_key).copied().unwrap_or(0).max(t);
                    st.watermarks.insert(wm_key, wm);
                    st.feeds[feed_idx].bbo.insert(
                        expected_coin.clone(),
                        CoreValue {
                            data: event,
                            source: src.clone(),
                            time: Some(t),
                            received_at: now,
                        },
                    );
                });
                spawn_sub(
                    &mut pending,
                    "bbo",
                    json!({ "type": "bbo", "coin": coin }),
                    listener,
                );
            }

            // l2
            {
                let weak = Arc::downgrade(self);
                let expected_coin = coin.clone();
                let src = source_name.clone();
                let listener: SubscriptionListener = Arc::new(move |val: Value| {
                    let Some(r) = weak.upgrade() else { return };
                    if !r.is_live(feed_idx, generation) {
                        return;
                    }
                    if let Err(err) = r.handle_l2_frame(feed_idx, generation, &src, &expected_coin, val) {
                        if r.is_live(feed_idx, generation) {
                            r.failed(feed_idx, err);
                        }
                    }
                });
                spawn_sub(
                    &mut pending,
                    "l2",
                    json!({ "type": "l2", "c": coin, "s": null, "m": null }),
                    listener,
                );
            }
        }

        // 2. Compressed `fastAssetCtxs`
        if self.prices_enabled {
            let weak = Arc::downgrade(self);
            let src = source_name.clone();
            let listener: SubscriptionListener = Arc::new(move |val: Value| {
                let Some(r) = weak.upgrade() else { return };
                if !r.is_live(feed_idx, generation) {
                    return;
                }
                let Some(b64) = val.as_str() else {
                    r.failed(
                        feed_idx,
                        HyperliquidError::transport("Invalid fastAssetCtxs payload"),
                    );
                    return;
                };
                let decoded = match decompress_raw_deflate_value(b64) {
                    Ok(v) => v,
                    Err(err) => {
                        r.failed(feed_idx, err);
                        return;
                    }
                };
                let Some(map) = decoded.as_object() else {
                    r.failed(
                        feed_idx,
                        HyperliquidError::transport("Invalid fastAssetCtxs payload"),
                    );
                    return;
                };
                let mono = r.runtime.monotonic_ms();
                let now = r.runtime.now_ms();
                let mut st = r.state.lock();
                if st.closed || st.feeds[feed_idx].generation != generation {
                    return;
                }
                let feed = &mut st.feeds[feed_idx];
                feed.activity.insert("price", mono);
                for (coin, delta_val) in map {
                    let Some(delta_obj) = delta_val.as_object() else {
                        continue;
                    };
                    if delta_obj.is_empty() {
                        continue;
                    }
                    let mut merged = feed
                        .prices
                        .get(coin)
                        .map(|v| v.data.clone())
                        .unwrap_or_default();
                    if let Some(mark_val) = delta_obj.get("markPx") {
                        merged.mark_px = mark_val.as_str().map(ToOwned::to_owned);
                    }
                    if let Some(mid_val) = delta_obj.get("midPx") {
                        merged.mid_px = mid_val.as_str().map(ToOwned::to_owned);
                    }
                    feed.prices.insert(
                        coin.clone(),
                        CoreValue {
                            data: merged,
                            source: src.clone(),
                            time: None,
                            received_at: now,
                        },
                    );
                }
            });
            spawn_sub(
                &mut pending,
                "fastAssetCtxs",
                json!({ "type": "fastAssetCtxs" }),
                listener,
            );
        }

        // 3. Optional compressed `pac` & `sac`
        if self.contexts_enabled {
            // pac
            {
                let weak = Arc::downgrade(self);
                let src = source_name.clone();
                let listener: SubscriptionListener = Arc::new(move |val: Value| {
                    let Some(r) = weak.upgrade() else { return };
                    if !r.is_live(feed_idx, generation) {
                        return;
                    }
                    let Some(b64) = val.as_str() else {
                        r.failed(feed_idx, HyperliquidError::transport("Invalid pac payload"));
                        return;
                    };
                    let decoded = match decompress_raw_deflate_value(b64) {
                        Ok(v) => v,
                        Err(err) => {
                            r.failed(feed_idx, err);
                            return;
                        }
                    };
                    let Some(entries) = decoded.as_array() else {
                        r.failed(feed_idx, HyperliquidError::transport("Invalid pac payload"));
                        return;
                    };
                    let mono = r.runtime.monotonic_ms();
                    let now = r.runtime.now_ms();
                    let mut st = r.state.lock();
                    if st.closed || st.feeds[feed_idx].generation != generation {
                        return;
                    }
                    let feed = &mut st.feeds[feed_idx];
                    feed.activity.insert("perp", mono);
                    for entry in entries {
                        let Some(pair) = entry.as_array() else {
                            continue;
                        };
                        if pair.len() != 2 {
                            continue;
                        }
                        let Some(dex) = pair[0].as_str() else {
                            continue;
                        };
                        let Some(list) = pair[1].as_array() else {
                            continue;
                        };
                        for (index, delta_val) in list.iter().enumerate() {
                            let Some(delta_obj) = delta_val.as_object() else {
                                continue;
                            };
                            if delta_obj.is_empty() {
                                continue;
                            }
                            let key = (dex.to_owned(), index);
                            let mut merged = feed
                                .perp_ctx
                                .get(&key)
                                .and_then(|v| v.data.as_object().cloned())
                                .unwrap_or_else(Map::new);
                            for (k, v) in delta_obj {
                                merged.insert(k.clone(), v.clone());
                            }
                            feed.perp_ctx.insert(
                                key,
                                CoreValue {
                                    data: Value::Object(merged),
                                    source: src.clone(),
                                    time: None,
                                    received_at: now,
                                },
                            );
                        }
                    }
                });
                spawn_sub(&mut pending, "pac", json!({ "type": "pac" }), listener);
            }

            // sac
            {
                let weak = Arc::downgrade(self);
                let src = source_name.clone();
                let listener: SubscriptionListener = Arc::new(move |val: Value| {
                    let Some(r) = weak.upgrade() else { return };
                    if !r.is_live(feed_idx, generation) {
                        return;
                    }
                    let Some(b64) = val.as_str() else {
                        r.failed(feed_idx, HyperliquidError::transport("Invalid sac payload"));
                        return;
                    };
                    let decoded = match decompress_raw_deflate_value(b64) {
                        Ok(v) => v,
                        Err(err) => {
                            r.failed(feed_idx, err);
                            return;
                        }
                    };
                    let Some(map) = decoded.as_object() else {
                        r.failed(feed_idx, HyperliquidError::transport("Invalid sac payload"));
                        return;
                    };
                    let mono = r.runtime.monotonic_ms();
                    let now = r.runtime.now_ms();
                    let mut st = r.state.lock();
                    if st.closed || st.feeds[feed_idx].generation != generation {
                        return;
                    }
                    let feed = &mut st.feeds[feed_idx];
                    feed.activity.insert("spot", mono);
                    for (coin, delta_val) in map {
                        let Some(delta_obj) = delta_val.as_object() else {
                            continue;
                        };
                        if delta_obj.is_empty() {
                            continue;
                        }
                        let mut merged = feed
                            .spot_ctx
                            .get(coin)
                            .and_then(|v| v.data.as_object().cloned())
                            .unwrap_or_else(Map::new);
                        for (k, v) in delta_obj {
                            merged.insert(k.clone(), v.clone());
                        }
                        feed.spot_ctx.insert(
                            coin.clone(),
                            CoreValue {
                                data: Value::Object(merged),
                                source: src.clone(),
                                time: None,
                                received_at: now,
                            },
                        );
                    }
                });
                spawn_sub(&mut pending, "sac", json!({ "type": "sac" }), listener);
            }
        }

        // 4. Per-user channels
        for user in &self.users_list {
            // clearinghouseState
            {
                let weak = Arc::downgrade(self);
                let expected_user = user.clone();
                let src = source_name.clone();
                let listener: SubscriptionListener = Arc::new(move |val: Value| {
                    let Some(r) = weak.upgrade() else { return };
                    if !r.is_live(feed_idx, generation) {
                        return;
                    }
                    if val.get("dex").and_then(Value::as_str).unwrap_or("") != "" {
                        return;
                    }
                    let Some(evt_user) = val.get("user").and_then(Value::as_str) else {
                        return;
                    };
                    if !evt_user.eq_ignore_ascii_case(&expected_user) {
                        return;
                    }
                    let Some(ch_val) = val.get("clearinghouseState") else {
                        return;
                    };
                    let Some(t) = extract_valid_exchange_time(ch_val, "time", r.runtime.now_ms())
                    else {
                        r.failed(
                            feed_idx,
                            HyperliquidError::validation("Invalid exchange time"),
                        );
                        return;
                    };
                    let Ok(ch) = serde_json::from_value::<ClearinghouseStateResponse>(ch_val.clone())
                    else {
                        return;
                    };
                    let now = r.runtime.now_ms();
                    let mut st = r.state.lock();
                    if st.closed || st.feeds[feed_idx].generation != generation {
                        return;
                    }
                    if st.feeds[feed_idx]
                        .accounts
                        .get(&expected_user)
                        .and_then(|p| p.time)
                        .is_some_and(|prev_t| t < prev_t)
                    {
                        return;
                    }
                    let wm_key = format!("account:{expected_user}");
                    let wm = st.watermarks.get(&wm_key).copied().unwrap_or(0).max(t);
                    st.watermarks.insert(wm_key, wm);
                    st.feeds[feed_idx].accounts.insert(
                        expected_user.clone(),
                        CoreValue {
                            data: ch,
                            source: src.clone(),
                            time: Some(t),
                            received_at: now,
                        },
                    );
                });
                spawn_sub(
                    &mut pending,
                    "clearinghouseState",
                    json!({ "type": "clearinghouseState", "user": user, "dex": "" }),
                    listener,
                );
            }

            // openOrders
            {
                let weak = Arc::downgrade(self);
                let expected_user = user.clone();
                let src = source_name.clone();
                let listener: SubscriptionListener = Arc::new(move |val: Value| {
                    let Some(r) = weak.upgrade() else { return };
                    if !r.is_live(feed_idx, generation) {
                        return;
                    }
                    if val.get("dex").and_then(Value::as_str).unwrap_or("") != "" {
                        return;
                    }
                    let Some(evt_user) = val.get("user").and_then(Value::as_str) else {
                        return;
                    };
                    if !evt_user.eq_ignore_ascii_case(&expected_user) {
                        return;
                    }
                    let Some(orders_val) = val.get("orders") else {
                        return;
                    };
                    let Ok(orders) = serde_json::from_value::<Vec<OpenOrder>>(orders_val.clone())
                    else {
                        return;
                    };
                    let now = r.runtime.now_ms();
                    let mut st = r.state.lock();
                    if st.closed || st.feeds[feed_idx].generation != generation {
                        return;
                    }
                    let rev = st.alloc_orders_rev();
                    st.feeds[feed_idx].orders.insert(
                        expected_user.clone(),
                        (
                            rev,
                            CoreValue {
                                data: orders,
                                source: src.clone(),
                                time: None,
                                received_at: now,
                            },
                        ),
                    );
                });
                spawn_sub(
                    &mut pending,
                    "openOrders",
                    json!({ "type": "openOrders", "user": user, "dex": "" }),
                    listener,
                );
            }

            // optional orderUpdates (single-user dedicated feed only)
            if self.order_updates_enabled {
                let weak = Arc::downgrade(self);
                let expected_user = user.clone();
                let src = source_name.clone();
                let listener: SubscriptionListener = Arc::new(move |val: Value| {
                    let Some(r) = weak.upgrade() else { return };
                    if !r.is_live(feed_idx, generation) {
                        return;
                    }
                    let Ok(updates) = serde_json::from_value::<OrderUpdatesEvent>(val) else {
                        return;
                    };
                    let now = r.runtime.now_ms();
                    let mut st = r.state.lock();
                    if st.closed || st.feeds[feed_idx].generation != generation {
                        return;
                    }
                    let Some((_, prior)) = st.feeds[feed_idx].orders.get(&expected_user) else {
                        return;
                    };
                    let mut map: IndexMap<u64, OpenOrder> = prior
                        .data
                        .iter()
                        .map(|o| (o.oid, o.clone()))
                        .collect();
                    for item in updates {
                        let coin = &item.order.coin;
                        if item.status == OrderProcessingStatus::Open
                            && !coin.contains(':')
                            && !coin.starts_with('@')
                            && !coin.contains('/')
                        {
                            map.insert(
                                item.order.oid,
                                OpenOrder {
                                    coin: item.order.coin,
                                    side: item.order.side,
                                    limit_px: item.order.limit_px,
                                    sz: item.order.sz,
                                    oid: item.order.oid,
                                    timestamp: item.order.timestamp,
                                    orig_sz: item.order.orig_sz,
                                    cloid: item.order.cloid,
                                    reduce_only: item.order.reduce_only,
                                },
                            );
                        } else {
                            map.shift_remove(&item.order.oid);
                        }
                    }
                    let rev = st.alloc_orders_rev();
                    st.feeds[feed_idx].orders.insert(
                        expected_user.clone(),
                        (
                            rev,
                            CoreValue {
                                data: map.into_values().collect(),
                                source: src.clone(),
                                time: None,
                                received_at: now,
                            },
                        ),
                    );
                });
                spawn_sub(
                    &mut pending,
                    "orderUpdates",
                    json!({ "type": "orderUpdates", "user": user }),
                    listener,
                );
            }

            // userFills (2000-fill deduped ring)
            {
                let weak = Arc::downgrade(self);
                let expected_user = user.clone();
                let src = source_name.clone();
                let listener: SubscriptionListener = Arc::new(move |val: Value| {
                    let Some(r) = weak.upgrade() else { return };
                    if !r.is_live(feed_idx, generation) {
                        return;
                    }
                    let Ok(event) = serde_json::from_value::<UserFillsEvent>(val) else {
                        return;
                    };
                    if !event.user.eq_ignore_ascii_case(&expected_user) {
                        return;
                    }
                    let now = r.runtime.now_ms();
                    let mut st = r.state.lock();
                    if st.closed || st.feeds[feed_idx].generation != generation {
                        return;
                    }
                    let is_snap = event.is_snapshot.unwrap_or(false);
                    let mut unique: IndexMap<(String, u64, u64, u64), UserFill> = IndexMap::new();
                    if !is_snap {
                        if let Some(prev) = st.feeds[feed_idx].fills.get(&expected_user) {
                            for fill in &prev.data {
                                unique.insert(
                                    (fill.coin.clone(), fill.time, fill.tid, fill.oid),
                                    fill.clone(),
                                );
                            }
                        }
                    }
                    for fill in event.fills {
                        unique.insert((fill.coin.clone(), fill.time, fill.tid, fill.oid), fill);
                    }
                    let mut vals: Vec<UserFill> = unique.into_values().collect();
                    if vals.len() > 2000 {
                        vals.drain(..vals.len() - 2000);
                    }
                    st.feeds[feed_idx].fills.insert(
                        expected_user.clone(),
                        CoreValue {
                            data: vals,
                            source: src.clone(),
                            time: None,
                            received_at: now,
                        },
                    );
                });
                spawn_sub(
                    &mut pending,
                    "userFills",
                    json!({ "type": "userFills", "user": user, "aggregateByTime": false }),
                    listener,
                );
            }
        }

        while let Some(joined) = pending.next().await {
            match joined {
                Ok(Ok(())) => {}
                Ok(Err(err)) => return Err(err),
                Err(join_err) => {
                    return Err(HyperliquidError::transport(format!(
                        "Subscription task failed: {join_err}"
                    )));
                }
            }
        }

        if !self.is_live(feed_idx, generation) {
            return Err(HyperliquidError::transport(
                "Feed closed before subscriptions were confirmed",
            ));
        }

        Ok(())
    }

    fn handle_l2_frame(
        &self,
        feed_idx: usize,
        generation: u64,
        source_name: &str,
        expected_coin: &str,
        val: Value,
    ) -> Result<()> {
        let Value::Object(mut obj) = val else {
            return Ok(());
        };

        enum ParsedL2 {
            Snapshot(CoreBook),
            Diff(L2Diff),
        }

        let parsed = if let Some(b64_val) = obj.get("c") {
            let Some(b64) = b64_val.as_str() else {
                return Err(HyperliquidError::transport("Invalid l2 diff payload"));
            };
            let decoded = decompress_raw_deflate_value(b64)?;
            let Some(c) = decoded.get("c").and_then(Value::as_str) else {
                return Err(HyperliquidError::transport("Invalid l2 diff payload"));
            };
            if c != expected_coin {
                return Ok(());
            }
            if extract_valid_exchange_time(&decoded, "t", self.runtime.now_ms()).is_none() {
                return Err(HyperliquidError::validation("Invalid exchange time"));
            }
            let diff: L2Diff = serde_json::from_value(decoded)
                .map_err(|e| HyperliquidError::transport(format!("Invalid l2 diff payload: {e}")))?;
            ParsedL2::Diff(diff)
        } else if let Some(s_val) = obj.remove("s") {
            if s_val.get("coin").and_then(Value::as_str) != Some(expected_coin) {
                return Ok(());
            }
            if extract_valid_exchange_time(&s_val, "time", self.runtime.now_ms()).is_none() {
                return Err(HyperliquidError::validation("Invalid exchange time"));
            }
            let raw: CoreBook = serde_json::from_value(s_val)
                .map_err(|_| HyperliquidError::validation("Invalid L2 snapshot"))?;
            ParsedL2::Snapshot(raw)
        } else if let Some(u_val) = obj.remove("u") {
            if u_val.get("c").and_then(Value::as_str) != Some(expected_coin) {
                return Ok(());
            }
            if extract_valid_exchange_time(&u_val, "t", self.runtime.now_ms()).is_none() {
                return Err(HyperliquidError::validation("Invalid exchange time"));
            }
            let diff: L2Diff = serde_json::from_value(u_val)
                .map_err(|_| HyperliquidError::validation("Invalid book diff"))?;
            ParsedL2::Diff(diff)
        } else {
            return Ok(());
        };

        let wm_key = format!("book:{expected_coin}");
        let (previous, pre_wm) = {
            let st = self.state.lock();
            if st.closed || st.feeds[feed_idx].generation != generation {
                return Ok(());
            }
            (
                st.feeds[feed_idx].books.get(expected_coin).cloned(),
                st.watermarks.get(&wm_key).copied(),
            )
        };

        let book = match parsed {
            ParsedL2::Diff(diff) => match previous {
                Some(ref prev) if diff.t <= prev.time => return Ok(()),
                Some(ref prev) => apply_l2_diff(prev, &diff)?,
                None => {
                    return Err(HyperliquidError::validation(
                        "L2 update without a snapshot",
                    ));
                }
            },
            ParsedL2::Snapshot(raw) => {
                let checked = snapshot(raw)?;
                if checked.coin != expected_coin
                    || previous.as_ref().is_some_and(|p| checked.time < p.time)
                {
                    return Err(HyperliquidError::validation("Invalid L2 snapshot"));
                }
                checked
            }
        };

        if let Ok(event_id) = serde_json::to_string(&("l2", expected_coin, book.time)) {
            self.race.record(source_name, &event_id, Some(book.time as i64));
        }

        let advanced_pre = pre_wm.map_or(true, |wm| book.time > wm);
        if advanced_pre {
            // Reconcile speculative prediction outside ReaderState lock while confirmed still holds the prior book.
            self.speculative.reconcile(&book);
        }

        let mono = self.runtime.monotonic_ms();
        let now = self.runtime.now_ms();
        if i128::from(book.time) > i128::from(now) + 1000 {
            return Err(HyperliquidError::validation("Invalid exchange time"));
        }

        let to_publish = {
            let mut st = self.state.lock();
            if st.closed || st.feeds[feed_idx].generation != generation {
                return Ok(());
            }
            let cur_wm = st.watermarks.get(&wm_key).copied();
            let advanced = cur_wm.map_or(true, |wm| book.time > wm);
            if advanced {
                let new_cadence = match st.cadence.get(expected_coin) {
                    None => Cadence {
                        last: mono,
                        interval: None,
                    },
                    Some(last) => {
                        let iv = mono - last.last;
                        let smoothed = match last.interval {
                            Some(old) if old > 0.0 => 0.8 * old + 0.2 * iv,
                            _ => iv,
                        };
                        Cadence {
                            last: mono,
                            interval: Some(smoothed),
                        }
                    }
                };
                st.cadence.insert(expected_coin.to_owned(), new_cadence);
            }

            let book_time = book.time;
            st.feeds[feed_idx]
                .books
                .insert(expected_coin.to_owned(), book.clone());
            let prev_book_t = st.feeds[feed_idx]
                .book_values
                .get(expected_coin)
                .map(|v| v.time);
            if prev_book_t.map_or(true, |pt| book_time >= pt) {
                let new_wm = cur_wm.unwrap_or(0).max(book_time);
                st.watermarks.insert(wm_key, new_wm);
                st.feeds[feed_idx].book_values.insert(
                    expected_coin.to_owned(),
                    BookValue {
                        data: book,
                        source: source_name.to_owned(),
                        time: book_time,
                        received_at: now,
                    },
                );
            }
            st.notify_coin(expected_coin);
            if advanced {
                self.current_locked(&st, expected_coin)
            } else {
                None
            }
        };

        if let Some(val) = to_publish {
            self.publish(&val);
        }
        Ok(())
    }

    async fn refresh_coin(&self, coin: &str, cancel: Option<CancellationToken>) -> Result<()> {
        let Some(ref info) = self.info else {
            return Ok(());
        };
        let start = self.runtime.monotonic_ms();
        let raw = info
            .request(
                Endpoint::Info,
                &json!({ "type": "l2Book", "coin": coin }),
                cancel.clone(),
            )
            .await?;
        if cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(HyperliquidError::transport("Request aborted"));
        }
        let elapsed = self.runtime.monotonic_ms() - start;
        {
            let mut st = self.state.lock();
            st.rtt = 0.75 * st.rtt + 0.25 * elapsed;
        }
        if raw.is_null() {
            return Err(HyperliquidError::transport("Missing market snapshot"));
        }
        let book: CoreBook = serde_json::from_value(raw)
            .map_err(|_| HyperliquidError::transport("Missing market snapshot"))?;
        if book.coin != coin {
            return Err(HyperliquidError::transport("Missing market snapshot"));
        }
        let _ = self.ingest_book("info", book)?;
        Ok(())
    }

    fn schedule_reconcile(self: &Arc<Self>) {
        if self.info.is_none() || self.reconcile_ms == 0 {
            return;
        }

        enum ReconcileTask {
            Book(String),
            Account(String),
            Orders(String),
        }

        let mut tasks = Vec::new();
        for coin in &self.markets_list {
            tasks.push(ReconcileTask::Book(coin.clone()));
        }
        for user in &self.users_list {
            tasks.push(ReconcileTask::Account(user.clone()));
            tasks.push(ReconcileTask::Orders(user.clone()));
        }
        if tasks.is_empty() {
            return;
        }

        let weak = Arc::downgrade(self);
        let lifetime = self.lifetime.clone();
        const MAX_RECONCILE_MS: u64 = 365 * 24 * 60 * 60 * 1_000;
        let period = Duration::from_millis(self.reconcile_ms.min(MAX_RECONCILE_MS));

        tokio::spawn(async move {
            let start = tokio::time::Instant::now()
                .checked_add(period)
                .unwrap_or_else(tokio::time::Instant::now);
            let mut interval = tokio::time::interval_at(start, period);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut cursor = 0usize;

            loop {
                tokio::select! {
                    biased;
                    _ = lifetime.cancelled() => break,
                    _ = interval.tick() => {
                        let Some(reader) = weak.upgrade() else {
                            break;
                        };
                        if reader.state.lock().closed {
                            break;
                        }
                        let task = &tasks[cursor % tasks.len()];
                        cursor = cursor.wrapping_add(1);
                        let res = match task {
                            ReconcileTask::Book(coin) => {
                                reader.refresh_coin(coin, Some(lifetime.clone())).await
                            }
                            ReconcileTask::Account(user) => {
                                reader.reconcile_account(user, Some(lifetime.clone())).await
                            }
                            ReconcileTask::Orders(user) => {
                                reader.reconcile_orders(user, Some(lifetime.clone())).await
                            }
                        };
                        if let Err(err) = res {
                            if !reader.state.lock().closed {
                                reader.emit_error(&err, "info");
                            }
                        }
                    }
                }
            }
        });
    }

    async fn reconcile_account(
        &self,
        user: &str,
        cancel: Option<CancellationToken>,
    ) -> Result<()> {
        let Some(ref info) = self.info else {
            return Ok(());
        };
        let gen0 = self.state.lock().feeds[0].generation;
        let raw = info
            .request(
                Endpoint::Info,
                &json!({ "type": "clearinghouseState", "user": user }),
                cancel,
            )
            .await?;
        let account: ClearinghouseStateResponse = serde_json::from_value(raw)?;
        let now = self.runtime.now_ms();
        let wm_key = format!("account:{user}");
        let mut st = self.state.lock();
        if !st.closed
            && st.feeds[0].generation == gen0
            && account.time <= MAX_SAFE_INT
            && i128::from(account.time) <= i128::from(now) + 1000
            && account.time > st.watermarks.get(&wm_key).copied().unwrap_or(0)
        {
            st.watermarks.insert(wm_key, account.time);
            let time = account.time;
            st.feeds[0].accounts.insert(
                user.to_owned(),
                CoreValue {
                    data: account,
                    source: "info".to_owned(),
                    time: Some(time),
                    received_at: now,
                },
            );
        }
        Ok(())
    }

    async fn reconcile_orders(
        &self,
        user: &str,
        cancel: Option<CancellationToken>,
    ) -> Result<()> {
        let Some(ref info) = self.info else {
            return Ok(());
        };
        let (gen0, prev_rev) = {
            let st = self.state.lock();
            (
                st.feeds[0].generation,
                st.feeds[0].orders.get(user).map(|(rev, _)| *rev),
            )
        };
        let raw = info
            .request(
                Endpoint::Info,
                &json!({ "type": "openOrders", "user": user }),
                cancel,
            )
            .await?;
        let orders: Vec<OpenOrder> = serde_json::from_value(raw)?;
        let now = self.runtime.now_ms();
        let mut st = self.state.lock();
        if !st.closed
            && st.feeds[0].generation == gen0
            && st.feeds[0].orders.get(user).map(|(rev, _)| *rev) == prev_rev
        {
            let rev = st.alloc_orders_rev();
            st.feeds[0].orders.insert(
                user.to_owned(),
                (
                    rev,
                    CoreValue {
                        data: orders,
                        source: "info".to_owned(),
                        time: None,
                        received_at: now,
                    },
                ),
            );
        }
        Ok(())
    }
}

fn extract_valid_exchange_time(obj: &Value, field: &str, now_ms: i64) -> Option<u64> {
    let raw = obj.get(field)?;
    let t = raw.as_i64()?;
    if t < 0 || (t as u64) > MAX_SAFE_INT || i128::from(t) > i128::from(now_ms) + 1000 {
        return None;
    }
    Some(t as u64)
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_owned()
    }
}

fn clone_error_simple(err: &HyperliquidError) -> HyperliquidError {
    match err {
        HyperliquidError::General(s) => HyperliquidError::General(s.clone()),
        HyperliquidError::Validation(s) => HyperliquidError::Validation(s.clone()),
        HyperliquidError::Wallet(s) => HyperliquidError::Wallet(s.clone()),
        HyperliquidError::Canonicalize(s) => HyperliquidError::Canonicalize(s.clone()),
        HyperliquidError::Format(s) => HyperliquidError::Format(s.clone()),
        HyperliquidError::ApiRequest { message, response } => HyperliquidError::ApiRequest {
            message: message.clone(),
            response: response.clone(),
        },
        HyperliquidError::Transport(s) => HyperliquidError::Transport(s.clone()),
        HyperliquidError::HttpRequest {
            message,
            status,
            detail,
            request,
        } => HyperliquidError::HttpRequest {
            message: message.clone(),
            status: *status,
            detail: detail.clone(),
            request: request.clone(),
        },
        HyperliquidError::HttpRateLimit {
            message,
            status,
            retry_after,
            detail,
            request,
        } => HyperliquidError::HttpRateLimit {
            message: message.clone(),
            status: *status,
            retry_after: *retry_after,
            detail: detail.clone(),
            request: request.clone(),
        },
        HyperliquidError::WebSocketRequest { message, request } => {
            HyperliquidError::WebSocketRequest {
                message: message.clone(),
                request: request.clone(),
            }
        }
        HyperliquidError::ReconnectingWebSocket { code, message } => {
            HyperliquidError::ReconnectingWebSocket {
                code: *code,
                message: message.clone(),
            }
        }
        HyperliquidError::Json(e) => HyperliquidError::Transport(format!("json error: {e}")),
        HyperliquidError::Io(e) => {
            HyperliquidError::Io(std::io::Error::new(e.kind(), e.to_string()))
        }
    }
}
