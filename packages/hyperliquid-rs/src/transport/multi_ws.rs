//! Multi-upstream WebSocket subscription transport with active-active racing
//! and zero-gap hot-standby failover.
//!
//! Mirrors `packages/hyperliquid/src/transport/_multiWs.ts`.

use crate::errors::{HyperliquidError, Result};
use crate::transport::base::{
    SubscribeOptions, Subscription, SubscriptionListener, SubscriptionTransport,
};
use crate::transport::runtime::{Runtime, SystemRuntime};
use async_trait::async_trait;
use parking_lot::Mutex;
use rustc_hash::FxHashSet;
use serde_json::Value;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// Delivery strategy across upstreams in [`MultiWebSocketTransport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MultiWebSocketMode {
    /// `"race"` on keyed/monotonic channels (`l2Book`, `bbo`, `trades`, `orderUpdates`, `userFills`,
    /// or when a custom `dedup` extractor is configured); `"standby"` on all other channels.
    #[default]
    Auto,
    /// Active-active racing on every channel.
    Race,
    /// Hot-standby with 0 ms cutover on error or stall on every channel.
    Standby,
}

/// Named subscription upstream entry for [`MultiWebSocketTransport`].
#[derive(Clone)]
pub struct MultiWebSocketUpstream {
    pub name: String,
    pub transport: Arc<dyn SubscriptionTransport>,
}

impl MultiWebSocketUpstream {
    pub fn new(name: impl Into<String>, transport: Arc<dyn SubscriptionTransport>) -> Self {
        Self {
            name: name.into(),
            transport,
        }
    }
}

/// Custom deduplication token returned by a custom `dedup` extractor.
#[derive(Debug, Clone, PartialEq)]
pub enum FrameDedupToken {
    Monotonic(f64),
    Id(String),
}

/// Custom deduplication extractor callback.
pub type FrameDedupFn = Arc<dyn Fn(&str, &Value) -> Option<FrameDedupToken> + Send + Sync>;

/// Configuration options for [`MultiWebSocketTransport`].
#[derive(Clone)]
pub struct MultiWebSocketTransportOptions {
    pub mode: MultiWebSocketMode,
    /// Milliseconds of silence from the active upstream in `Standby` mode before a fresh frame
    /// from a backup triggers immediate cutover. `None` cuts over only on errors. Default: `Some(3_000)`.
    pub stall_timeout_ms: Option<u64>,
    /// Maximum unique event IDs retained per subscription for `trades`/`orderUpdates`/`userFills`.
    /// Default: `2_048`.
    pub dedup_cache_size: usize,
    /// Optional clock source for standby stall detection.
    pub runtime: Option<Arc<dyn Runtime>>,
    /// Optional custom deduplication extractor for `Auto`/`Race` mode.
    pub dedup: Option<FrameDedupFn>,
}

impl Default for MultiWebSocketTransportOptions {
    fn default() -> Self {
        Self {
            mode: MultiWebSocketMode::Auto,
            stall_timeout_ms: Some(3_000),
            dedup_cache_size: 2_048,
            runtime: None,
            dedup: None,
        }
    }
}

/// Point-in-time delivery, deduplication, and cutover telemetry for one upstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiWebSocketUpstreamStats {
    pub name: String,
    pub frames_received: u64,
    pub frames_delivered: u64,
    pub duplicates_dropped: u64,
    pub cutovers_to: u64,
    pub active_subscriptions: usize,
    pub errors: u64,
}

struct UpstreamMetric {
    name: String,
    transport: Arc<dyn SubscriptionTransport>,
    frames_received: AtomicU64,
    frames_delivered: AtomicU64,
    duplicates_dropped: AtomicU64,
    cutovers_to: AtomicU64,
    active_subscriptions: AtomicUsize,
    errors: AtomicU64,
}

#[inline]
fn is_builtin_race_channel(channel: &str) -> bool {
    matches!(
        channel,
        "l2Book" | "bbo" | "trades" | "orderUpdates" | "userFills"
    )
}

/// Active-active / hot-standby multi-upstream WebSocket subscription transport.
pub struct MultiWebSocketTransport {
    upstreams: Arc<Vec<UpstreamMetric>>,
    runtime: Arc<dyn Runtime>,
    mode: MultiWebSocketMode,
    stall_timeout_ms: Option<u64>,
    dedup_cache_size: usize,
    dedup: Option<FrameDedupFn>,
}

impl MultiWebSocketTransport {
    /// Creates a new `MultiWebSocketTransport` fanning out across `upstreams`.
    ///
    /// Returns a validation error if `upstreams` is empty.
    pub fn new(
        upstreams: Vec<MultiWebSocketUpstream>,
        options: MultiWebSocketTransportOptions,
    ) -> Result<Self> {
        if upstreams.is_empty() {
            return Err(HyperliquidError::validation(
                "MultiWebSocketTransport requires at least one upstream",
            ));
        }
        const MAX_DEDUP_CACHE_SIZE: usize = 1_000_000;
        if options.dedup_cache_size > MAX_DEDUP_CACHE_SIZE {
            return Err(HyperliquidError::validation(format!(
                "MultiWebSocketTransport: dedup_cache_size ({}) exceeds maximum {MAX_DEDUP_CACHE_SIZE}",
                options.dedup_cache_size
            )));
        }
        let metrics = upstreams
            .into_iter()
            .map(|u| UpstreamMetric {
                name: u.name,
                transport: u.transport,
                frames_received: AtomicU64::new(0),
                frames_delivered: AtomicU64::new(0),
                duplicates_dropped: AtomicU64::new(0),
                cutovers_to: AtomicU64::new(0),
                active_subscriptions: AtomicUsize::new(0),
                errors: AtomicU64::new(0),
            })
            .collect();

        Ok(Self {
            upstreams: Arc::new(metrics),
            runtime: options.runtime.unwrap_or_else(SystemRuntime::shared),
            mode: options.mode,
            stall_timeout_ms: options.stall_timeout_ms,
            dedup_cache_size: options.dedup_cache_size.max(1),
            dedup: options.dedup,
        })
    }

    /// Returns a point-in-time delivery, deduplication, and cutover snapshot for every upstream.
    pub fn stats(&self) -> Vec<MultiWebSocketUpstreamStats> {
        self.upstreams
            .iter()
            .map(|u| MultiWebSocketUpstreamStats {
                name: u.name.clone(),
                frames_received: u.frames_received.load(Ordering::Relaxed),
                frames_delivered: u.frames_delivered.load(Ordering::Relaxed),
                duplicates_dropped: u.duplicates_dropped.load(Ordering::Relaxed),
                cutovers_to: u.cutovers_to.load(Ordering::Relaxed),
                active_subscriptions: u.active_subscriptions.load(Ordering::Relaxed),
                errors: u.errors.load(Ordering::Relaxed),
            })
            .collect()
    }
}

struct GroupState {
    closed: bool,
    resolved: bool,
    pending_count: usize,
    live: Vec<bool>,
    handles: Vec<Option<Subscription>>,
    last_frame_at: Vec<f64>,
    active_index: Option<usize>,
    race_filter: Option<RaceFilter>,
    first_resolve_tx: Option<oneshot::Sender<Result<()>>>,
    failure_token: CancellationToken,
    failure_reason: Arc<Mutex<Option<String>>>,
    on_error: Option<Arc<dyn Fn(&HyperliquidError) + Send + Sync>>,
}

impl GroupState {
    #[inline]
    fn all_dead(&self) -> bool {
        self.pending_count == 0 && !self.live.iter().any(|&alive| alive)
    }

    /// Triggers terminal failure once all upstreams have failed.
    /// Returns optional `(on_error, failure_token)` to fire AFTER releasing the mutex.
    fn finish_if_all_dead(
        &mut self,
        err: HyperliquidError,
    ) -> Option<(Option<Arc<dyn Fn(&HyperliquidError) + Send + Sync>>, CancellationToken, HyperliquidError)> {
        if !self.all_dead() || self.closed {
            return None;
        }
        self.closed = true;
        if !self.resolved {
            if let Some(tx) = self.first_resolve_tx.take() {
                let _ = tx.send(Err(err));
            }
            return None;
        }
        *self.failure_reason.lock() = Some(err.to_string());
        let cb = self.on_error.take();
        let tok = self.failure_token.clone();
        Some((cb, tok, err))
    }
}

#[async_trait]
impl SubscriptionTransport for MultiWebSocketTransport {
    fn is_testnet(&self) -> bool {
        self.upstreams
            .first()
            .is_some_and(|u| u.transport.is_testnet())
    }

    async fn subscribe(
        &self,
        channel: &str,
        payload: Value,
        listener: SubscriptionListener,
        options: SubscribeOptions,
    ) -> Result<Subscription> {
        if options.cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Err(HyperliquidError::transport("Subscription aborted"));
        }

        let use_race = self.mode == MultiWebSocketMode::Race
            || (self.mode == MultiWebSocketMode::Auto
                && (is_builtin_race_channel(channel) || self.dedup.is_some()));

        let count = self.upstreams.len();
        let (tx, rx) = oneshot::channel::<Result<()>>();
        let failure_token = CancellationToken::new();
        let failure_reason = Arc::new(Mutex::new(None));

        let group = Arc::new(Mutex::new(GroupState {
            closed: false,
            resolved: false,
            pending_count: count,
            live: vec![false; count],
            handles: (0..count).map(|_| None).collect(),
            last_frame_at: vec![0.0; count],
            active_index: None,
            race_filter: use_race.then(|| {
                RaceFilter::new(
                    channel.to_owned(),
                    self.dedup_cache_size,
                    self.dedup.clone(),
                    self.runtime.clone(),
                )
            }),
            first_resolve_tx: Some(tx),
            failure_token: failure_token.clone(),
            failure_reason: failure_reason.clone(),
            on_error: options.on_error.clone(),
        }));

        for i in 0..count {
            let upstreams = self.upstreams.clone();
            let runtime = self.runtime.clone();
            let stall_timeout_ms = self.stall_timeout_ms;
            let group_ev = group.clone();
            let group_err = group.clone();
            let group_task = group.clone();
            let listener_ev = listener.clone();
            let channel_owned = channel.to_owned();
            let payload_clone = payload.clone();
            let cancel_opt = options.cancel.clone();
            let decode_err_opt = options.on_decode_error.clone();

            let upstreams_ev = upstreams.clone();
            let on_event: SubscriptionListener = Arc::new(move |value: Value| {
                let deliver = {
                    let mut st = group_ev.lock();
                    if st.closed {
                        return;
                    }
                    upstreams_ev[i]
                        .frames_received
                        .fetch_add(1, Ordering::Relaxed);
                    let now = runtime.monotonic_ms();
                    st.last_frame_at[i] = now;

                    if let Some(ref mut filter) = st.race_filter {
                        match filter.filter(value) {
                            Some(out) => {
                                upstreams_ev[i]
                                    .frames_delivered
                                    .fetch_add(1, Ordering::Relaxed);
                                Some(out)
                            }
                            None => {
                                upstreams_ev[i]
                                    .duplicates_dropped
                                    .fetch_add(1, Ordering::Relaxed);
                                None
                            }
                        }
                    } else {
                        let should_deliver = match st.active_index {
                            None => {
                                st.active_index = Some(i);
                                true
                            }
                            Some(active) if active == i => true,
                            Some(active) => {
                                let active_alive = st.live[active];
                                let active_stalled = stall_timeout_ms.is_some_and(|timeout| {
                                    now - st.last_frame_at[active] >= timeout as f64
                                });
                                if !active_alive || active_stalled {
                                    st.active_index = Some(i);
                                    upstreams_ev[i]
                                        .cutovers_to
                                        .fetch_add(1, Ordering::Relaxed);
                                    true
                                } else {
                                    upstreams_ev[i]
                                        .duplicates_dropped
                                        .fetch_add(1, Ordering::Relaxed);
                                    false
                                }
                            }
                        };
                        if should_deliver {
                            upstreams_ev[i]
                                .frames_delivered
                                .fetch_add(1, Ordering::Relaxed);
                            Some(value)
                        } else {
                            None
                        }
                    }
                };

                if let Some(val) = deliver {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        (listener_ev)(val);
                    }));
                }
            });

            let upstreams_err = upstreams.clone();
            let on_upstream_error: Arc<dyn Fn(&HyperliquidError) + Send + Sync> =
                Arc::new(move |err: &HyperliquidError| {
                    let terminal = {
                        let mut st = group_err.lock();
                        if st.live[i] {
                            st.live[i] = false;
                            upstreams_err[i]
                                .active_subscriptions
                                .fetch_sub(1, Ordering::Relaxed);
                        }
                        st.handles[i] = None;
                        upstreams_err[i].errors.fetch_add(1, Ordering::Relaxed);
                        if st.closed {
                            return;
                        }
                        if st.race_filter.is_none() && st.active_index == Some(i) {
                            if let Some(next) = st.live.iter().position(|&alive| alive) {
                                st.active_index = Some(next);
                                upstreams_err[next]
                                    .cutovers_to
                                    .fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        let cloned_err = HyperliquidError::transport(err.to_string());
                        st.finish_if_all_dead(cloned_err)
                    };

                    if let Some((cb, tok, err)) = terminal {
                        tok.cancel();
                        if let Some(f) = cb {
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                f(&err);
                            }));
                        }
                    }
                });

            let runtime_task = self.runtime.clone();
            tokio::spawn(async move {
                let sub_opts = SubscribeOptions {
                    cancel: cancel_opt,
                    on_error: Some(on_upstream_error),
                    on_decode_error: decode_err_opt,
                };
                let res = upstreams[i]
                    .transport
                    .subscribe(&channel_owned, payload_clone, on_event, sub_opts)
                    .await;

                match res {
                    Ok(handle) => {
                        let late_handle = {
                            let mut st = group_task.lock();
                            st.pending_count = st.pending_count.saturating_sub(1);
                            if st.closed {
                                Some(handle)
                            } else {
                                st.handles[i] = Some(handle);
                                st.live[i] = true;
                                upstreams[i]
                                    .active_subscriptions
                                    .fetch_add(1, Ordering::Relaxed);
                                if st.active_index.is_none() {
                                    st.active_index = Some(i);
                                    st.last_frame_at[i] = runtime_task.monotonic_ms();
                                }
                                if !st.resolved {
                                    st.resolved = true;
                                    if let Some(tx) = st.first_resolve_tx.take() {
                                        let _ = tx.send(Ok(()));
                                    }
                                }
                                None
                            }
                        };
                        if let Some(h) = late_handle {
                            let _ = h.unsubscribe().await;
                        }
                    }
                    Err(err) => {
                        let terminal = {
                            let mut st = group_task.lock();
                            st.pending_count = st.pending_count.saturating_sub(1);
                            upstreams[i].errors.fetch_add(1, Ordering::Relaxed);
                            st.finish_if_all_dead(err)
                        };
                        if let Some((cb, tok, err)) = terminal {
                            tok.cancel();
                            if let Some(f) = cb {
                                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    f(&err);
                                }));
                            }
                        }
                    }
                }
            });
        }

        // Wait for first upstream confirmation, all upstreams failing, or caller cancellation.
        let wait_res = if let Some(ref cancel) = options.cancel {
            tokio::select! {
                res = rx => res.unwrap_or_else(|_| Err(HyperliquidError::transport("All WebSocket upstreams failed"))),
                _ = cancel.cancelled() => {
                    let to_unsub = {
                        let mut st = group.lock();
                        st.closed = true;
                        let mut handles = Vec::new();
                        for i in 0..count {
                            if st.live[i] {
                                st.live[i] = false;
                                self.upstreams[i].active_subscriptions.fetch_sub(1, Ordering::Relaxed);
                            }
                            if let Some(h) = st.handles[i].take() {
                                handles.push(h);
                            }
                        }
                        handles
                    };
                    for h in to_unsub {
                        let _ = h.unsubscribe().await;
                    }
                    Err(HyperliquidError::transport("Subscription aborted"))
                }
            }
        } else {
            rx.await
                .unwrap_or_else(|_| Err(HyperliquidError::transport("All WebSocket upstreams failed")))
        };

        wait_res?;

        let group_unsub = group.clone();
        let upstreams_unsub = self.upstreams.clone();
        Ok(Subscription::new(
            Box::new(move || {
                Box::pin(async move {
                    let handles = {
                        let mut st = group_unsub.lock();
                        st.closed = true;
                        let mut out = Vec::new();
                        for i in 0..upstreams_unsub.len() {
                            if st.live[i] {
                                st.live[i] = false;
                                upstreams_unsub[i]
                                    .active_subscriptions
                                    .fetch_sub(1, Ordering::Relaxed);
                            }
                            if let Some(h) = st.handles[i].take() {
                                out.push(h);
                            }
                        }
                        out
                    };
                    futures_util::future::join_all(handles.into_iter().map(|h| async move {
                        let _ = h.unsubscribe().await;
                    }))
                    .await;
                    Ok(())
                })
            }),
            failure_token,
            failure_reason,
        ))
    }
}

// =============================================================================
// Bounded O(1) FIFO ring dedup set + RaceFilter
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum DedupKey {
    U64(u64),
    I64(i64),
    Str(String),
}

/// Fixed-capacity O(1) FIFO ring set for bounded event-ID deduplication.
struct BoundedIdSet {
    set: FxHashSet<DedupKey>,
    ring: Vec<Option<DedupKey>>,
    cursor: usize,
}

impl BoundedIdSet {
    fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            set: FxHashSet::with_capacity_and_hasher(cap, Default::default()),
            ring: vec![None; cap],
            cursor: 0,
        }
    }

    #[inline]
    fn contains(&self, key: &DedupKey) -> bool {
        self.set.contains(key)
    }

    /// Inserts `key` and returns `true` if unseen; evicts the oldest entry when full.
    fn insert(&mut self, key: DedupKey) -> bool {
        if self.set.contains(&key) {
            return false;
        }
        if let Some(evicted) = self.ring[self.cursor].take() {
            self.set.remove(&evicted);
        }
        self.ring[self.cursor] = Some(key.clone());
        self.cursor = (self.cursor + 1) % self.ring.len();
        self.set.insert(key);
        true
    }
}

#[inline]
fn number_to_dedup_key(v: &Value) -> Option<DedupKey> {
    if let Some(u) = v.as_u64() {
        Some(DedupKey::U64(u))
    } else if let Some(i) = v.as_i64() {
        Some(DedupKey::I64(i))
    } else if let Some(f) = v.as_f64() {
        Some(DedupKey::Str(f.to_string()))
    } else {
        None
    }
}

/// Maximum permitted future clock skew for `l2Book`/`bbo` monotonic timestamps (ms).
const MAX_FUTURE_SKEW_MS: f64 = 1_000.0;
/// Largest safe JS integer (`2^53 - 1`), matching TypeScript `Number.isSafeInteger`.
const MAX_SAFE_INT_F64: f64 = 9_007_199_254_740_991.0;

struct RaceFilter {
    channel: String,
    cache_size: usize,
    custom_dedup: Option<FrameDedupFn>,
    runtime: Arc<dyn Runtime>,
    last_monotonic: f64,
    seen_ids: Option<BoundedIdSet>,
    snapshot_delivered: bool,
}

impl RaceFilter {
    fn new(
        channel: String,
        cache_size: usize,
        custom_dedup: Option<FrameDedupFn>,
        runtime: Arc<dyn Runtime>,
    ) -> Self {
        Self {
            channel,
            cache_size,
            custom_dedup,
            runtime,
            last_monotonic: f64::NEG_INFINITY,
            seen_ids: None,
            snapshot_delivered: false,
        }
    }

    #[inline]
    fn ids(&mut self) -> &mut BoundedIdSet {
        let cap = self.cache_size;
        self.seen_ids.get_or_insert_with(|| BoundedIdSet::new(cap))
    }

    fn filter(&mut self, mut value: Value) -> Option<Value> {
        if let Some(ref custom) = self.custom_dedup {
            if let Some(token) = custom(&self.channel, &value) {
                return match token {
                    FrameDedupToken::Monotonic(v) => {
                        if !v.is_finite() || v <= self.last_monotonic {
                            None
                        } else {
                            self.last_monotonic = v;
                            Some(value)
                        }
                    }
                    FrameDedupToken::Id(id) => {
                        if self.ids().insert(DedupKey::Str(id)) {
                            Some(value)
                        } else {
                            None
                        }
                    }
                };
            }
        }

        match self.channel.as_str() {
            "l2Book" | "bbo" => {
                if let Some(time_val) = value.as_object().and_then(|o| o.get("time")) {
                    let time = time_val.as_f64()?;
                    let max_allowed = (self.runtime.now_ms() as f64) + MAX_FUTURE_SKEW_MS;
                    if !time.is_finite()
                        || time < 0.0
                        || time.fract() != 0.0
                        || time > MAX_SAFE_INT_F64
                        || time > max_allowed
                        || time <= self.last_monotonic
                    {
                        return None;
                    }
                    self.last_monotonic = time;
                }
                Some(value)
            }
            "trades" => {
                if let Value::Array(items) = value {
                    let filtered = filter_vec_by_key(items, self.ids(), |item| {
                        item.as_object()
                            .and_then(|o| o.get("tid"))
                            .and_then(number_to_dedup_key)
                    })?;
                    Some(Value::Array(filtered))
                } else {
                    Some(value)
                }
            }
            "orderUpdates" => {
                if let Value::Array(items) = value {
                    let filtered = filter_vec_by_key(items, self.ids(), |item| {
                        let obj = item.as_object()?;
                        let oid_val = obj.get("order")?.as_object()?.get("oid")?;
                        if !oid_val.is_number() {
                            return None;
                        }
                        let status = obj.get("status")?.as_str()?;
                        let ts = match obj.get("statusTimestamp") {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Number(n)) => n.to_string(),
                            Some(Value::Bool(b)) => b.to_string(),
                            _ => String::new(),
                        };
                        Some(DedupKey::Str(format!("{oid_val}:{status}:{ts}")))
                    })?;
                    Some(Value::Array(filtered))
                } else {
                    Some(value)
                }
            }
            "userFills" => {
                let Some(obj) = value.as_object_mut() else {
                    return Some(value);
                };
                if !obj.get("fills").is_some_and(Value::is_array) {
                    return Some(value);
                }
                let is_snapshot = obj
                    .get("isSnapshot")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if is_snapshot {
                    if self.snapshot_delivered {
                        return None;
                    }
                    self.snapshot_delivered = true;
                    let set = self.ids();
                    if let Some(fills) = obj.get("fills").and_then(Value::as_array) {
                        for fill in fills {
                            if let Some(key) = fill
                                .as_object()
                                .and_then(|o| o.get("tid"))
                                .and_then(number_to_dedup_key)
                            {
                                set.insert(key);
                            }
                        }
                    }
                    return Some(value);
                }
                let Some(Value::Array(fills)) = obj.remove("fills") else {
                    return Some(value);
                };
                let filtered = filter_vec_by_key(fills, self.ids(), |fill| {
                    fill.as_object()
                        .and_then(|o| o.get("tid"))
                        .and_then(number_to_dedup_key)
                })?;
                obj.insert("fills".to_owned(), Value::Array(filtered));
                Some(value)
            }
            _ => Some(value),
        }
    }
}

/// Zero-copy fast-path array deduplicator matching `filterItems` in `_multiWs.ts`.
fn filter_vec_by_key<F>(
    items: Vec<Value>,
    seen: &mut BoundedIdSet,
    key_of: F,
) -> Option<Vec<Value>>
where
    F: Fn(&Value) -> Option<DedupKey>,
{
    let keys: Vec<Option<DedupKey>> = items.iter().map(&key_of).collect();
    let mut unseen_count = 0usize;
    for key in &keys {
        if key.as_ref().map_or(true, |k| !seen.contains(k)) {
            unseen_count += 1;
        }
    }
    if unseen_count == 0 {
        return None;
    }
    if unseen_count == items.len() {
        for key in keys.into_iter().flatten() {
            seen.insert(key);
        }
        return Some(items);
    }
    let mut out = Vec::with_capacity(unseen_count);
    for (item, key) in items.into_iter().zip(keys.into_iter()) {
        match key {
            None => out.push(item),
            Some(k) => {
                if seen.insert(k) {
                    out.push(item);
                }
            }
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::runtime::FakeRuntime;
    use serde_json::json;

    struct MockUpstream {
        listeners: Mutex<Vec<SubscriptionListener>>,
        error_cbs: Mutex<Vec<Arc<dyn Fn(&HyperliquidError) + Send + Sync>>>,
        fail_subscribe: bool,
        listeners_tx: tokio::sync::watch::Sender<usize>,
    }

    impl MockUpstream {
        fn new() -> Arc<Self> {
            let (listeners_tx, _) = tokio::sync::watch::channel(0usize);
            Arc::new(Self {
                listeners: Mutex::new(Vec::new()),
                error_cbs: Mutex::new(Vec::new()),
                fail_subscribe: false,
                listeners_tx,
            })
        }

        async fn wait_listeners(&self, expected: usize) {
            let mut rx = self.listeners_tx.subscribe();
            let _ = rx.wait_for(|&n| n >= expected).await;
        }

        fn emit(&self, val: Value) {
            let ls = self.listeners.lock().clone();
            for l in ls {
                l(val.clone());
            }
        }

        fn fail_active(&self, msg: &str) {
            let cbs = self.error_cbs.lock().clone();
            let err = HyperliquidError::transport(msg);
            for cb in cbs {
                cb(&err);
            }
        }
    }

    #[async_trait]
    impl SubscriptionTransport for MockUpstream {
        fn is_testnet(&self) -> bool {
            false
        }

        async fn subscribe(
            &self,
            _channel: &str,
            _payload: Value,
            listener: SubscriptionListener,
            options: SubscribeOptions,
        ) -> Result<Subscription> {
            if self.fail_subscribe {
                return Err(HyperliquidError::transport("upstream down"));
            }
            let count = {
                let mut listeners = self.listeners.lock();
                listeners.push(listener);
                listeners.len()
            };
            if let Some(cb) = options.on_error {
                self.error_cbs.lock().push(cb);
            }
            self.listeners_tx.send_replace(count);
            Ok(Subscription::from_sync(|| {}))
        }
    }

    #[tokio::test]
    async fn race_mode_dedups_l2book_and_trades() {
        let u1 = MockUpstream::new();
        let u2 = MockUpstream::new();
        let multi = MultiWebSocketTransport::new(
            vec![
                MultiWebSocketUpstream::new("a", u1.clone()),
                MultiWebSocketUpstream::new("b", u2.clone()),
            ],
            MultiWebSocketTransportOptions::default(),
        )
        .unwrap();

        let received = Arc::new(Mutex::new(Vec::<Value>::new()));
        let r = received.clone();
        let sub = multi
            .subscribe(
                "l2Book",
                json!({"type": "l2Book", "coin": "BTC"}),
                Arc::new(move |v| r.lock().push(v)),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        // Wait deterministically until both upstreams finish subscribing
        u1.wait_listeners(1).await;
        u2.wait_listeners(1).await;

        u1.emit(json!({"coin": "BTC", "time": 100}));
        u2.emit(json!({"coin": "BTC", "time": 100})); // duplicate
        u2.emit(json!({"coin": "BTC", "time": 200})); // newer wins
        u1.emit(json!({"coin": "BTC", "time": 150})); // stale dropped

        assert_eq!(received.lock().len(), 2);
        let stats = multi.stats();
        assert_eq!(stats[0].frames_delivered, 1);
        assert_eq!(stats[0].duplicates_dropped, 1);
        assert_eq!(stats[1].frames_delivered, 1);
        assert_eq!(stats[1].duplicates_dropped, 1);

        sub.unsubscribe().await.unwrap();
    }

    #[tokio::test]
    async fn standby_mode_cutover_on_stall_and_error() {
        let rt = Arc::new(FakeRuntime::default());
        let u1 = MockUpstream::new();
        let u2 = MockUpstream::new();
        let multi = MultiWebSocketTransport::new(
            vec![
                MultiWebSocketUpstream::new("primary", u1.clone()),
                MultiWebSocketUpstream::new("backup", u2.clone()),
            ],
            MultiWebSocketTransportOptions {
                mode: MultiWebSocketMode::Auto,
                stall_timeout_ms: Some(3_000),
                runtime: Some(rt.clone()),
                ..Default::default()
            },
        )
        .unwrap();

        let received = Arc::new(Mutex::new(Vec::<Value>::new()));
        let r = received.clone();
        let sub = multi
            .subscribe(
                "allMids",
                json!({"type": "allMids"}),
                Arc::new(move |v| r.lock().push(v)),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        u1.wait_listeners(1).await;
        u2.wait_listeners(1).await;

        // Primary delivers; backup dropped while fresh
        u1.emit(json!({"mids": {"BTC": "1"}}));
        rt.advance_ms(1_000.0);
        u2.emit(json!({"mids": {"BTC": "2"}}));
        assert_eq!(received.lock().len(), 1);

        // Stall timeout reached -> backup cuts over at 0 ms!
        rt.advance_ms(2_500.0);
        u2.emit(json!({"mids": {"BTC": "3"}}));
        assert_eq!(received.lock().len(), 2);
        assert_eq!(multi.stats()[1].cutovers_to, 1);

        // Backup errors -> instant cutover back to primary
        u2.fail_active("socket closed");
        u1.emit(json!({"mids": {"BTC": "4"}}));
        assert_eq!(received.lock().len(), 3);
        assert_eq!(multi.stats()[0].cutovers_to, 1);

        sub.unsubscribe().await.unwrap();
    }

    #[tokio::test]
    async fn race_mode_dedups_user_fills_snapshot_and_order_updates() {
        let u1 = MockUpstream::new();
        let u2 = MockUpstream::new();
        let multi = MultiWebSocketTransport::new(
            vec![
                MultiWebSocketUpstream::new("a", u1.clone()),
                MultiWebSocketUpstream::new("b", u2.clone()),
            ],
            MultiWebSocketTransportOptions::default(),
        )
        .unwrap();

        // userFills: snapshot delivered once, incremental partial overlap filtered
        let fills_out = Arc::new(Mutex::new(Vec::<Value>::new()));
        let fo = fills_out.clone();
        let sub_fills = multi
            .subscribe(
                "userFills",
                json!({"type": "userFills", "user": "0x1"}),
                Arc::new(move |v| fo.lock().push(v)),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        u1.wait_listeners(1).await;
        u2.wait_listeners(1).await;

        u1.emit(json!({"isSnapshot": true, "fills": [{"tid": 1}, {"tid": 2}]}));
        u2.emit(json!({"isSnapshot": true, "fills": [{"tid": 1}, {"tid": 2}]})); // duplicate snapshot dropped
        u2.emit(json!({"isSnapshot": false, "fills": [{"tid": 2}, {"tid": 3}]})); // partial overlap -> only tid 3
        u1.emit(json!({"isSnapshot": false, "fills": [{"tid": 3}]})); // all seen -> dropped

        {
            let got = fills_out.lock();
            assert_eq!(got.len(), 2);
            assert_eq!(got[0]["fills"].as_array().unwrap().len(), 2);
            assert_eq!(got[1]["fills"], json!([{"tid": 3}]));
        }
        sub_fills.unsubscribe().await.unwrap();

        // orderUpdates: deduped by oid:status:statusTimestamp
        let orders_out = Arc::new(Mutex::new(Vec::<Value>::new()));
        let oo = orders_out.clone();
        let sub_orders = multi
            .subscribe(
                "orderUpdates",
                json!({"type": "orderUpdates", "user": "0x1"}),
                Arc::new(move |v| oo.lock().push(v)),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        u1.wait_listeners(2).await;
        u2.wait_listeners(2).await;

        u1.emit(json!([{"order": {"oid": 7}, "status": "open", "statusTimestamp": 1000}]));
        u2.emit(json!([{"order": {"oid": 7}, "status": "open", "statusTimestamp": 1000}])); // dup
        u2.emit(json!([{"order": {"oid": 7}, "status": "filled", "statusTimestamp": 2000}])); // new status

        assert_eq!(orders_out.lock().len(), 2);
        sub_orders.unsubscribe().await.unwrap();
    }

    #[tokio::test]
    async fn fails_only_when_all_upstreams_fail() {
        let (listeners_tx, _) = tokio::sync::watch::channel(0usize);
        let u_bad = Arc::new(MockUpstream {
            listeners: Mutex::new(Vec::new()),
            error_cbs: Mutex::new(Vec::new()),
            fail_subscribe: true,
            listeners_tx,
        });
        let u_good = MockUpstream::new();

        // 1 bad + 1 good -> resolves Ok
        let multi = MultiWebSocketTransport::new(
            vec![
                MultiWebSocketUpstream::new("bad", u_bad.clone()),
                MultiWebSocketUpstream::new("good", u_good.clone()),
            ],
            MultiWebSocketTransportOptions::default(),
        )
        .unwrap();
        let sub = multi
            .subscribe(
                "allMids",
                json!({"type": "allMids"}),
                Arc::new(|_| {}),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        sub.unsubscribe().await.unwrap();

        // All bad -> resolves Err
        let multi_all_bad = MultiWebSocketTransport::new(
            vec![
                MultiWebSocketUpstream::new("bad1", u_bad.clone()),
                MultiWebSocketUpstream::new("bad2", u_bad),
            ],
            MultiWebSocketTransportOptions::default(),
        )
        .unwrap();
        assert!(multi_all_bad
            .subscribe(
                "allMids",
                json!({"type": "allMids"}),
                Arc::new(|_| {}),
                SubscribeOptions::default(),
            )
            .await
            .is_err());
    }
}
