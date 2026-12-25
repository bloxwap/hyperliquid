//! Opt-in TTL cache and in-flight request coalescing wrapper for Hyperliquid `info` endpoints.
//!
//! Mirrors `packages/hyperliquid/src/transport/_infoCache.ts`.

use crate::errors::{HyperliquidError, Result};
use crate::transport::base::{Endpoint, RequestTransport};
use crate::transport::runtime::{Runtime, SystemRuntime};
use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Conservative allowlist of slow-changing `info` request types eligible for TTL caching.
pub const INFO_CACHEABLE_TYPES: &[&str] = &[
    "meta",
    "spotMeta",
    "allPerpMetas",
    "perpDexs",
    "marginTable",
    "tokenDetails",
    "outcomeMeta",
    "outcomeTemplates",
];

/// In-flight coalescing policy for non-allowlisted `info` request types.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CoalescePolicy {
    /// Disable coalescing beyond the TTL allowlist (default).
    #[default]
    None,
    /// Coalesce concurrent identical calls for every `info` request type.
    All,
    /// Coalesce concurrent identical calls only for the listed `info` request types.
    Types(HashSet<String>),
}

/// Configuration options for [`InfoCacheTransport`].
pub struct InfoCacheOptions {
    /// Default time-to-live in ms for allowlisted `info` types (`0` disables caching;
    /// `u64::MAX` caches until [`InfoCacheTransport::clear`]).
    ///
    /// Default: `60_000`.
    pub ttl_ms: u64,
    /// Optional per-type TTL overrides in ms.
    pub ttl_by_type: HashMap<String, u64>,
    /// Maximum cached entries before expired-first then oldest eviction. Must be `>= 1`.
    ///
    /// Default: `1000`.
    pub max_size: usize,
    /// In-flight coalescing policy for non-allowlisted `info` types.
    pub coalesce: CoalescePolicy,
    /// Clock source for TTL expiry (defaults to [`SystemRuntime::shared`]).
    pub runtime: Option<Arc<dyn Runtime>>,
}

impl Default for InfoCacheOptions {
    fn default() -> Self {
        Self {
            ttl_ms: 60_000,
            ttl_by_type: HashMap::new(),
            max_size: 1000,
            coalesce: CoalescePolicy::None,
            runtime: None,
        }
    }
}

impl fmt::Debug for InfoCacheOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InfoCacheOptions")
            .field("ttl_ms", &self.ttl_ms)
            .field("ttl_by_type", &self.ttl_by_type)
            .field("max_size", &self.max_size)
            .field("coalesce", &self.coalesce)
            .field("has_custom_runtime", &self.runtime.is_some())
            .finish()
    }
}

type SharedOutcome = std::result::Result<Value, Arc<HyperliquidError>>;
type OutcomeRx = watch::Receiver<Option<SharedOutcome>>;

#[derive(Debug, Clone, Copy)]
struct OrderedF64(f64);

impl PartialEq for OrderedF64 {
    fn eq(&self, other: &Self) -> bool {
        self.0.total_cmp(&other.0) == Ordering::Equal
    }
}

impl Eq for OrderedF64 {}

impl PartialOrd for OrderedF64 {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrderedF64 {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

enum EntryState {
    InFlight(OutcomeRx),
    Ready(Value),
}

struct CacheEntry {
    id: u64,
    expires_at: f64,
    state: EntryState,
}

struct InFlightEntry {
    id: u64,
    rx: OutcomeRx,
    cancel: CancellationToken,
    abortable: usize,
    pinned: bool,
}

struct CacheInner {
    next_id: u64,
    entries: HashMap<String, CacheEntry>,
    /// Earliest-expiring finite entries for O(log N) expired-first eviction.
    by_expiry: BTreeSet<(OrderedF64, u64, String)>,
    /// Insertion-order index for O(log N) oldest-entry eviction.
    by_insertion: BTreeMap<u64, String>,
    /// Non-cached coalesced requests currently in flight.
    in_flight: HashMap<String, InFlightEntry>,
}

impl CacheInner {
    fn new() -> Self {
        Self {
            next_id: 1,
            entries: HashMap::new(),
            by_expiry: BTreeSet::new(),
            by_insertion: BTreeMap::new(),
            in_flight: HashMap::new(),
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn remove_entry(&mut self, key: &str) {
        let Some(entry) = self.entries.remove(key) else {
            return;
        };
        self.by_insertion.remove(&entry.id);
        if entry.expires_at.is_finite() {
            self.by_expiry
                .remove(&(OrderedF64(entry.expires_at), entry.id, key.to_owned()));
        }
    }

    fn remove_entry_if_id(&mut self, key: &str, id: u64) {
        if self.entries.get(key).is_some_and(|e| e.id == id) {
            self.remove_entry(key);
        }
    }

    fn evict_to_fit(&mut self, now: f64, max_size: usize) {
        while self.entries.len() >= max_size {
            // 1. Prefer evicting already-expired entries first.
            let expired_key = self
                .by_expiry
                .first()
                .filter(|(exp, _, _)| exp.0 <= now)
                .map(|(_, _, k)| k.clone());
            if let Some(k) = expired_key {
                self.remove_entry(&k);
                continue;
            }
            // 2. Otherwise evict the oldest entry by insertion order.
            let oldest_key = self
                .by_insertion
                .first_key_value()
                .map(|(_, k)| k.clone());
            if let Some(k) = oldest_key {
                self.remove_entry(&k);
            } else {
                break;
            }
        }
    }

    fn insert_entry(&mut self, key: String, id: u64, expires_at: f64, rx: OutcomeRx) {
        self.by_insertion.insert(id, key.clone());
        if expires_at.is_finite() {
            self.by_expiry
                .insert((OrderedF64(expires_at), id, key.clone()));
        }
        self.entries.insert(
            key,
            CacheEntry {
                id,
                expires_at,
                state: EntryState::InFlight(rx),
            },
        );
    }
}

/// Detaches an abortable coalesced waiter on abort or future drop, cancelling the shared
/// upstream call only once every waiter has detached and no un-signaled caller is pinned.
struct CoalesceGuard {
    state: Arc<Mutex<CacheInner>>,
    key: String,
    flight_id: u64,
    armed: bool,
}

impl CoalesceGuard {
    #[inline]
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CoalesceGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let to_cancel = {
            let mut inner = self.state.lock();
            if let Some(entry) = inner.in_flight.get_mut(&self.key) {
                if entry.id == self.flight_id {
                    entry.abortable = entry.abortable.saturating_sub(1);
                    if !entry.pinned && entry.abortable == 0 {
                        inner.in_flight.remove(&self.key).map(|e| e.cancel)
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(tok) = to_cancel {
            tok.cancel();
        }
    }
}

/// Opt-in TTL caching and in-flight coalescing wrapper around any [`RequestTransport`].
pub struct InfoCacheTransport {
    inner: Arc<dyn RequestTransport>,
    ttl_ms: u64,
    ttl_by_type: HashMap<String, u64>,
    max_size: usize,
    coalesce: CoalescePolicy,
    runtime: Arc<dyn Runtime>,
    state: Arc<Mutex<CacheInner>>,
}

impl fmt::Debug for InfoCacheTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InfoCacheTransport")
            .field("is_testnet", &self.inner.is_testnet())
            .field("ttl_ms", &self.ttl_ms)
            .field("max_size", &self.max_size)
            .field("coalesce", &self.coalesce)
            .finish()
    }
}

impl InfoCacheTransport {
    /// Wraps `inner` with TTL caching for [`INFO_CACHEABLE_TYPES`] and optional coalescing.
    pub fn new(inner: Arc<dyn RequestTransport>, options: InfoCacheOptions) -> Result<Self> {
        if options.max_size < 1 {
            return Err(HyperliquidError::validation(format!(
                "InfoCacheTransport: max_size must be a positive integer (got {})",
                options.max_size
            )));
        }
        Ok(Self {
            inner,
            ttl_ms: options.ttl_ms,
            ttl_by_type: options.ttl_by_type,
            max_size: options.max_size,
            coalesce: options.coalesce,
            runtime: options.runtime.unwrap_or_else(SystemRuntime::shared),
            state: Arc::new(Mutex::new(CacheInner::new())),
        })
    }

    /// Returns a reference to the wrapped underlying transport.
    pub fn inner(&self) -> &Arc<dyn RequestTransport> {
        &self.inner
    }

    /// Drops every cached entry and detaches any currently tracked in-flight coalesced entries.
    ///
    /// Requests already in flight still settle for callers already awaiting them, while later
    /// calls start fresh requests.
    pub fn clear(&self) {
        let mut guard = self.state.lock();
        guard.entries.clear();
        guard.by_expiry.clear();
        guard.by_insertion.clear();
        guard.in_flight.clear();
    }

    fn should_coalesce(&self, req_type: Option<&str>) -> bool {
        let Some(kind) = req_type else {
            return false;
        };
        match &self.coalesce {
            CoalescePolicy::None => false,
            CoalescePolicy::All => true,
            CoalescePolicy::Types(set) => set.contains(kind),
        }
    }

    async fn request_cached(
        &self,
        req_type: &str,
        payload: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        let ttl = self
            .ttl_by_type
            .get(req_type)
            .copied()
            .unwrap_or(self.ttl_ms);
        if ttl == 0 {
            return self.inner.request(Endpoint::Info, payload, cancel).await;
        }

        let key = stable_key(payload);
        let now = self.runtime.monotonic_ms();

        enum Lookup {
            Ready(Value),
            Join(OutcomeRx),
            Miss {
                id: u64,
                tx: watch::Sender<Option<SharedOutcome>>,
                rx: OutcomeRx,
            },
        }

        let lookup = {
            let mut guard = self.state.lock();
            if let Some(hit) = guard.entries.get(&key) {
                if hit.expires_at > now {
                    match &hit.state {
                        EntryState::Ready(val) => Lookup::Ready(val.clone()),
                        EntryState::InFlight(rx) => Lookup::Join(rx.clone()),
                    }
                } else {
                    guard.remove_entry(&key);
                    guard.evict_to_fit(now, self.max_size);
                    let id = guard.alloc_id();
                    let expires_at = if ttl == u64::MAX {
                        f64::INFINITY
                    } else {
                        now + ttl as f64
                    };
                    let (tx, rx) = watch::channel(None);
                    guard.insert_entry(key.clone(), id, expires_at, rx.clone());
                    Lookup::Miss { id, tx, rx }
                }
            } else {
                guard.evict_to_fit(now, self.max_size);
                let id = guard.alloc_id();
                let expires_at = if ttl == u64::MAX {
                    f64::INFINITY
                } else {
                    now + ttl as f64
                };
                let (tx, rx) = watch::channel(None);
                guard.insert_entry(key.clone(), id, expires_at, rx.clone());
                Lookup::Miss { id, tx, rx }
            }
        };

        match lookup {
            Lookup::Ready(val) => Ok(val),
            Lookup::Join(rx) => await_shared_outcome(rx).await,
            Lookup::Miss { id, tx, rx } => {
                let inner = Arc::clone(&self.inner);
                let payload_owned = payload.clone();
                let state = Arc::clone(&self.state);
                let key_owned = key;

                tokio::spawn(async move {
                    let res = inner.request(Endpoint::Info, &payload_owned, cancel).await;
                    let shared: SharedOutcome = match res {
                        Ok(val) => {
                            let mut guard = state.lock();
                            if let Some(entry) = guard.entries.get_mut(&key_owned) {
                                if entry.id == id {
                                    entry.state = EntryState::Ready(val.clone());
                                }
                            }
                            Ok(val)
                        }
                        Err(err) => {
                            let mut guard = state.lock();
                            guard.remove_entry_if_id(&key_owned, id);
                            Err(Arc::new(err))
                        }
                    };
                    let _ = tx.send(Some(shared));
                });

                await_shared_outcome(rx).await
            }
        }
    }

    async fn request_coalesced(
        &self,
        payload: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        if cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(HyperliquidError::transport("Request aborted"));
        }

        let key = stable_key(payload);
        let (flight_id, rx, spawn_spec) = {
            let mut guard = self.state.lock();
            let mut spawn_spec = None;
            if !guard.in_flight.contains_key(&key) {
                let id = guard.alloc_id();
                let (tx, rx) = watch::channel(None);
                let shared_cancel = CancellationToken::new();
                guard.in_flight.insert(
                    key.clone(),
                    InFlightEntry {
                        id,
                        rx,
                        cancel: shared_cancel.clone(),
                        abortable: 0,
                        pinned: false,
                    },
                );
                spawn_spec = Some((id, tx, shared_cancel));
            }
            let entry = guard
                .in_flight
                .get_mut(&key)
                .expect("in_flight entry just verified or inserted");
            if cancel.is_none() {
                entry.pinned = true;
            } else {
                entry.abortable += 1;
            }
            (entry.id, entry.rx.clone(), spawn_spec)
        };

        if let Some((id, tx, shared_cancel)) = spawn_spec {
            let inner = Arc::clone(&self.inner);
            let payload_owned = payload.clone();
            let state = Arc::clone(&self.state);
            let key_owned = key.clone();

            tokio::spawn(async move {
                let res = inner
                    .request(Endpoint::Info, &payload_owned, Some(shared_cancel))
                    .await;
                {
                    let mut guard = state.lock();
                    if guard.in_flight.get(&key_owned).is_some_and(|e| e.id == id) {
                        guard.in_flight.remove(&key_owned);
                    }
                }
                let shared = res.map_err(Arc::new);
                let _ = tx.send(Some(shared));
            });
        }

        let Some(caller_cancel) = cancel else {
            return await_shared_outcome(rx).await;
        };

        let mut waiter_guard = CoalesceGuard {
            state: Arc::clone(&self.state),
            key,
            flight_id,
            armed: true,
        };

        tokio::select! {
            biased;
            _ = caller_cancel.cancelled() => {
                // Dropping waiter_guard decrements abortable & cancels shared request if last waiter.
                Err(HyperliquidError::transport("Request aborted"))
            }
            res = await_shared_outcome(rx) => {
                waiter_guard.disarm();
                res
            }
        }
    }
}

#[async_trait]
impl RequestTransport for InfoCacheTransport {
    #[inline]
    fn is_testnet(&self) -> bool {
        self.inner.is_testnet()
    }

    async fn request(
        &self,
        endpoint: Endpoint,
        payload: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        if endpoint == Endpoint::Info {
            let req_type = payload.get("type").and_then(Value::as_str);
            if let Some(kind) = req_type {
                if is_cacheable_type(kind) {
                    return self.request_cached(kind, payload, cancel).await;
                }
            }
            if self.should_coalesce(req_type) {
                return self.request_coalesced(payload, cancel).await;
            }
        }
        self.inner.request(endpoint, payload, cancel).await
    }

    async fn request_raw_json(
        &self,
        endpoint: Endpoint,
        raw_json: String,
        payload_for_billing: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        if endpoint == Endpoint::Info {
            let req_type = payload_for_billing.get("type").and_then(Value::as_str);
            if req_type.is_some_and(is_cacheable_type) || self.should_coalesce(req_type) {
                return self.request(endpoint, payload_for_billing, cancel).await;
            }
        }
        self.inner
            .request_raw_json(endpoint, raw_json, payload_for_billing, cancel)
            .await
    }
}

/// Returns `true` when `req_type` is on [`INFO_CACHEABLE_TYPES`].
#[inline]
pub fn is_cacheable_type(req_type: &str) -> bool {
    INFO_CACHEABLE_TYPES.contains(&req_type)
}

/// Recursively builds a canonical key-sorted JSON cache key for `value`, so objects differing
/// only in key order share one entry.
pub fn stable_key(value: &Value) -> String {
    let mut out = String::with_capacity(64);
    write_stable_key(value, &mut out);
    out
}

fn write_stable_key(value: &Value, out: &mut String) {
    enum Work<'a> {
        Val(&'a Value),
        Key(&'a str),
        Lit(char),
    }

    let mut stack = vec![Work::Val(value)];
    while let Some(item) = stack.pop() {
        match item {
            Work::Lit(ch) => out.push(ch),
            Work::Key(k) => {
                write_json_string(k, out);
                out.push(':');
            }
            Work::Val(v) => match v {
                Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
                    let s = serde_json::to_string(v).unwrap_or_else(|_| "null".to_owned());
                    out.push_str(&s);
                }
                Value::Array(arr) => {
                    out.push('[');
                    stack.push(Work::Lit(']'));
                    for (i, elem) in arr.iter().enumerate().rev() {
                        stack.push(Work::Val(elem));
                        if i > 0 {
                            stack.push(Work::Lit(','));
                        }
                    }
                }
                Value::Object(map) => match map.len() {
                    0 => out.push_str("{}"),
                    1 => {
                        let (k, val) = map.iter().next().expect("len == 1");
                        out.push('{');
                        stack.push(Work::Lit('}'));
                        stack.push(Work::Val(val));
                        stack.push(Work::Key(k.as_str()));
                    }
                    2 => {
                        let mut iter = map.iter();
                        let (k0, v0) = iter.next().expect("len == 2");
                        let (k1, v1) = iter.next().expect("len == 2");
                        let ((a, va), (b, vb)) = if k0 <= k1 {
                            ((k0.as_str(), v0), (k1.as_str(), v1))
                        } else {
                            ((k1.as_str(), v1), (k0.as_str(), v0))
                        };
                        out.push('{');
                        stack.push(Work::Lit('}'));
                        stack.push(Work::Val(vb));
                        stack.push(Work::Key(b));
                        stack.push(Work::Lit(','));
                        stack.push(Work::Val(va));
                        stack.push(Work::Key(a));
                    }
                    _ => {
                        let mut pairs: Vec<(&str, &Value)> =
                            map.iter().map(|(k, val)| (k.as_str(), val)).collect();
                        pairs.sort_unstable_by(|a, b| a.0.cmp(b.0));
                        out.push('{');
                        stack.push(Work::Lit('}'));
                        for (i, (k, val)) in pairs.into_iter().enumerate().rev() {
                            stack.push(Work::Val(val));
                            stack.push(Work::Key(k));
                            if i > 0 {
                                stack.push(Work::Lit(','));
                            }
                        }
                    }
                },
            },
        }
    }
}

#[inline]
fn write_json_string(s: &str, out: &mut String) {
    let encoded = serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_owned());
    out.push_str(&encoded);
}

async fn await_shared_outcome(mut rx: OutcomeRx) -> Result<Value> {
    loop {
        if let Some(outcome) = rx.borrow().as_ref() {
            return match outcome {
                Ok(val) => Ok(val.clone()),
                Err(err) => Err(clone_error(err)),
            };
        }
        if rx.changed().await.is_err() {
            return Err(HyperliquidError::transport(
                "InfoCacheTransport: shared in-flight request dropped",
            ));
        }
    }
}

fn clone_error(err: &HyperliquidError) -> HyperliquidError {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::runtime::FakeRuntime;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering};
    use tokio::sync::watch;

    struct CountingTransport {
        calls: AtomicUsize,
        fail_next: AtomicBool,
        gate: Option<watch::Receiver<usize>>,
        cancelled: AtomicBool,
    }

    impl CountingTransport {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                fail_next: AtomicBool::new(false),
                gate: None,
                cancelled: AtomicBool::new(false),
            }
        }
    }

    #[async_trait]
    impl RequestTransport for CountingTransport {
        fn is_testnet(&self) -> bool {
            false
        }

        async fn request(
            &self,
            _endpoint: Endpoint,
            payload: &Value,
            cancel: Option<CancellationToken>,
        ) -> Result<Value> {
            let n = self.calls.fetch_add(1, AtomicOrdering::SeqCst) + 1;
            if let Some(ref gate) = self.gate {
                let mut rx = gate.clone();
                if let Some(tok) = cancel {
                    tokio::select! {
                        _ = tok.cancelled() => {
                            self.cancelled.store(true, AtomicOrdering::SeqCst);
                            return Err(HyperliquidError::transport("Request aborted"));
                        }
                        _ = rx.wait_for(|&released| released >= n) => {}
                    }
                } else {
                    let _ = rx.wait_for(|&released| released >= n).await;
                }
            }
            if self.fail_next.swap(false, AtomicOrdering::SeqCst) {
                return Err(HyperliquidError::transport("upstream failed"));
            }
            Ok(json!({ "call": n, "payload": payload }))
        }
    }

    #[test]
    fn stable_key_sorts_keys_recursively() {
        let a = json!({ "type": "marginTable", "id": 1, "dex": "abc", "nested": { "z": 1, "a": 2 } });
        let b = json!({ "nested": { "a": 2, "z": 1 }, "dex": "abc", "type": "marginTable", "id": 1 });
        assert_eq!(stable_key(&a), stable_key(&b));
    }

    #[tokio::test]
    async fn caches_allowlisted_evicts_expired_and_errors_and_clears() {
        let inner = Arc::new(CountingTransport::new());
        let fake = Arc::new(FakeRuntime::default());
        let mut ttl_by_type = HashMap::new();
        ttl_by_type.insert("marginTable".to_owned(), 100);

        let cache = InfoCacheTransport::new(
            inner.clone(),
            InfoCacheOptions {
                ttl_ms: 1_000,
                ttl_by_type,
                max_size: 2,
                coalesce: CoalescePolicy::None,
                runtime: Some(fake.clone()),
            },
        )
        .unwrap();

        // Hit caches allowlisted meta
        let r1 = cache
            .request(Endpoint::Info, &json!({ "type": "meta" }), None)
            .await
            .unwrap();
        let r2 = cache
            .request(Endpoint::Info, &json!({ "type": "meta" }), None)
            .await
            .unwrap();
        assert_eq!(r1, r2);
        assert_eq!(inner.calls.load(AtomicOrdering::SeqCst), 1);

        // Non-allowlisted bypasses cache
        cache
            .request(Endpoint::Info, &json!({ "type": "allMids" }), None)
            .await
            .unwrap();
        cache
            .request(Endpoint::Info, &json!({ "type": "allMids" }), None)
            .await
            .unwrap();
        assert_eq!(inner.calls.load(AtomicOrdering::SeqCst), 3);

        // Fill max_size=2 with short-TTL marginTable
        cache
            .request(Endpoint::Info, &json!({ "type": "marginTable", "id": 1 }), None)
            .await
            .unwrap();
        assert_eq!(inner.calls.load(AtomicOrdering::SeqCst), 4);

        // Expire marginTable (100ms), meta (1000ms) is still fresh.
        // Adding spotMeta should evict expired marginTable, NOT fresh meta!
        fake.advance_ms(200.0);
        cache
            .request(Endpoint::Info, &json!({ "type": "spotMeta" }), None)
            .await
            .unwrap();
        assert_eq!(inner.calls.load(AtomicOrdering::SeqCst), 5);
        // meta is still cached!
        cache
            .request(Endpoint::Info, &json!({ "type": "meta" }), None)
            .await
            .unwrap();
        assert_eq!(inner.calls.load(AtomicOrdering::SeqCst), 5);

        // Failed request is evicted so next call retries
        cache.clear();
        inner.fail_next.store(true, AtomicOrdering::SeqCst);
        assert!(cache
            .request(Endpoint::Info, &json!({ "type": "meta" }), None)
            .await
            .is_err());
        assert!(cache
            .request(Endpoint::Info, &json!({ "type": "meta" }), None)
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn coalesces_concurrent_non_allowlisted_and_detaches_individual_aborts() {
        let (gate_tx, gate_rx) = tokio::sync::watch::channel(0usize);
        let inner = Arc::new(CountingTransport {
            calls: AtomicUsize::new(0),
            fail_next: AtomicBool::new(false),
            gate: Some(gate_rx),
            cancelled: AtomicBool::new(false),
        });
        let cache = Arc::new(
            InfoCacheTransport::new(
                inner.clone(),
                InfoCacheOptions {
                    coalesce: CoalescePolicy::Types(["allMids".to_owned()].into_iter().collect()),
                    ..Default::default()
                },
            )
            .unwrap(),
        );

        let c1 = CancellationToken::new();
        let c2 = CancellationToken::new();

        let t1 = Arc::clone(&cache);
        let tok1 = c1.clone();
        let h1 = tokio::spawn(async move {
            t1.request(Endpoint::Info, &json!({ "type": "allMids" }), Some(tok1))
                .await
        });

        let t2 = Arc::clone(&cache);
        let tok2 = c2.clone();
        let h2 = tokio::spawn(async move {
            t2.request(Endpoint::Info, &json!({ "type": "allMids" }), Some(tok2))
                .await
        });

        // Wait deterministically until both callers have coalesced onto the single in-flight call.
        for _ in 0..1000 {
            let ready = {
                let st = cache.state.lock();
                inner.calls.load(AtomicOrdering::SeqCst) == 1
                    && st.in_flight.values().any(|e| e.abortable == 2)
            };
            if ready {
                break;
            }
            tokio::task::yield_now().await;
        }
        // Only ONE upstream call should have started, with both abortable callers attached.
        assert_eq!(inner.calls.load(AtomicOrdering::SeqCst), 1);
        assert!(cache.state.lock().in_flight.values().any(|e| e.abortable == 2));

        // Abort caller 1 only — caller 2 keeps shared request alive
        c1.cancel();
        assert!(h1.await.unwrap().unwrap_err().is_aborted());
        assert!(!inner.cancelled.load(AtomicOrdering::SeqCst));

        // Release gate for call #1 -> caller 2 gets response
        let _ = gate_tx.send(1);
        let res2 = h2.await.unwrap().unwrap();
        assert_eq!(res2["call"], json!(1));

        // Nothing is cached after settling: next call starts a second upstream call
        let t3 = Arc::clone(&cache);
        let h3 = tokio::spawn(async move {
            t3.request(Endpoint::Info, &json!({ "type": "allMids" }), None)
                .await
        });
        // watch::Sender is stateful, so sending 2 cannot be lost even if h3 has not yet polled gate.
        let _ = gate_tx.send(2);
        let res3 = h3.await.unwrap().unwrap();
        assert_eq!(res3["call"], json!(2));
    }
}
