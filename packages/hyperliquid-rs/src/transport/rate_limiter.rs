//! Token-bucket rate limiter and Hyperliquid REST request/response weight rules.
//!
//! Mirrors `packages/hyperliquid/src/transport/_rateLimiter.ts`, `sharedHttpRateLimiter`,
//! and the weight/surcharge tables in `http/mod.ts` and `_wire.ts`.

use crate::errors::{HyperliquidError, Result};
use crate::transport::base::Endpoint;
use crate::transport::runtime::{Runtime, SystemRuntime};
use dashmap::mapref::entry::Entry;
use dashmap::DashMap;
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use serde_json::Value;
use std::fmt;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::{oneshot, Notify};
use tokio_util::sync::CancellationToken;
use url::Url;

/// Longest single timer sleep slice (~24.8 days), matching JS `2^31 - 1` ms slicing.
const MAX_TIMER_SLICE_MS: u64 = 2_147_483_647;

/// O(1) doubly-linked FIFO queue of pending acquisitions keyed by monotonic waiter ID.
struct WaiterNode {
    weight: f64,
    tx: Option<oneshot::Sender<()>>,
    prev: Option<u64>,
    next: Option<u64>,
}

struct WaiterQueue {
    nodes: FxHashMap<u64, WaiterNode>,
    head: Option<u64>,
    tail: Option<u64>,
    next_id: u64,
}

impl WaiterQueue {
    fn new() -> Self {
        Self {
            nodes: FxHashMap::default(),
            head: None,
            tail: None,
            next_id: 1,
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.head.is_none()
    }

    #[inline]
    fn front_weight(&self) -> Option<f64> {
        let head = self.head?;
        self.nodes.get(&head).map(|n| n.weight)
    }

    fn push_back(&mut self, weight: f64, tx: oneshot::Sender<()>) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let prev = self.tail;
        let node = WaiterNode {
            weight,
            tx: Some(tx),
            prev,
            next: None,
        };
        if let Some(tail_id) = prev {
            if let Some(tail_node) = self.nodes.get_mut(&tail_id) {
                tail_node.next = Some(id);
            }
        } else {
            self.head = Some(id);
        }
        self.tail = Some(id);
        self.nodes.insert(id, node);
        id
    }

    fn pop_front(&mut self) -> Option<(u64, f64, oneshot::Sender<()>)> {
        let head_id = self.head?;
        let node = self.nodes.remove(&head_id)?;
        self.head = node.next;
        if let Some(next_id) = node.next {
            if let Some(next_node) = self.nodes.get_mut(&next_id) {
                next_node.prev = None;
            }
        } else {
            self.tail = None;
        }
        let tx = node.tx?;
        Some((head_id, node.weight, tx))
    }

    /// Removes `id` in O(1) time. Returns `Some(was_head)` if the node was still queued.
    fn remove(&mut self, id: u64) -> Option<bool> {
        let node = self.nodes.remove(&id)?;
        let was_head = self.head == Some(id);
        match node.prev {
            Some(prev_id) => {
                if let Some(prev_node) = self.nodes.get_mut(&prev_id) {
                    prev_node.next = node.next;
                }
            }
            None => self.head = node.next,
        }
        match node.next {
            Some(next_id) => {
                if let Some(next_node) = self.nodes.get_mut(&next_id) {
                    next_node.prev = node.prev;
                }
            }
            None => self.tail = node.prev,
        }
        Some(was_head)
    }
}

struct BucketState {
    tokens: f64,
    last_refill: f64,
    capacity: f64,
    refill_per_ms: f64,
    queue: WaiterQueue,
    driver_running: bool,
}

impl BucketState {
    #[inline]
    fn refill(&mut self, now: f64) {
        let elapsed = now - self.last_refill;
        if elapsed <= 0.0 {
            return;
        }
        self.tokens = (self.tokens + elapsed * self.refill_per_ms).min(self.capacity);
        self.last_refill = now;
    }

    /// Serves every waiter at the head of the FIFO whose capped need is covered by `self.tokens`.
    fn drain(&mut self, now: f64) {
        self.refill(now);
        while let Some(head_weight) = self.queue.front_weight() {
            let needed = head_weight.min(self.capacity);
            if self.tokens < needed {
                break;
            }
            let Some((_id, weight, tx)) = self.queue.pop_front() else {
                break;
            };
            // Only debit tokens if the waiting future is still listening.
            if tx.send(()).is_ok() {
                self.tokens -= weight;
            }
        }
    }

    /// Computes milliseconds until the current head waiter can be served, or `None` if queue is empty.
    fn next_wait_ms(&self) -> Option<u64> {
        let head_weight = self.queue.front_weight()?;
        let needed = head_weight.min(self.capacity);
        let deficit = needed - self.tokens;
        if deficit <= 0.0 {
            return Some(0);
        }
        let raw_ms = (deficit / self.refill_per_ms).ceil();
        if !raw_ms.is_finite() || raw_ms >= MAX_TIMER_SLICE_MS as f64 {
            Some(MAX_TIMER_SLICE_MS)
        } else {
            Some((raw_ms as u64).max(1))
        }
    }
}

struct BucketInner {
    state: Mutex<BucketState>,
    runtime: Arc<dyn Runtime>,
    rearm_notify: Notify,
}

/// Removes a queued waiter in O(1) if `acquire` is aborted or dropped before being granted.
struct WaiterGuard {
    inner: Arc<BucketInner>,
    id: u64,
    active: bool,
}

impl WaiterGuard {
    #[inline]
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut state = self.inner.state.lock();
        if let Some(was_head) = state.queue.remove(self.id) {
            if was_head {
                let now = self.inner.runtime.monotonic_ms();
                state.drain(now);
                self.inner.rearm_notify.notify_one();
            }
        }
    }
}

/// Async FIFO token-bucket rate limiter paced to a weight-per-minute budget.
///
/// The bucket starts full and refills lazily from the configured monotonic [`Runtime`].
/// Acquisitions are served strictly in arrival order (a smaller newcomer never overtakes a
/// larger queued caller). A weight exceeding `capacity` waits until the bucket is full and
/// then drives `tokens` into negative debt that subsequent acquisitions wait off.
pub struct TokenBucketRateLimiter {
    inner: Arc<BucketInner>,
}

impl fmt::Debug for TokenBucketRateLimiter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.inner.state.lock();
        f.debug_struct("TokenBucketRateLimiter")
            .field("capacity", &state.capacity)
            .field("refill_per_minute", &(state.refill_per_ms * 60_000.0))
            .field("tokens", &state.tokens)
            .field("queued", &state.queue.nodes.len())
            .finish()
    }
}

impl TokenBucketRateLimiter {
    /// Creates a new token bucket starting full at `capacity`.
    pub fn new(capacity: f64, refill_per_minute: f64, runtime: Arc<dyn Runtime>) -> Result<Self> {
        let refill_per_ms = refill_per_minute / 60_000.0;
        if !capacity.is_finite()
            || capacity <= 0.0
            || !refill_per_ms.is_finite()
            || refill_per_ms <= 0.0
        {
            return Err(HyperliquidError::validation(format!(
                "TokenBucketRateLimiter: capacity and refill_per_minute must be positive and finite \
                 with a usable refill rate (got capacity={capacity}, refill_per_minute={refill_per_minute})"
            )));
        }
        let now = runtime.monotonic_ms();
        Ok(Self {
            inner: Arc::new(BucketInner {
                state: Mutex::new(BucketState {
                    tokens: capacity,
                    last_refill: now,
                    capacity,
                    refill_per_ms,
                    queue: WaiterQueue::new(),
                    driver_running: false,
                }),
                runtime,
                rearm_notify: Notify::new(),
            }),
        })
    }

    /// Synchronously deducts `weight` tokens if no waiters are queued and the bucket currently
    /// covers the cost. Returns `true` if deducted, `false` otherwise.
    ///
    /// Preserves strict FIFO: always returns `false` while any caller is queued.
    #[inline]
    pub fn try_acquire(&self, weight: f64) -> bool {
        if !weight.is_finite() || weight < 0.0 {
            return false;
        }
        let mut state = self.inner.state.lock();
        if !state.queue.is_empty() {
            return false;
        }
        state.refill(self.inner.runtime.monotonic_ms());
        if state.tokens < weight {
            return false;
        }
        state.tokens -= weight;
        true
    }

    /// Acquires `weight` tokens, waiting in strict FIFO order if the bucket is currently empty.
    ///
    /// If `cancel` is already cancelled or fires while queued, removes the waiter without
    /// consuming tokens and returns an abort error.
    pub async fn acquire(&self, weight: f64, cancel: Option<CancellationToken>) -> Result<()> {
        if !weight.is_finite() || weight < 0.0 {
            return Err(HyperliquidError::validation(format!(
                "TokenBucketRateLimiter: weight must be a non-negative finite number (got {weight})"
            )));
        }
        if cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(HyperliquidError::transport("Request aborted"));
        }

        let (id, rx, spawn_driver) = {
            let mut state = self.inner.state.lock();
            if state.queue.is_empty() {
                state.refill(self.inner.runtime.monotonic_ms());
                let needed = weight.min(state.capacity);
                if state.tokens >= needed {
                    state.tokens -= weight;
                    return Ok(());
                }
            }
            let (tx, rx) = oneshot::channel();
            let id = state.queue.push_back(weight, tx);
            let spawn_driver = !state.driver_running;
            if spawn_driver {
                state.driver_running = true;
            }
            (id, rx, spawn_driver)
        };

        if spawn_driver {
            let weak = Arc::downgrade(&self.inner);
            tokio::spawn(run_driver(weak));
        }

        let mut guard = WaiterGuard {
            inner: Arc::clone(&self.inner),
            id,
            active: true,
        };

        let result = if let Some(tok) = cancel {
            tokio::select! {
                biased;
                _ = tok.cancelled() => Err(HyperliquidError::transport("Request aborted")),
                res = rx => match res {
                    Ok(()) => {
                        guard.disarm();
                        Ok(())
                    }
                    Err(_) => Err(HyperliquidError::transport("Rate limiter closed")),
                }
            }
        } else {
            match rx.await {
                Ok(()) => {
                    guard.disarm();
                    Ok(())
                }
                Err(_) => Err(HyperliquidError::transport("Rate limiter closed")),
            }
        };

        result
    }

    /// Immediately debits `weight` tokens without waiting, potentially driving the bucket into
    /// negative debt that subsequent acquisitions will wait off.
    pub fn charge(&self, weight: f64) {
        if !weight.is_finite() || weight < 0.0 {
            return;
        }
        let mut state = self.inner.state.lock();
        state.refill(self.inner.runtime.monotonic_ms());
        state.tokens -= weight;
    }

    /// Returns the bucket's configured maximum burst capacity.
    pub fn capacity(&self) -> f64 {
        self.inner.state.lock().capacity
    }

    /// Returns the bucket's configured steady-state refill rate per minute.
    pub fn refill_per_minute(&self) -> f64 {
        self.inner.state.lock().refill_per_ms * 60_000.0
    }
}

/// Single wake-up driver task per active bucket; exits automatically once the queue drains.
async fn run_driver(weak: Weak<BucketInner>) {
    loop {
        let Some(inner) = weak.upgrade() else {
            return;
        };
        let wait_ms = {
            let mut state = inner.state.lock();
            let now = inner.runtime.monotonic_ms();
            state.drain(now);
            match state.next_wait_ms() {
                None => {
                    state.driver_running = false;
                    return;
                }
                Some(ms) => ms,
            }
        };

        let sleep_ms = wait_ms.min(MAX_TIMER_SLICE_MS);
        if sleep_ms == 0 {
            tokio::task::yield_now().await;
            continue;
        }

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(sleep_ms)) => {}
            _ = inner.rearm_notify.notified() => {}
        }
    }
}

// =============================================================================
// Process-wide shared HTTP rate limiters per host
// =============================================================================

struct SharedLimiterEntry {
    limiter: Arc<TokenBucketRateLimiter>,
    capacity: f64,
    refill_per_minute: f64,
}

static SHARED_HTTP_LIMITERS: OnceLock<DashMap<String, SharedLimiterEntry>> = OnceLock::new();

fn shared_http_limiters() -> &'static DashMap<String, SharedLimiterEntry> {
    SHARED_HTTP_LIMITERS.get_or_init(DashMap::new)
}

/// Normalizes a URL or bare hostname to `hostname` (plus `:port` when non-default).
pub(crate) fn http_rate_limit_host(host: &str) -> String {
    let candidate = if host.contains("://") {
        host.to_owned()
    } else {
        format!("https://{host}")
    };
    match Url::parse(&candidate) {
        Ok(parsed) => match parsed.host_str() {
            Some(h) => match parsed.port() {
                Some(port) => format!("{h}:{port}"),
                None => h.to_owned(),
            },
            None => host.to_owned(),
        },
        Err(_) => host.to_owned(),
    }
}

/// Returns the process-wide REST weight bucket for `host` (a URL or bare hostname).
///
/// The first call for a given host creates the bucket on [`SystemRuntime`]. Subsequent calls
/// with the same `capacity` and `refill_per_minute` return the same [`Arc`]; mismatched
/// parameters return `Err(HyperliquidError::Validation)`.
pub fn shared_http_rate_limiter(
    host: &str,
    capacity: f64,
    refill_per_minute: f64,
) -> Result<Arc<TokenBucketRateLimiter>> {
    shared_http_rate_limiter_with_runtime(host, capacity, refill_per_minute, SystemRuntime::shared())
}

/// Like [`shared_http_rate_limiter`], using `runtime` when this call creates the bucket.
pub fn shared_http_rate_limiter_with_runtime(
    host: &str,
    capacity: f64,
    refill_per_minute: f64,
    runtime: Arc<dyn Runtime>,
) -> Result<Arc<TokenBucketRateLimiter>> {
    let key = http_rate_limit_host(host);
    let map = shared_http_limiters();
    match map.entry(key.clone()) {
        Entry::Occupied(entry) => {
            let existing = entry.get();
            if existing.capacity != capacity || existing.refill_per_minute != refill_per_minute {
                return Err(HyperliquidError::validation(format!(
                    "shared_http_rate_limiter: host {key} already has a bucket of capacity {} \
                     refilling {}/minute (asked for capacity {capacity} refilling \
                     {refill_per_minute}/minute). One host shares one per-IP budget.",
                    existing.capacity, existing.refill_per_minute
                )));
            }
            Ok(Arc::clone(&existing.limiter))
        }
        Entry::Vacant(slot) => {
            let limiter = Arc::new(TokenBucketRateLimiter::new(
                capacity,
                refill_per_minute,
                runtime,
            )?);
            slot.insert(SharedLimiterEntry {
                limiter: Arc::clone(&limiter),
                capacity,
                refill_per_minute,
            });
            Ok(limiter)
        }
    }
}

// =============================================================================
// Hyperliquid HTTP request weights & post-response surcharges
// =============================================================================

/// Computes the pre-send REST rate-limit weight of a request payload.
///
/// - `Endpoint::Explorer`: `40.0`
/// - `Endpoint::Info`: `2.0` for lightweight queries (`l2Book`, `allMids`, `clearinghouseState`,
///   `orderStatus`, `spotClearinghouseState`, `exchangeStatus`), `60.0` for `userRole`, and `20.0`
///   for all other info requests.
/// - `Endpoint::Exchange`: `1.0 + (max_array_length(unwrap_multi_sig(action)) / 40) as f64`.
pub fn request_weight(endpoint: Endpoint, payload: &Value) -> f64 {
    match endpoint {
        Endpoint::Explorer => 40.0,
        Endpoint::Info => match payload.get("type").and_then(Value::as_str) {
            Some(
                "l2Book"
                | "allMids"
                | "clearinghouseState"
                | "orderStatus"
                | "spotClearinghouseState"
                | "exchangeStatus",
            ) => 2.0,
            Some("userRole") => 60.0,
            _ => 20.0,
        },
        Endpoint::Exchange => {
            let Some(action) = payload.get("action").filter(|v| v.is_object()) else {
                return 1.0;
            };
            let unwrapped = unwrap_multi_sig(action);
            1.0 + (max_array_length(unwrapped) / 40) as f64
        }
    }
}

/// Computes the post-response REST rate-limit surcharge based on returned array length.
///
/// - `Endpoint::Info`:
///   - `ceil(len / 20)` for `recentTrades`, `historicalOrders`, `userFills`, `userFillsByTime`,
///     `fundingHistory`, `userFunding`, `nonUserFundingUpdates`, `twapHistory`,
///     `userTwapSliceFills`, `userTwapSliceFillsByTime`, `delegatorHistory`,
///     `delegatorRewards`, `validatorStats`.
///   - `ceil(len / 60)` for `candleSnapshot`.
/// - `Endpoint::Explorer`: `len` for `blockList`.
pub fn response_surcharge(endpoint: Endpoint, req_type: Option<&str>, response: &Value) -> f64 {
    let Some(arr) = response.as_array() else {
        return 0.0;
    };
    let len = arr.len();
    if len == 0 {
        return 0.0;
    }
    let Some(kind) = req_type else {
        return 0.0;
    };
    match endpoint {
        Endpoint::Info => match kind {
            "recentTrades"
            | "historicalOrders"
            | "userFills"
            | "userFillsByTime"
            | "fundingHistory"
            | "userFunding"
            | "nonUserFundingUpdates"
            | "twapHistory"
            | "userTwapSliceFills"
            | "userTwapSliceFillsByTime"
            | "delegatorHistory"
            | "delegatorRewards"
            | "validatorStats" => len.div_ceil(20) as f64,
            "candleSnapshot" => len.div_ceil(60) as f64,
            _ => 0.0,
        },
        Endpoint::Explorer if kind == "blockList" => len as f64,
        _ => 0.0,
    }
}

/// Unwraps one level of a `multiSig` action (`{ type: "multiSig", signatures, payload: { action } }`).
fn unwrap_multi_sig(action: &Value) -> &Value {
    if action.get("type").and_then(Value::as_str) == Some("multiSig") {
        if let Some(inner) = action
            .get("payload")
            .and_then(|p| p.get("action"))
            .filter(|a| a.is_object())
        {
            return inner;
        }
    }
    action
}

/// Iteratively computes the maximum length of any JSON array nested inside `value`.
fn max_array_length(value: &Value) -> usize {
    let mut max_len = 0usize;
    let mut stack = vec![value];
    while let Some(node) = stack.pop() {
        match node {
            Value::Array(arr) => {
                if arr.len() > max_len {
                    max_len = arr.len();
                }
                for item in arr {
                    if matches!(item, Value::Array(_) | Value::Object(_)) {
                        stack.push(item);
                    }
                }
            }
            Value::Object(map) => {
                for v in map.values() {
                    if matches!(v, Value::Array(_) | Value::Object(_)) {
                        stack.push(v);
                    }
                }
            }
            _ => {}
        }
    }
    max_len
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::runtime::FakeRuntime;
    use serde_json::json;

    #[test]
    fn validates_constructor_parameters() {
        let rt: Arc<dyn Runtime> = Arc::new(FakeRuntime::default());
        assert!(TokenBucketRateLimiter::new(0.0, 1200.0, rt.clone()).is_err());
        assert!(TokenBucketRateLimiter::new(-1.0, 1200.0, rt.clone()).is_err());
        assert!(TokenBucketRateLimiter::new(f64::NAN, 1200.0, rt.clone()).is_err());
        assert!(TokenBucketRateLimiter::new(f64::INFINITY, 1200.0, rt.clone()).is_err());
        assert!(TokenBucketRateLimiter::new(1200.0, 0.0, rt.clone()).is_err());
        assert!(TokenBucketRateLimiter::new(1200.0, 1e-320, rt).is_err());
    }

    #[test]
    fn lazy_refill_try_acquire_and_charge() {
        let fake = Arc::new(FakeRuntime::default());
        let limiter = TokenBucketRateLimiter::new(100.0, 6000.0, fake.clone()).unwrap(); // 0.1 token/ms
        assert!(limiter.try_acquire(60.0));
        assert!(limiter.try_acquire(40.0));
        assert!(!limiter.try_acquire(1.0));

        // Advance 250ms => +25 tokens
        fake.advance_ms(250.0);
        assert!(limiter.try_acquire(25.0));
        assert!(!limiter.try_acquire(1.0));

        // Charge into debt (-50)
        limiter.charge(50.0);
        fake.advance_ms(400.0); // +40 => -10
        assert!(!limiter.try_acquire(1.0));
        fake.advance_ms(200.0); // +20 => +10
        assert!(limiter.try_acquire(10.0));
    }

    async fn wait_queued(limiter: &TokenBucketRateLimiter, expected: usize) {
        for _ in 0..100 {
            if limiter.inner.state.lock().queue.nodes.len() == expected {
                return;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(limiter.inner.state.lock().queue.nodes.len(), expected);
    }

    #[tokio::test(start_paused = true)]
    async fn fifo_order_abort_removal_and_over_capacity_debt() {
        let fake = Arc::new(FakeRuntime::default());
        // 10 capacity, 60_000/min = 1 token/ms
        let limiter = Arc::new(TokenBucketRateLimiter::new(10.0, 60_000.0, fake.clone()).unwrap());

        // Drain full bucket with over-capacity acquisition (weight 25 > capacity 10 => debt -15)
        limiter.acquire(25.0, None).await.unwrap();
        assert!(!limiter.try_acquire(1.0));

        // Queue waiter A (weight 5, will abort) then waiter B (weight 2)
        let cancel_a = CancellationToken::new();
        let l1 = Arc::clone(&limiter);
        let c1 = cancel_a.clone();
        let h1 = tokio::spawn(async move { l1.acquire(5.0, Some(c1)).await });
        wait_queued(&limiter, 1).await;

        let l2 = Arc::clone(&limiter);
        let h2 = tokio::spawn(async move { l2.acquire(2.0, None).await });
        wait_queued(&limiter, 2).await;

        // Abort A before debt is repaid (virtual clock has not moved, so debt is strictly -15)
        cancel_a.cancel();
        let res_a = h1.await.unwrap();
        assert!(res_a.unwrap_err().is_aborted());
        wait_queued(&limiter, 1).await;

        // Repay -15 debt + 2 tokens for waiter B and wake the virtual timer driver
        fake.advance_ms(17.0);
        tokio::time::advance(Duration::from_millis(25)).await;
        h2.await.unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn strict_fifo_prevents_small_newcomer_overtaking_large_waiter() {
        let fake = Arc::new(FakeRuntime::default());
        // 100 capacity, 60_000/min = 1 token/ms
        let limiter = Arc::new(TokenBucketRateLimiter::new(100.0, 60_000.0, fake.clone()).unwrap());
        // Leave 50 tokens available
        assert!(limiter.try_acquire(50.0));

        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        // Waiter A needs 80 tokens (cannot be satisfied yet -> queued as head)
        let l1 = Arc::clone(&limiter);
        let o1 = Arc::clone(&order);
        let h1 = tokio::spawn(async move {
            l1.acquire(80.0, None).await.unwrap();
            o1.lock().push("A");
        });
        wait_queued(&limiter, 1).await;

        // try_acquire(1.0) MUST return false while A is queued, even though 50 tokens exist!
        assert!(!limiter.try_acquire(1.0));

        // Waiter B needs only 5 tokens, must still wait behind A
        let l2 = Arc::clone(&limiter);
        let o2 = Arc::clone(&order);
        let h2 = tokio::spawn(async move {
            l2.acquire(5.0, None).await.unwrap();
            o2.lock().push("B");
        });
        wait_queued(&limiter, 2).await;

        // Refill 30 tokens -> 80 tokens total -> grants A strictly before B
        fake.advance_ms(30.0);
        tokio::time::advance(Duration::from_millis(35)).await;
        h1.await.unwrap();
        assert_eq!(*order.lock(), vec!["A"]);

        // Refill 5 more tokens -> grants B
        fake.advance_ms(5.0);
        tokio::time::advance(Duration::from_millis(10)).await;
        h2.await.unwrap();
        assert_eq!(*order.lock(), vec!["A", "B"]);
    }

    #[test]
    fn request_weights_and_response_surcharges_match_spec() {
        assert_eq!(request_weight(Endpoint::Explorer, &json!({})), 40.0);

        for t in [
            "l2Book",
            "allMids",
            "clearinghouseState",
            "orderStatus",
            "spotClearinghouseState",
            "exchangeStatus",
        ] {
            assert_eq!(request_weight(Endpoint::Info, &json!({ "type": t })), 2.0);
        }
        assert_eq!(
            request_weight(Endpoint::Info, &json!({ "type": "userRole" })),
            60.0
        );
        assert_eq!(
            request_weight(Endpoint::Info, &json!({ "type": "meta" })),
            20.0
        );

        let orders_40: Vec<_> = (0..40).map(|i| json!({ "a": i })).collect();
        let orders_80: Vec<_> = (0..80).map(|i| json!({ "a": i })).collect();
        assert_eq!(
            request_weight(
                Endpoint::Exchange,
                &json!({ "action": { "type": "order", "orders": orders_40 } })
            ),
            2.0
        );
        // Multi-sig unwraps one level and ignores wrapper signatures array
        let fake_sigs: Vec<_> = (0..100).map(|_| json!("0x1")).collect();
        assert_eq!(
            request_weight(
                Endpoint::Exchange,
                &json!({
                    "action": {
                        "type": "multiSig",
                        "signatures": fake_sigs,
                        "payload": {
                            "action": { "type": "order", "orders": orders_80 }
                        }
                    }
                })
            ),
            3.0
        );

        let items_21 = Value::Array(vec![json!(1); 21]);
        assert_eq!(
            response_surcharge(Endpoint::Info, Some("userFills"), &items_21),
            2.0
        );
        let items_61 = Value::Array(vec![json!(1); 61]);
        assert_eq!(
            response_surcharge(Endpoint::Info, Some("candleSnapshot"), &items_61),
            2.0
        );
        let blocks_5 = Value::Array(vec![json!({}); 5]);
        assert_eq!(
            response_surcharge(Endpoint::Explorer, Some("blockList"), &blocks_5),
            5.0
        );
        assert_eq!(
            response_surcharge(Endpoint::Info, Some("allMids"), &items_21),
            0.0
        );
    }

    #[test]
    fn shared_limiter_enforces_matching_budget_per_host() {
        let host = "https://shared-test-unique.hyperliquid.invalid/info?x=1";
        let a = shared_http_rate_limiter(host, 1200.0, 1200.0).unwrap();
        let b = shared_http_rate_limiter("SHARED-TEST-UNIQUE.HYPERLIQUID.INVALID:443", 1200.0, 1200.0).unwrap();
        assert!(Arc::ptr_eq(&a, &b));

        let mismatch = shared_http_rate_limiter(host, 600.0, 1200.0);
        assert!(matches!(mismatch, Err(HyperliquidError::Validation(_))));
    }
}
