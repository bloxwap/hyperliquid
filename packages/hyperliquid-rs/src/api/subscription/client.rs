//! `SubscriptionClient`, `SubscriptionTracker`, shared compressed channel decoders,
//! and all 32 Hyperliquid WebSocket subscription methods.

use crate::api::subscription::types::*;
use crate::errors::{HyperliquidError, Result};
use crate::transport::base::{
    RawSubscriptionListener, SubscribeOptions, Subscription, SubscriptionListener,
    SubscriptionTransport,
};
use crate::types::normalize_address;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use flate2::{Decompress, FlushDecompress, Status};
use futures_util::future::join_all;
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use tokio_util::sync::CancellationToken;

/// Maximum decompressed JSON frame size (64 MiB safety cap against malformed/bomb payloads).
const MAX_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
/// Threshold above which thread-local inflate scratch is shrunk back down after a frame.
const MAX_RETAINED_SCRATCH_BYTES: usize = 4 * 1024 * 1024;

// ============================================================================
// Fast Thread-Local Base64 + Raw DEFLATE (RFC 1951) JSON Decompressor
// ============================================================================

struct DecompressScratch {
    b64_buf: Vec<u8>,
    out_buf: Vec<u8>,
    decompressor: Decompress,
}

impl DecompressScratch {
    fn new() -> Self {
        Self {
            b64_buf: Vec::with_capacity(4096),
            out_buf: Vec::with_capacity(16 * 1024),
            // `false` = raw DEFLATE (RFC 1951), no zlib/gzip wrapper.
            decompressor: Decompress::new(false),
        }
    }
}

thread_local! {
    static DECOMPRESS_SCRATCH: RefCell<DecompressScratch> = RefCell::new(DecompressScratch::new());
}

#[cfg(test)]
thread_local! {
    static TEST_DECOMPRESS_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Decode standard base64 + raw DEFLATE (RFC 1951) into a borrowed byte slice using
/// thread-local reusable scratch buffers (zero `InflateState` re-allocation per frame).
fn with_decompressed_bytes<R>(b64: &str, f: impl FnOnce(&[u8]) -> Result<R>) -> Result<R> {
    #[cfg(test)]
    TEST_DECOMPRESS_CALLS.with(|c| c.set(c.get() + 1));

    if b64.is_empty() || b64.len() % 4 != 0 {
        return Err(HyperliquidError::transport("Invalid base64"));
    }

    DECOMPRESS_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        scratch.b64_buf.clear();
        BASE64_STANDARD
            .decode_vec(b64, &mut scratch.b64_buf)
            .map_err(|e| HyperliquidError::transport(format!("Invalid base64: {e}")))?;

        scratch.out_buf.clear();
        scratch.decompressor.reset(false);

        let DecompressScratch {
            b64_buf,
            out_buf,
            decompressor,
        } = &mut *scratch;

        let inflate_result = loop {
            if out_buf.len() >= MAX_DECOMPRESSED_BYTES {
                break Err(HyperliquidError::transport(
                    "Decompressed payload exceeds safety limit",
                ));
            }
            if out_buf.capacity() - out_buf.len() < 1024 {
                let grow = out_buf.len().clamp(4096, 1024 * 1024);
                out_buf.reserve(grow);
            }
            let before_in = decompressor.total_in();
            let before_out = decompressor.total_out();
            let input = &b64_buf[before_in as usize..];
            match decompressor.decompress_vec(input, out_buf, FlushDecompress::None) {
                Ok(Status::StreamEnd) => break Ok(()),
                Ok(Status::Ok) => {
                    if decompressor.total_in() == before_in
                        && decompressor.total_out() == before_out
                    {
                        if out_buf.capacity() - out_buf.len() < 1024 {
                            let grow = out_buf.len().clamp(4096, 1024 * 1024);
                            out_buf.reserve(grow);
                            continue;
                        }
                        break Err(HyperliquidError::transport(
                            "Invalid raw deflate stream: truncated input",
                        ));
                    }
                }
                Ok(Status::BufError) => {
                    if decompressor.total_in() == before_in
                        && decompressor.total_out() == before_out
                    {
                        if out_buf.capacity() - out_buf.len() < 1024 {
                            let grow = out_buf.len().clamp(4096, 1024 * 1024);
                            out_buf.reserve(grow);
                            continue;
                        }
                        break Err(HyperliquidError::transport(
                            "Invalid raw deflate stream: unexpected EOF",
                        ));
                    }
                }
                Err(e) => {
                    break Err(HyperliquidError::transport(format!(
                        "Invalid raw deflate stream: {e}"
                    )));
                }
            }
        };

        let result = inflate_result.and_then(|()| f(out_buf));

        if b64_buf.capacity() > MAX_RETAINED_SCRATCH_BYTES {
            b64_buf.clear();
            b64_buf.shrink_to(64 * 1024);
        }
        if out_buf.capacity() > MAX_RETAINED_SCRATCH_BYTES {
            out_buf.clear();
            out_buf.shrink_to(64 * 1024);
        }

        result
    })
}

/// Decompress a base64 + raw DEFLATE (RFC 1951) payload directly into a typed JSON value.
pub fn decompress_raw_deflate_json<T: DeserializeOwned>(b64: &str) -> Result<T> {
    with_decompressed_bytes(b64, |bytes| {
        serde_json::from_slice::<T>(bytes).map_err(HyperliquidError::Json)
    })
}

/// Decompress a base64 + raw DEFLATE (RFC 1951) payload into a `serde_json::Value`.
pub fn decompress_raw_deflate_value(b64: &str) -> Result<Value> {
    decompress_raw_deflate_json::<Value>(b64)
}

// ============================================================================
// Panic-Isolated Callback Helpers
// ============================================================================

#[inline]
fn invoke_listener<T>(listener: &(impl Fn(T) + Send + Sync), event: T) {
    let _ = catch_unwind(AssertUnwindSafe(|| listener(event)));
}

#[inline]
fn invoke_decode_error(
    on_decode_error: &Option<Arc<dyn Fn(&HyperliquidError) + Send + Sync>>,
    err: &HyperliquidError,
) {
    if let Some(cb) = on_decode_error {
        let _ = catch_unwind(AssertUnwindSafe(|| cb(err)));
    }
}

#[inline]
fn invoke_error(
    on_error: &Option<Arc<dyn Fn(&HyperliquidError) + Send + Sync>>,
    err: &HyperliquidError,
) {
    if let Some(cb) = on_error {
        let _ = catch_unwind(AssertUnwindSafe(|| cb(err)));
    }
}

// ============================================================================
// Shared Per-Transport Compressed Frame Cache (Single-Decode Fan-Out)
// ============================================================================

struct CompressedMemo<T> {
    raw_b64: String,
    result: std::result::Result<T, String>,
    seen: Vec<u64>,
}

struct CompressedCacheInner<T> {
    next_recipient_id: u64,
    active_recipients: usize,
    memo: Option<CompressedMemo<T>>,
}

struct CompressedFrameCache<T: Clone + Send + 'static> {
    inner: Mutex<CompressedCacheInner<T>>,
}

impl<T: Clone + Send + 'static> CompressedFrameCache<T> {
    fn new() -> Self {
        Self {
            inner: Mutex::new(CompressedCacheInner {
                next_recipient_id: 1,
                active_recipients: 0,
                memo: None,
            }),
        }
    }

    fn register_recipient(&self) -> u64 {
        let mut inner = self.inner.lock();
        let id = inner.next_recipient_id;
        inner.next_recipient_id += 1;
        inner.active_recipients += 1;
        if let Some(memo) = inner.memo.as_mut() {
            memo.seen.push(id);
        }
        id
    }

    fn unregister_recipient(&self, id: u64) {
        let mut inner = self.inner.lock();
        inner.active_recipients = inner.active_recipients.saturating_sub(1);
        if let Some(memo) = inner.memo.as_mut() {
            memo.seen.retain(|&x| x != id);
        }
        if inner.active_recipients == 0 {
            inner.memo = None;
        }
    }

    /// Decode `raw_b64` at most once per broadcast frame across all active recipients
    /// on this transport. Single-listener fast path avoids memo & clone allocations completely.
    fn decode_for(
        &self,
        recipient_id: u64,
        raw_b64: &str,
        parse_fn: impl FnOnce(&str) -> Result<T>,
    ) -> Result<T> {
        let mut inner = self.inner.lock();

        let active_recipients = inner.active_recipients;
        if active_recipients <= 1 {
            inner.memo = None;
            drop(inner);
            return parse_fn(raw_b64);
        }

        let cache_hit = inner
            .memo
            .as_ref()
            .is_some_and(|m| m.raw_b64 == raw_b64 && !m.seen.contains(&recipient_id));
        if cache_hit {
            let is_last = {
                let memo = inner.memo.as_mut().expect("memo checked Some");
                memo.seen.push(recipient_id);
                memo.seen.len() >= active_recipients
            };
            if is_last {
                let owned = inner.memo.take().expect("memo checked Some");
                return match owned.result {
                    Ok(v) => Ok(v),
                    Err(msg) => Err(HyperliquidError::transport(msg)),
                };
            }
            let memo = inner.memo.as_ref().expect("memo checked Some");
            return match &memo.result {
                Ok(v) => Ok(v.clone()),
                Err(msg) => Err(HyperliquidError::transport(msg.clone())),
            };
        }

        match parse_fn(raw_b64) {
            Ok(val) => {
                inner.memo = Some(CompressedMemo {
                    raw_b64: raw_b64.to_owned(),
                    result: Ok(val.clone()),
                    seen: vec![recipient_id],
                });
                Ok(val)
            }
            Err(err) => {
                inner.memo = Some(CompressedMemo {
                    raw_b64: raw_b64.to_owned(),
                    result: Err(err.to_string()),
                    seen: vec![recipient_id],
                });
                Err(err)
            }
        }
    }
}

impl CompressedFrameCache<L2Diff> {
    /// Specialized single-decode + coin-filtered lookup for `l2` compressed `{ c }` diffs.
    /// Non-matching sibling coins never clone `L2Diff`; the final matching coin moves it out.
    fn decode_l2_for(
        &self,
        recipient_id: u64,
        raw_b64: &str,
        expected_coin: &str,
    ) -> Result<Option<L2Diff>> {
        let mut inner = self.inner.lock();

        let active_recipients = inner.active_recipients;
        if active_recipients <= 1 {
            inner.memo = None;
            drop(inner);
            let diff = parse_compressed_l2_diff(raw_b64)?;
            return Ok((diff.c == expected_coin).then_some(diff));
        }

        let cache_hit = inner
            .memo
            .as_ref()
            .is_some_and(|m| m.raw_b64 == raw_b64 && !m.seen.contains(&recipient_id));
        if cache_hit {
            let is_last = {
                let memo = inner.memo.as_mut().expect("memo checked Some");
                memo.seen.push(recipient_id);
                memo.seen.len() >= active_recipients
            };
            if is_last {
                let owned = inner.memo.take().expect("memo checked Some");
                return match owned.result {
                    Ok(diff) if diff.c == expected_coin => Ok(Some(diff)),
                    Ok(_) => Ok(None),
                    Err(msg) => Err(HyperliquidError::transport(msg)),
                };
            }
            let memo = inner.memo.as_ref().expect("memo checked Some");
            return match &memo.result {
                Ok(diff) if diff.c == expected_coin => Ok(Some(diff.clone())),
                Ok(_) => Ok(None),
                Err(msg) => Err(HyperliquidError::transport(msg.clone())),
            };
        }

        match parse_compressed_l2_diff(raw_b64) {
            Ok(diff) => {
                let matched = diff.c == expected_coin;
                let out = if matched {
                    let ret = diff.clone();
                    inner.memo = Some(CompressedMemo {
                        raw_b64: raw_b64.to_owned(),
                        result: Ok(diff),
                        seen: vec![recipient_id],
                    });
                    Some(ret)
                } else {
                    inner.memo = Some(CompressedMemo {
                        raw_b64: raw_b64.to_owned(),
                        result: Ok(diff),
                        seen: vec![recipient_id],
                    });
                    None
                };
                Ok(out)
            }
            Err(err) => {
                inner.memo = Some(CompressedMemo {
                    raw_b64: raw_b64.to_owned(),
                    result: Err(err.to_string()),
                    seen: vec![recipient_id],
                });
                Err(err)
            }
        }
    }
}

/// Decompress and strictly validate a compressed `l2` diff payload (must be an object with string `c`).
fn parse_compressed_l2_diff(b64: &str) -> Result<L2Diff> {
    with_decompressed_bytes(b64, |bytes| {
        let diff = serde_json::from_slice::<L2Diff>(bytes)
            .map_err(|e| HyperliquidError::transport(format!("Invalid l2 diff payload: {e}")))?;
        Ok(diff)
    })
}

type CacheRegistry<T> =
    Mutex<HashMap<usize, (Weak<dyn SubscriptionTransport>, Weak<CompressedFrameCache<T>>)>>;

fn cache_for<T: Clone + Send + 'static>(
    registry: &OnceLock<CacheRegistry<T>>,
    transport: &Arc<dyn SubscriptionTransport>,
) -> Arc<CompressedFrameCache<T>> {
    let identity = transport.transport_identity();
    let map_lock = registry.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = map_lock.lock();

    if let Some((weak_t, weak_cache)) = map.get(&identity) {
        if weak_t.strong_count() > 0 {
            if let Some(existing) = weak_cache.upgrade() {
                return existing;
            }
        }
    }

    if map.len() >= 32 {
        map.retain(|_, (wt, wc)| wt.strong_count() > 0 && wc.strong_count() > 0);
    }

    let cache = Arc::new(CompressedFrameCache::new());
    map.insert(identity, (Arc::downgrade(transport), Arc::downgrade(&cache)));
    cache
}

static FAST_ASSET_CTXS_CACHES: OnceLock<CacheRegistry<FastAssetCtxsEvent>> = OnceLock::new();
static L2_CACHES: OnceLock<CacheRegistry<L2Diff>> = OnceLock::new();
static PAC_CACHES: OnceLock<CacheRegistry<PacEvent>> = OnceLock::new();
static SAC_CACHES: OnceLock<CacheRegistry<SacEvent>> = OnceLock::new();

// ============================================================================
// SubscriptionTracker (Shared Per-Transport Registry + Epoch Retirement)
// ============================================================================

type RetireHook = Arc<dyn Fn() + Send + Sync>;

struct TrackerState {
    epoch: u64,
    next_id: u64,
    active: HashMap<u64, Arc<Subscription>>,
    pending_retire: HashMap<u64, RetireHook>,
}

enum TrackedListener {
    Value(SubscriptionListener),
    Raw(RawSubscriptionListener),
}

/// Per-transport subscription registry powering `unsubscribe_all()`.
///
/// Mirrors `@bloxwap/hyperliquid`'s `SubscriptionTracker`:
/// - Every `SubscriptionClient` sharing the same transport shares one `SubscriptionTracker`.
/// - `unsubscribe_all()` increments the epoch, immediately retires all in-flight subscribe
///   hooks, and concurrently unsubscribes all confirmed handles.
/// - Any in-flight confirmation that resolves after the epoch bump is retired immediately on
///   arrival without joining the active registry or failing the caller.
/// - Handles removed via voluntary `unsubscribe()` or post-confirmation transport failure are
///   removed from the registry immediately.
pub struct SubscriptionTracker {
    identity: usize,
    state: Mutex<TrackerState>,
}

impl SubscriptionTracker {
    fn new(identity: usize) -> Self {
        Self {
            identity,
            state: Mutex::new(TrackerState {
                epoch: 0,
                next_id: 1,
                active: HashMap::new(),
                pending_retire: HashMap::new(),
            }),
        }
    }

    /// Number of currently confirmed active subscriptions in this tracker.
    pub fn active_count(&self) -> usize {
        self.state.lock().active.len()
    }

    /// Current teardown epoch (incremented on every `unsubscribe_all()`).
    pub fn epoch(&self) -> u64 {
        self.state.lock().epoch
    }

    /// Unsubscribe every confirmed tracked subscription concurrently and retire all in-flight ones.
    pub async fn unsubscribe_all(&self) -> Result<()> {
        let (pending_retires, active_subs) = {
            let mut state = self.state.lock();
            state.epoch = state.epoch.wrapping_add(1);
            let retires: Vec<RetireHook> = state.pending_retire.drain().map(|(_, f)| f).collect();
            let subs: Vec<Arc<Subscription>> = state.active.drain().map(|(_, s)| s).collect();
            (retires, subs)
        };

        for retire in pending_retires {
            let _ = catch_unwind(AssertUnwindSafe(|| retire()));
        }

        if active_subs.is_empty() {
            return Ok(());
        }

        let results = join_all(active_subs.iter().map(|s| s.unsubscribe())).await;
        for res in results {
            res?;
        }
        Ok(())
    }

    /// Subscribe through `transport`, tracking confirmation, failure signal synthesis,
    /// and epoch-based retirement for `unsubscribe_all()`.
    async fn subscribe(
        self: &Arc<Self>,
        transport: &Arc<dyn SubscriptionTransport>,
        channel: &str,
        payload: Value,
        listener: SubscriptionListener,
        options: SubscribeOptions,
        retire_hook: Option<RetireHook>,
    ) -> Result<Arc<Subscription>> {
        self.subscribe_inner(
            transport,
            channel,
            payload,
            TrackedListener::Value(listener),
            options,
            retire_hook,
        )
        .await
    }

    /// Subscribe through `transport.subscribe_raw`, delivering borrowed raw JSON `data` slices
    /// for single-pass typed deserialization with full tracker epoch/error management.
    async fn subscribe_raw(
        self: &Arc<Self>,
        transport: &Arc<dyn SubscriptionTransport>,
        channel: &str,
        payload: Value,
        listener: RawSubscriptionListener,
        options: SubscribeOptions,
        retire_hook: Option<RetireHook>,
    ) -> Result<Arc<Subscription>> {
        self.subscribe_inner(
            transport,
            channel,
            payload,
            TrackedListener::Raw(listener),
            options,
            retire_hook,
        )
        .await
    }

    async fn subscribe_inner(
        self: &Arc<Self>,
        transport: &Arc<dyn SubscriptionTransport>,
        channel: &str,
        payload: Value,
        listener: TrackedListener,
        options: SubscribeOptions,
        retire_hook: Option<RetireHook>,
    ) -> Result<Arc<Subscription>> {
        let (start_epoch, entry_id) = {
            let mut state = self.state.lock();
            let id = state.next_id;
            state.next_id += 1;
            if let Some(ref hook) = retire_hook {
                state.pending_retire.insert(id, Arc::clone(hook));
            }
            (state.epoch, id)
        };

        let user_on_error = options.on_error.clone();
        let failure_reason: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let token_slot: Arc<Mutex<Option<CancellationToken>>> = Arc::new(Mutex::new(None));
        let error_fired = Arc::new(AtomicBool::new(false));

        let tracker_for_err = Arc::clone(self);
        let retire_for_err = retire_hook.clone();
        let reason_for_err = Arc::clone(&failure_reason);
        let token_slot_for_err = Arc::clone(&token_slot);
        let error_fired_for_err = Arc::clone(&error_fired);

        let delegated_options = SubscribeOptions {
            cancel: options.cancel.clone(),
            on_decode_error: options.on_decode_error.clone(),
            on_error: Some(Arc::new(move |err: &HyperliquidError| {
                if error_fired_for_err.swap(true, Ordering::AcqRel) {
                    return;
                }
                *reason_for_err.lock() = Some(err.to_string());
                if let Some(tok) = token_slot_for_err.lock().as_ref() {
                    tok.cancel();
                }
                {
                    let mut state = tracker_for_err.state.lock();
                    state.pending_retire.remove(&entry_id);
                    state.active.remove(&entry_id);
                }
                if let Some(ref hook) = retire_for_err {
                    let _ = catch_unwind(AssertUnwindSafe(|| hook()));
                }
                invoke_error(&user_on_error, err);
            })),
        };

        let sub_res = match listener {
            TrackedListener::Value(l) => {
                transport
                    .subscribe(channel, payload, l, delegated_options)
                    .await
            }
            TrackedListener::Raw(l) => {
                transport
                    .subscribe_raw(channel, payload, l, delegated_options)
                    .await
            }
        };
        let inner_sub = match sub_res {
            Ok(sub) => sub,
            Err(err) => {
                self.state.lock().pending_retire.remove(&entry_id);
                if let Some(ref hook) = retire_hook {
                    let _ = catch_unwind(AssertUnwindSafe(|| hook()));
                }
                return Err(err);
            }
        };

        // Child token fires automatically if `inner_sub.failure_signal()` fires, AND can also be
        // cancelled directly by our `on_error` wrapper when custom transports don't fire their own.
        let handle_token = inner_sub.failure_signal().child_token();
        {
            let mut slot = token_slot.lock();
            *slot = Some(handle_token.clone());
            if error_fired.load(Ordering::Acquire) {
                handle_token.cancel();
            } else if inner_sub.failure_signal().is_cancelled() {
                if let Some(inner_reason) = inner_sub.failure_reason() {
                    let mut r = failure_reason.lock();
                    if r.is_none() {
                        *r = Some(inner_reason);
                    }
                }
            }
        }

        let tracker_for_unsub = Arc::clone(self);
        let retire_for_unsub = retire_hook.clone();
        let tracked_sub = Arc::new(Subscription::new(
            Box::new(move || {
                if let Some(hook) = retire_for_unsub {
                    let _ = catch_unwind(AssertUnwindSafe(|| hook()));
                }
                tracker_for_unsub.state.lock().active.remove(&entry_id);
                Box::pin(async move { inner_sub.unsubscribe().await })
            }),
            handle_token.clone(),
            failure_reason,
        ));

        let stale = {
            let mut state = self.state.lock();
            state.pending_retire.remove(&entry_id);
            let is_stale = state.epoch != start_epoch;
            let already_failed =
                error_fired.load(Ordering::Acquire) || handle_token.is_cancelled();
            if !is_stale && !already_failed {
                state.active.insert(entry_id, Arc::clone(&tracked_sub));
            }
            is_stale
        };

        if stale {
            if let Some(ref hook) = retire_hook {
                let _ = catch_unwind(AssertUnwindSafe(|| hook()));
            }
            let retire_sub = Arc::clone(&tracked_sub);
            tokio::spawn(async move {
                let _ = retire_sub.unsubscribe().await;
            });
        }

        Ok(tracked_sub)
    }
}

impl fmt::Debug for SubscriptionTracker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state.lock();
        f.debug_struct("SubscriptionTracker")
            .field("identity", &self.identity)
            .field("epoch", &state.epoch)
            .field("active_count", &state.active.len())
            .field("pending_count", &state.pending_retire.len())
            .finish()
    }
}

impl Drop for SubscriptionTracker {
    fn drop(&mut self) {
        if let Some(map_lock) = TRACKERS.get() {
            let mut map = map_lock.lock();
            if let Some((_, weak_tracker)) = map.get(&self.identity) {
                if weak_tracker.strong_count() == 0 {
                    map.remove(&self.identity);
                }
            }
        }
    }
}

type TrackerRegistry =
    Mutex<HashMap<usize, (Weak<dyn SubscriptionTransport>, Weak<SubscriptionTracker>)>>;

static TRACKERS: OnceLock<TrackerRegistry> = OnceLock::new();

/// Return the shared `SubscriptionTracker` for `transport`, creating one on first use.
pub fn tracker_for(transport: &Arc<dyn SubscriptionTransport>) -> Arc<SubscriptionTracker> {
    let identity = transport.transport_identity();
    let map_lock = TRACKERS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = map_lock.lock();

    if let Some((weak_t, weak_tracker)) = map.get(&identity) {
        if weak_t.strong_count() > 0 {
            if let Some(existing) = weak_tracker.upgrade() {
                return existing;
            }
        }
    }

    if map.len() >= 32 {
        map.retain(|_, (wt, wtr)| wt.strong_count() > 0 && wtr.strong_count() > 0);
    }

    let tracker = Arc::new(SubscriptionTracker::new(identity));
    map.insert(
        identity,
        (Arc::downgrade(transport), Arc::downgrade(&tracker)),
    );
    tracker
}

/// Unsubscribe every subscription opened through any `SubscriptionClient` sharing `transport`.
pub async fn unsubscribe_all(transport: &Arc<dyn SubscriptionTransport>) -> Result<()> {
    let identity = transport.transport_identity();
    let maybe_tracker = TRACKERS.get().and_then(|map_lock| {
        let map = map_lock.lock();
        map.get(&identity).and_then(|(wt, wtr)| {
            if wt.strong_count() > 0 {
                wtr.upgrade()
            } else {
                None
            }
        })
    });

    if let Some(tracker) = maybe_tracker {
        tracker.unsubscribe_all().await
    } else {
        Ok(())
    }
}

// ============================================================================
// Validation Helpers
// ============================================================================

fn validate_n_sig_figs(n_sig_figs: Option<u8>) -> Result<()> {
    if let Some(n) = n_sig_figs {
        if !is_valid_n_sig_figs(n) {
            return Err(HyperliquidError::validation(format!(
                "Invalid nSigFigs/s value {n}: expected 2, 3, 4, or 5"
            )));
        }
    }
    Ok(())
}

fn validate_mantissa(mantissa: Option<u8>) -> Result<()> {
    if let Some(m) = mantissa {
        if !is_valid_mantissa(m) {
            return Err(HyperliquidError::validation(format!(
                "Invalid mantissa/m value {m}: expected 2 or 5"
            )));
        }
    }
    Ok(())
}

fn validate_candle_interval(interval: &str) -> Result<()> {
    if !is_valid_candle_interval(interval) {
        return Err(HyperliquidError::validation(format!(
            "Invalid candle interval '{interval}': expected one of {}",
            VALID_CANDLE_INTERVALS.join(", ")
        )));
    }
    Ok(())
}

// ============================================================================
// SubscriptionClient (All 32 Hyperliquid Subscription API Methods)
// ============================================================================

/// Typed client for all 32 Hyperliquid WebSocket Subscription API methods.
#[derive(Clone)]
pub struct SubscriptionClient {
    transport: Arc<dyn SubscriptionTransport>,
    tracker: Arc<SubscriptionTracker>,
}

impl fmt::Debug for SubscriptionClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubscriptionClient")
            .field("is_testnet", &self.transport.is_testnet())
            .field("tracker", &self.tracker)
            .finish()
    }
}

impl SubscriptionClient {
    /// Create a new `SubscriptionClient` backed by `transport`, sharing teardown tracking
    /// with any other `SubscriptionClient` on the same transport.
    pub fn new(transport: Arc<dyn SubscriptionTransport>) -> Self {
        let tracker = tracker_for(&transport);
        Self { transport, tracker }
    }

    /// Access the underlying transport.
    pub fn transport(&self) -> &Arc<dyn SubscriptionTransport> {
        &self.transport
    }

    /// Access the shared per-transport `SubscriptionTracker`.
    pub fn tracker(&self) -> &Arc<SubscriptionTracker> {
        &self.tracker
    }

    /// Whether the underlying transport targets Hyperliquid testnet.
    pub fn is_testnet(&self) -> bool {
        self.transport.is_testnet()
    }

    /// Helper for standard JSON-deserialized channels without custom post-filtering.
    async fn subscribe_typed<E, F>(
        &self,
        channel: &str,
        payload: Value,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        E: DeserializeOwned + 'static,
        F: Fn(E) + Send + Sync + 'static,
    {
        let retired = Arc::new(AtomicBool::new(false));
        let retired_for_listener = Arc::clone(&retired);
        let cancel_for_listener = options.cancel.clone();
        let retire_hook: RetireHook = Arc::new(move || {
            retired.store(true, Ordering::Release);
        });

        let wrapped: RawSubscriptionListener = Arc::new(move |raw: &str| {
            if retired_for_listener.load(Ordering::Acquire) {
                return;
            }
            if cancel_for_listener
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                return;
            }
            if let Ok(event) = serde_json::from_str::<E>(raw) {
                invoke_listener(&listener, event);
            }
        });

        self.tracker
            .subscribe_raw(
                &self.transport,
                channel,
                payload,
                wrapped,
                options,
                Some(retire_hook),
            )
            .await
    }

    /// Helper for JSON-deserialized channels with a single-pass typed post-filter predicate.
    async fn subscribe_filtered<E, P, F>(
        &self,
        channel: &str,
        payload: Value,
        predicate: P,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        E: DeserializeOwned + 'static,
        P: Fn(&E) -> bool + Send + Sync + 'static,
        F: Fn(E) + Send + Sync + 'static,
    {
        let retired = Arc::new(AtomicBool::new(false));
        let retired_for_listener = Arc::clone(&retired);
        let cancel_for_listener = options.cancel.clone();
        let retire_hook: RetireHook = Arc::new(move || {
            retired.store(true, Ordering::Release);
        });

        let wrapped: RawSubscriptionListener = Arc::new(move |raw: &str| {
            if retired_for_listener.load(Ordering::Acquire) {
                return;
            }
            if cancel_for_listener
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                return;
            }
            if let Ok(event) = serde_json::from_str::<E>(raw) {
                if predicate(&event) {
                    invoke_listener(&listener, event);
                }
            }
        });

        self.tracker
            .subscribe_raw(
                &self.transport,
                channel,
                payload,
                wrapped,
                options,
                Some(retire_hook),
            )
            .await
    }

    /// Shared helper for base64 + raw DEFLATE compressed channels (`fastAssetCtxs`, `pac`, `sac`).
    async fn subscribe_compressed<E, F>(
        &self,
        channel: &'static str,
        registry: &'static OnceLock<CacheRegistry<E>>,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        E: DeserializeOwned + Clone + Send + 'static,
        F: Fn(E) + Send + Sync + 'static,
    {
        let payload = json!({ "type": channel });
        let cache = cache_for(registry, &self.transport);
        let recipient_id = cache.register_recipient();

        let retired = Arc::new(AtomicBool::new(false));
        let retired_for_listener = Arc::clone(&retired);
        let retired_for_retire = Arc::clone(&retired);
        let cache_for_retire = Arc::clone(&cache);
        let retire_hook: RetireHook = Arc::new(move || {
            if !retired_for_retire.swap(true, Ordering::AcqRel) {
                cache_for_retire.unregister_recipient(recipient_id);
            }
        });

        let cancel_for_listener = options.cancel.clone();
        let on_decode_error = options.on_decode_error.clone();
        let cache_for_listener = Arc::clone(&cache);
        let retire_on_cancel = Arc::clone(&retire_hook);

        let wrapped: RawSubscriptionListener = Arc::new(move |raw: &str| {
            if retired_for_listener.load(Ordering::Acquire) {
                return;
            }
            if cancel_for_listener
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                retire_on_cancel();
                return;
            }
            let b64_cow: Cow<'_, str> = match raw
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
            {
                Some(inner) if memchr::memchr2(b'\\', b'"', inner.as_bytes()).is_none() => {
                    Cow::Borrowed(inner)
                }
                _ => match serde_json::from_str::<String>(raw) {
                    Ok(s) => Cow::Owned(s),
                    Err(_) => {
                        let err = HyperliquidError::transport(format!(
                            "{channel}: expected base64 string payload"
                        ));
                        invoke_decode_error(&on_decode_error, &err);
                        return;
                    }
                },
            };
            match cache_for_listener.decode_for(
                recipient_id,
                &b64_cow,
                decompress_raw_deflate_json::<E>,
            ) {
                Ok(event) => {
                    if !retired_for_listener.load(Ordering::Acquire) {
                        invoke_listener(&listener, event);
                    }
                }
                Err(err) => {
                    if !retired_for_listener.load(Ordering::Acquire) {
                        invoke_decode_error(&on_decode_error, &err);
                    }
                }
            }
        });

        self.tracker
            .subscribe_raw(
                &self.transport,
                channel,
                payload,
                wrapped,
                options,
                Some(retire_hook),
            )
            .await
    }

    // ------------------------------------------------------------------------
    // 1. active_asset_ctx
    // ------------------------------------------------------------------------

    /// Subscribe to context updates for a specific perpetual asset (`activeAssetCtx`).
    pub async fn active_asset_ctx<F>(
        &self,
        params: ActiveAssetCtxParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(ActiveAssetCtxEvent) + Send + Sync + 'static,
    {
        let payload = json!({
            "type": "activeAssetCtx",
            "coin": params.coin,
        });
        self.subscribe_typed("activeAssetCtx", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 2. active_asset_data
    // ------------------------------------------------------------------------

    /// Subscribe to active trading data updates for a specific asset and user (`activeAssetData`).
    pub async fn active_asset_data<F>(
        &self,
        params: ActiveAssetDataParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(ActiveAssetDataEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let payload = json!({
            "type": "activeAssetData",
            "coin": params.coin,
            "user": user,
        });
        let expected_user = user;
        self.subscribe_filtered(
            "activeAssetData",
            payload,
            move |ev: &ActiveAssetDataEvent| ev.user.eq_ignore_ascii_case(&expected_user),
            listener,
            options,
        )
        .await
    }

    // ------------------------------------------------------------------------
    // 3. active_spot_asset_ctx
    // ------------------------------------------------------------------------

    /// Subscribe to context updates for a specific spot asset.
    ///
    /// Wire payload uses `type: "activeAssetCtx"` while listening on channel `"activeSpotAssetCtx"`.
    pub async fn active_spot_asset_ctx<F>(
        &self,
        params: ActiveSpotAssetCtxParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(ActiveSpotAssetCtxEvent) + Send + Sync + 'static,
    {
        let payload = json!({
            "type": "activeAssetCtx",
            "coin": params.coin,
        });
        self.subscribe_typed("activeSpotAssetCtx", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 4. all_dexs_asset_ctxs
    // ------------------------------------------------------------------------

    /// Subscribe to asset contexts across all perpetual DEXs (`allDexsAssetCtxs`).
    pub async fn all_dexs_asset_ctxs<F>(
        &self,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(AllDexsAssetCtxsEvent) + Send + Sync + 'static,
    {
        let payload = json!({ "type": "allDexsAssetCtxs" });
        self.subscribe_typed("allDexsAssetCtxs", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 5. all_dexs_clearinghouse_state
    // ------------------------------------------------------------------------

    /// Subscribe to clearinghouse states across all DEXs for a specific user (`allDexsClearinghouseState`).
    pub async fn all_dexs_clearinghouse_state<F>(
        &self,
        params: AllDexsClearinghouseStateParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(AllDexsClearinghouseStateEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let payload = json!({
            "type": "allDexsClearinghouseState",
            "user": user,
        });
        self.subscribe_typed("allDexsClearinghouseState", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 6. all_mids
    // ------------------------------------------------------------------------

    /// Subscribe to mid prices for all actively traded assets (`allMids`).
    ///
    /// An empty-string `dex` is normalized to `None` (omitted from wire payload) to match server responses.
    pub async fn all_mids<F>(
        &self,
        params: AllMidsParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(AllMidsEvent) + Send + Sync + 'static,
    {
        let dex = params.dex.filter(|d| !d.is_empty());
        let payload = match dex {
            Some(ref d) => json!({ "type": "allMids", "dex": d }),
            None => json!({ "type": "allMids" }),
        };
        let expected_dex = dex;
        self.subscribe_filtered(
            "allMids",
            payload,
            move |ev: &AllMidsEvent| ev.dex.as_deref() == expected_dex.as_deref(),
            listener,
            options,
        )
        .await
    }

    // ------------------------------------------------------------------------
    // 7. asset_ctxs
    // ------------------------------------------------------------------------

    /// Subscribe to perpetual asset contexts for a DEX (`assetCtxs`, `dex` defaults to `""`).
    pub async fn asset_ctxs<F>(
        &self,
        params: AssetCtxsParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(AssetCtxsEvent) + Send + Sync + 'static,
    {
        let dex = params.dex.unwrap_or_default();
        let payload = json!({
            "type": "assetCtxs",
            "dex": dex,
        });
        let expected_dex = dex;
        self.subscribe_filtered(
            "assetCtxs",
            payload,
            move |ev: &AssetCtxsEvent| ev.dex == expected_dex,
            listener,
            options,
        )
        .await
    }

    // ------------------------------------------------------------------------
    // 8. bbo
    // ------------------------------------------------------------------------

    /// Subscribe to best bid and offer updates for a specific asset (`bbo`).
    pub async fn bbo<F>(
        &self,
        params: BboParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(BboEvent) + Send + Sync + 'static,
    {
        let payload = json!({
            "type": "bbo",
            "coin": params.coin,
        });
        self.subscribe_typed("bbo", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 9. candle
    // ------------------------------------------------------------------------

    /// Subscribe to candlestick updates for a specific asset and interval (`candle`).
    pub async fn candle<F>(
        &self,
        params: CandleParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(CandleEvent) + Send + Sync + 'static,
    {
        validate_candle_interval(&params.interval)?;
        let payload = json!({
            "type": "candle",
            "coin": params.coin,
            "interval": params.interval,
        });
        let expected_interval = params.interval;
        self.subscribe_filtered(
            "candle",
            payload,
            move |ev: &CandleEvent| ev.i == expected_interval,
            listener,
            options,
        )
        .await
    }

    // ------------------------------------------------------------------------
    // 10. clearinghouse_state
    // ------------------------------------------------------------------------

    /// Subscribe to perpetual clearinghouse state updates for a user (`clearinghouseState`, `dex` defaults to `""`).
    pub async fn clearinghouse_state<F>(
        &self,
        params: ClearinghouseStateParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(ClearinghouseStateEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let dex = params.dex.unwrap_or_default();
        let payload = json!({
            "type": "clearinghouseState",
            "user": user,
            "dex": dex,
        });
        let expected_dex = dex;
        self.subscribe_filtered(
            "clearinghouseState",
            payload,
            move |ev: &ClearinghouseStateEvent| ev.dex == expected_dex,
            listener,
            options,
        )
        .await
    }

    // ------------------------------------------------------------------------
    // 11. fast_asset_ctxs
    // ------------------------------------------------------------------------

    /// Subscribe to compressed mark and mid price updates for all assets (`fastAssetCtxs`).
    ///
    /// Shares a per-transport decoder so concurrent listeners on the same transport decode
    /// each base64 + raw-DEFLATE frame only once.
    pub async fn fast_asset_ctxs<F>(
        &self,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(FastAssetCtxsEvent) + Send + Sync + 'static,
    {
        self.subscribe_compressed("fastAssetCtxs", &FAST_ASSET_CTXS_CACHES, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 12. l2
    // ------------------------------------------------------------------------

    /// Subscribe to L2 order book snapshot (`{ s }`) and incremental diff (`{ u }` / compressed `{ c }`) updates.
    ///
    /// Compressed `{ c }` diffs are decompressed once per transport frame across all active `l2`
    /// listeners (same-coin and sibling-coin) and delivered transparently as `L2Event::Update(L2Diff)`.
    pub async fn l2<F>(
        &self,
        params: L2Params,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(L2Event) + Send + Sync + 'static,
    {
        validate_n_sig_figs(params.s)?;
        validate_mantissa(params.m)?;

        let payload = json!({
            "type": "l2",
            "c": params.c,
            "s": params.s,
            "m": params.m,
        });

        let cache = cache_for(&L2_CACHES, &self.transport);
        let recipient_id = cache.register_recipient();

        let retired = Arc::new(AtomicBool::new(false));
        let retired_for_listener = Arc::clone(&retired);
        let retired_for_retire = Arc::clone(&retired);
        let cache_for_retire = Arc::clone(&cache);
        let retire_hook: RetireHook = Arc::new(move || {
            if !retired_for_retire.swap(true, Ordering::AcqRel) {
                cache_for_retire.unregister_recipient(recipient_id);
            }
        });

        let expected_coin = params.c;
        let cancel_for_listener = options.cancel.clone();
        let on_decode_error = options.on_decode_error.clone();
        let cache_for_listener = Arc::clone(&cache);
        let retire_on_cancel = Arc::clone(&retire_hook);

        let wrapped: SubscriptionListener = Arc::new(move |val: Value| {
            if retired_for_listener.load(Ordering::Acquire) {
                return;
            }
            if cancel_for_listener
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                retire_on_cancel();
                return;
            }
            let Value::Object(mut obj) = val else {
                return;
            };

            if let Some(b64) = obj.get("c").and_then(Value::as_str) {
                match cache_for_listener.decode_l2_for(recipient_id, b64, &expected_coin) {
                    Ok(Some(diff)) => {
                        if !retired_for_listener.load(Ordering::Acquire) {
                            invoke_listener(&listener, L2Event::Update(diff));
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        if !retired_for_listener.load(Ordering::Acquire) {
                            invoke_decode_error(&on_decode_error, &err);
                        }
                    }
                }
                return;
            }

            if let Some(s_obj) = obj.get("s").and_then(Value::as_object) {
                if s_obj.get("coin").and_then(Value::as_str) != Some(expected_coin.as_str()) {
                    return;
                }
                if let Some(s_val) = obj.remove("s") {
                    if let Ok(snap) = serde_json::from_value::<L2Snapshot>(s_val) {
                        if !retired_for_listener.load(Ordering::Acquire) {
                            invoke_listener(&listener, L2Event::Snapshot(snap));
                        }
                    }
                }
                return;
            }

            if let Some(u_obj) = obj.get("u").and_then(Value::as_object) {
                if u_obj.get("c").and_then(Value::as_str) != Some(expected_coin.as_str()) {
                    return;
                }
                if let Some(u_val) = obj.remove("u") {
                    if let Ok(diff) = serde_json::from_value::<L2Diff>(u_val) {
                        if !retired_for_listener.load(Ordering::Acquire) {
                            invoke_listener(&listener, L2Event::Update(diff));
                        }
                    }
                }
            }
        });

        self.tracker
            .subscribe(
                &self.transport,
                "l2",
                payload,
                wrapped,
                options,
                Some(retire_hook),
            )
            .await
    }

    // ------------------------------------------------------------------------
    // 13. l2_book
    // ------------------------------------------------------------------------

    /// Subscribe to full L2 order book snapshots for a specific asset (`l2Book`).
    pub async fn l2_book<F>(
        &self,
        params: L2BookParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(L2BookEvent) + Send + Sync + 'static,
    {
        validate_n_sig_figs(params.n_sig_figs)?;
        validate_mantissa(params.mantissa)?;

        let payload = match params.fast {
            Some(fast) => json!({
                "type": "l2Book",
                "coin": params.coin,
                "nSigFigs": params.n_sig_figs,
                "mantissa": params.mantissa,
                "fast": fast,
            }),
            None => json!({
                "type": "l2Book",
                "coin": params.coin,
                "nSigFigs": params.n_sig_figs,
                "mantissa": params.mantissa,
            }),
        };
        self.subscribe_typed("l2Book", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 14. notification
    // ------------------------------------------------------------------------

    /// Subscribe to notification updates for a specific user (`notification`).
    pub async fn notification<F>(
        &self,
        params: NotificationParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(NotificationEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let payload = json!({
            "type": "notification",
            "user": user,
        });
        self.subscribe_typed("notification", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 15. open_orders
    // ------------------------------------------------------------------------

    /// Subscribe to open order updates for a specific user (`openOrders`, `dex` defaults to `""`).
    pub async fn open_orders<F>(
        &self,
        params: OpenOrdersParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(OpenOrdersEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let dex = params.dex.unwrap_or_default();
        let payload = json!({
            "type": "openOrders",
            "user": user,
            "dex": dex,
        });
        let expected_dex = dex;
        self.subscribe_filtered(
            "openOrders",
            payload,
            move |ev: &OpenOrdersEvent| ev.dex == expected_dex,
            listener,
            options,
        )
        .await
    }

    // ------------------------------------------------------------------------
    // 16. order_updates
    // ------------------------------------------------------------------------

    /// Subscribe to order status updates for a specific user (`orderUpdates`).
    pub async fn order_updates<F>(
        &self,
        params: OrderUpdatesParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(OrderUpdatesEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let payload = json!({
            "type": "orderUpdates",
            "user": user,
        });
        self.subscribe_typed("orderUpdates", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 17. outcome_meta_updates
    // ------------------------------------------------------------------------

    /// Subscribe to prediction market outcome/question metadata updates (`outcomeMetaUpdates`).
    pub async fn outcome_meta_updates<F>(
        &self,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(OutcomeMetaUpdatesEvent) + Send + Sync + 'static,
    {
        let payload = json!({ "type": "outcomeMetaUpdates" });
        self.subscribe_typed("outcomeMetaUpdates", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 18. pac
    // ------------------------------------------------------------------------

    /// Subscribe to compressed `PerpAssetCtx` updates (`pac`, base64 + raw DEFLATE).
    pub async fn pac<F>(
        &self,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(PacEvent) + Send + Sync + 'static,
    {
        self.subscribe_compressed("pac", &PAC_CACHES, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 19. sac
    // ------------------------------------------------------------------------

    /// Subscribe to compressed `SpotAssetCtx` updates (`sac`, base64 + raw DEFLATE).
    pub async fn sac<F>(
        &self,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(SacEvent) + Send + Sync + 'static,
    {
        self.subscribe_compressed("sac", &SAC_CACHES, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 20. spot_asset_ctxs
    // ------------------------------------------------------------------------

    /// Subscribe to context updates for all spot assets (`spotAssetCtxs`).
    pub async fn spot_asset_ctxs<F>(
        &self,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(SpotAssetCtxsEvent) + Send + Sync + 'static,
    {
        let payload = json!({ "type": "spotAssetCtxs" });
        self.subscribe_typed("spotAssetCtxs", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 21. spot_state
    // ------------------------------------------------------------------------

    /// Subscribe to spot clearinghouse state updates for a specific user (`spotState`).
    pub async fn spot_state<F>(
        &self,
        params: SpotStateParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(SpotStateEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let payload = match params.ignore_portfolio_margin {
            Some(ignore) => json!({
                "type": "spotState",
                "user": user,
                "ignorePortfolioMargin": ignore,
            }),
            None => json!({
                "type": "spotState",
                "user": user,
            }),
        };
        self.subscribe_typed("spotState", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 22. trades
    // ------------------------------------------------------------------------

    /// Subscribe to real-time trade updates for a specific asset (`trades`).
    pub async fn trades<F>(
        &self,
        params: TradesParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(TradesEvent) + Send + Sync + 'static,
    {
        let payload = json!({
            "type": "trades",
            "coin": params.coin,
        });
        self.subscribe_typed("trades", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 23. twap_states
    // ------------------------------------------------------------------------

    /// Subscribe to TWAP states updates for a specific user (`twapStates`, `dex` defaults to `""`).
    pub async fn twap_states<F>(
        &self,
        params: TwapStatesParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(TwapStatesEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let dex = params.dex.unwrap_or_default();
        let payload = json!({
            "type": "twapStates",
            "user": user,
            "dex": dex,
        });
        let expected_dex = dex;
        self.subscribe_filtered(
            "twapStates",
            payload,
            move |ev: &TwapStatesEvent| ev.dex == expected_dex,
            listener,
            options,
        )
        .await
    }

    // ------------------------------------------------------------------------
    // 24. unsubscribe_all
    // ------------------------------------------------------------------------

    /// Unsubscribe every tracked subscription opened on this transport concurrently,
    /// immediately retiring any in-flight confirmations via epoch bump.
    pub async fn unsubscribe_all(&self) -> Result<()> {
        self.tracker.unsubscribe_all().await
    }

    // ------------------------------------------------------------------------
    // 25. user_events
    // ------------------------------------------------------------------------

    /// Subscribe to non-order user events.
    ///
    /// Wire payload uses `type: "userEvents"` while listening on channel `"user"`.
    pub async fn user_events<F>(
        &self,
        params: UserEventsParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(UserEventsEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let payload = json!({
            "type": "userEvents",
            "user": user,
        });

        let retired = Arc::new(AtomicBool::new(false));
        let retired_for_listener = Arc::clone(&retired);
        let cancel_for_listener = options.cancel.clone();
        let retire_hook: RetireHook = Arc::new(move || {
            retired.store(true, Ordering::Release);
        });

        let wrapped: SubscriptionListener = Arc::new(move |val: Value| {
            if retired_for_listener.load(Ordering::Acquire) {
                return;
            }
            if cancel_for_listener
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                return;
            }
            invoke_listener(&listener, UserEventsEvent::from_value(val));
        });

        self.tracker
            .subscribe(
                &self.transport,
                "user",
                payload,
                wrapped,
                options,
                Some(retire_hook),
            )
            .await
    }

    // ------------------------------------------------------------------------
    // 26. user_fills
    // ------------------------------------------------------------------------

    /// Subscribe to trade fill updates for a specific user (`userFills`, `aggregateByTime` defaults to `false`).
    pub async fn user_fills<F>(
        &self,
        params: UserFillsParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(UserFillsEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let payload = json!({
            "type": "userFills",
            "user": user,
            "aggregateByTime": params.aggregate_by_time.unwrap_or(false),
        });
        self.subscribe_typed("userFills", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 27. user_fundings
    // ------------------------------------------------------------------------

    /// Subscribe to funding payment updates for a specific user (`userFundings`).
    pub async fn user_fundings<F>(
        &self,
        params: UserFundingsParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(UserFundingsEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let payload = json!({
            "type": "userFundings",
            "user": user,
        });
        self.subscribe_typed("userFundings", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 28. user_historical_orders
    // ------------------------------------------------------------------------

    /// Subscribe to historical order updates for a specific user (`userHistoricalOrders`).
    pub async fn user_historical_orders<F>(
        &self,
        params: UserHistoricalOrdersParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(UserHistoricalOrdersEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let payload = json!({
            "type": "userHistoricalOrders",
            "user": user,
        });
        self.subscribe_typed("userHistoricalOrders", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 29. user_non_funding_ledger_updates
    // ------------------------------------------------------------------------

    /// Subscribe to non-funding ledger updates for a specific user (`userNonFundingLedgerUpdates`).
    pub async fn user_non_funding_ledger_updates<F>(
        &self,
        params: UserNonFundingLedgerUpdatesParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(UserNonFundingLedgerUpdatesEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let payload = json!({
            "type": "userNonFundingLedgerUpdates",
            "user": user,
        });
        self.subscribe_typed("userNonFundingLedgerUpdates", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 30. user_twap_history
    // ------------------------------------------------------------------------

    /// Subscribe to TWAP order history updates for a specific user (`userTwapHistory`).
    pub async fn user_twap_history<F>(
        &self,
        params: UserTwapHistoryParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(UserTwapHistoryEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let payload = json!({
            "type": "userTwapHistory",
            "user": user,
        });
        self.subscribe_typed("userTwapHistory", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 31. user_twap_slice_fills
    // ------------------------------------------------------------------------

    /// Subscribe to TWAP slice execution fill updates for a specific user (`userTwapSliceFills`).
    pub async fn user_twap_slice_fills<F>(
        &self,
        params: UserTwapSliceFillsParams,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(UserTwapSliceFillsEvent) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let payload = json!({
            "type": "userTwapSliceFills",
            "user": user,
        });
        self.subscribe_typed("userTwapSliceFills", payload, listener, options)
            .await
    }

    // ------------------------------------------------------------------------
    // 32. web_data3
    // ------------------------------------------------------------------------

    /// Subscribe to comprehensive user and market data updates (`webData3`).
    pub async fn web_data3<F>(
        &self,
        params: WebData3Params,
        listener: F,
        options: SubscribeOptions,
    ) -> Result<Arc<Subscription>>
    where
        F: Fn(WebData3Event) + Send + Sync + 'static,
    {
        let user = normalize_address(&params.user)?;
        let payload = json!({
            "type": "webData3",
            "user": user,
        });
        self.subscribe_typed("webData3", payload, listener, options)
            .await
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use flate2::write::DeflateEncoder;
    use flate2::Compression;
    use std::io::Write;
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::oneshot;

    const USER_UPPER: &str = "0xAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const USER_LOWER: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OTHER_USER: &str = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn compress_b64(val: &Value) -> String {
        let raw = serde_json::to_vec(val).unwrap();
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&raw).unwrap();
        let deflated = enc.finish().unwrap();
        BASE64_STANDARD.encode(deflated)
    }

    struct RecordedCall {
        channel: String,
        payload: Value,
        listener: SubscriptionListener,
        options: SubscribeOptions,
    }

    struct MockTransport {
        calls: Mutex<Vec<RecordedCall>>,
        unsubscribe_calls: Arc<AtomicUsize>,
    }

    impl MockTransport {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                unsubscribe_calls: Arc::new(AtomicUsize::new(0)),
            })
        }

        fn emit_all(&self, channel: &str, data: Value) {
            let listeners: Vec<SubscriptionListener> = self
                .calls
                .lock()
                .iter()
                .filter(|c| c.channel == channel)
                .map(|c| Arc::clone(&c.listener))
                .collect();
            for l in listeners {
                l(data.clone());
            }
        }

        fn emit_index(&self, idx: usize, data: Value) {
            let listener = Arc::clone(&self.calls.lock()[idx].listener);
            listener(data);
        }

        fn trigger_error(&self, idx: usize, err: &HyperliquidError) {
            let cb = self.calls.lock()[idx].options.on_error.clone();
            if let Some(f) = cb {
                f(err);
            }
        }

        fn unsub_count(&self) -> usize {
            self.unsubscribe_calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl SubscriptionTransport for MockTransport {
        fn is_testnet(&self) -> bool {
            true
        }

        async fn subscribe(
            &self,
            channel: &str,
            payload: Value,
            listener: SubscriptionListener,
            options: SubscribeOptions,
        ) -> Result<Subscription> {
            self.calls.lock().push(RecordedCall {
                channel: channel.to_owned(),
                payload,
                listener,
                options,
            });
            let counter = Arc::clone(&self.unsubscribe_calls);
            Ok(Subscription::from_sync(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            }))
        }
    }

    struct PendingTransport {
        pending: Mutex<Vec<oneshot::Sender<Result<Subscription>>>>,
        unsubscribe_calls: Arc<AtomicUsize>,
    }

    impl PendingTransport {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                pending: Mutex::new(Vec::new()),
                unsubscribe_calls: Arc::new(AtomicUsize::new(0)),
            })
        }

        fn confirm_next(&self, fail_unsub: bool) {
            let tx = self.pending.lock().remove(0);
            let counter = Arc::clone(&self.unsubscribe_calls);
            let sub = Subscription::new(
                Box::new(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        if fail_unsub {
                            Err(HyperliquidError::transport("socket closed"))
                        } else {
                            Ok(())
                        }
                    })
                }),
                CancellationToken::new(),
                Arc::new(Mutex::new(None)),
            );
            let _ = tx.send(Ok(sub));
        }

        fn fail_next(&self, msg: &str) {
            let tx = self.pending.lock().remove(0);
            let _ = tx.send(Err(HyperliquidError::transport(msg)));
        }

        fn unsub_count(&self) -> usize {
            self.unsubscribe_calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl SubscriptionTransport for PendingTransport {
        fn is_testnet(&self) -> bool {
            true
        }

        async fn subscribe(
            &self,
            _channel: &str,
            _payload: Value,
            _listener: SubscriptionListener,
            _options: SubscribeOptions,
        ) -> Result<Subscription> {
            let (tx, rx) = oneshot::channel();
            self.pending.lock().push(tx);
            rx.await
                .map_err(|_| HyperliquidError::transport("dropped"))?
        }
    }

    #[test]
    fn decompress_roundtrip_and_error_cases() {
        // Small delta
        let delta = json!({ "BTC": { "markPx": "97000.5", "midPx": "97000.0" } });
        let b64 = compress_b64(&delta);
        let decoded: FastAssetCtxsEvent = decompress_raw_deflate_json(&b64).unwrap();
        assert_eq!(decoded["BTC"].mark_px.as_deref(), Some("97000.5"));
        assert_eq!(decoded["BTC"].mid_px.as_deref(), Some("97000.0"));

        // Large 320-coin snapshot (> 16 KiB)
        let mut snap = serde_json::Map::new();
        for i in 0..320 {
            snap.insert(
                format!("COIN{i}"),
                json!({ "markPx": format!("{:.4}", 1000.0 + i as f64 * 1.37), "midPx": null }),
            );
        }
        let snap_b64 = compress_b64(&Value::Object(snap));
        let snap_decoded: FastAssetCtxsEvent = decompress_raw_deflate_json(&snap_b64).unwrap();
        assert_eq!(snap_decoded.len(), 320);
        assert_eq!(snap_decoded["COIN0"].mid_px, None);

        // Error cases
        assert!(decompress_raw_deflate_value("").is_err());
        assert!(decompress_raw_deflate_value("abc").is_err());
        assert!(decompress_raw_deflate_value("!!!!").is_err());
        assert!(decompress_raw_deflate_value("YQ==").is_err());
        // Truncated deflate stream
        let raw = BASE64_STANDARD.decode(&snap_b64).unwrap();
        let truncated_b64 = BASE64_STANDARD.encode(&raw[..12]);
        assert!(decompress_raw_deflate_value(&truncated_b64).is_err());
    }

    #[tokio::test]
    async fn all_32_channels_wire_payloads_and_filters() {
        let transport = MockTransport::new();
        let dyn_transport: Arc<dyn SubscriptionTransport> = transport.clone();
        let client = SubscriptionClient::new(dyn_transport);

        // 1. active_asset_ctx
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        client
            .active_asset_ctx(
                ActiveAssetCtxParams::new("ETH"),
                move |e| g.lock().push(e),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(transport.calls.lock()[0].channel, "activeAssetCtx");
        assert_eq!(
            transport.calls.lock()[0].payload,
            json!({ "type": "activeAssetCtx", "coin": "ETH" })
        );
        transport.emit_index(0, json!({ "coin": "ETH", "ctx": { "markPx": "3000" } }));
        assert_eq!(got.lock().len(), 1);
        assert_eq!(got.lock()[0].ctx.mark_px, "3000");

        // 2. active_asset_data (post-filter user + address lowercasing)
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        client
            .active_asset_data(
                ActiveAssetDataParams::new("ETH", USER_UPPER),
                move |e| g.lock().push(e),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        let idx = transport.calls.lock().len() - 1;
        assert_eq!(
            transport.calls.lock()[idx].payload,
            json!({ "type": "activeAssetData", "coin": "ETH", "user": USER_LOWER })
        );
        transport.emit_index(idx, json!({ "coin": "ETH", "user": OTHER_USER }));
        transport.emit_index(idx, json!({ "coin": "ETH", "user": USER_LOWER, "markPx": "3000" }));
        assert_eq!(got.lock().len(), 1);

        // 3. active_spot_asset_ctx (wire type activeAssetCtx, channel activeSpotAssetCtx!)
        client
            .active_spot_asset_ctx(
                ActiveSpotAssetCtxParams::new("@1"),
                |_| {},
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        let idx = transport.calls.lock().len() - 1;
        assert_eq!(transport.calls.lock()[idx].channel, "activeSpotAssetCtx");
        assert_eq!(
            transport.calls.lock()[idx].payload,
            json!({ "type": "activeAssetCtx", "coin": "@1" })
        );

        // 4. all_dexs_asset_ctxs
        client
            .all_dexs_asset_ctxs(|_| {}, SubscribeOptions::default())
            .await
            .unwrap();
        assert_eq!(
            transport.calls.lock().last().unwrap().payload,
            json!({ "type": "allDexsAssetCtxs" })
        );

        // 5. all_dexs_clearinghouse_state
        client
            .all_dexs_clearinghouse_state(
                AllDexsClearinghouseStateParams::new(USER_UPPER),
                |_| {},
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            transport.calls.lock().last().unwrap().payload,
            json!({ "type": "allDexsClearinghouseState", "user": USER_LOWER })
        );

        // 6. all_mids (empty string dex normalized to None + post-filter)
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        client
            .all_mids(
                AllMidsParams::with_dex(""),
                move |e| g.lock().push(e),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        let idx = transport.calls.lock().len() - 1;
        assert_eq!(transport.calls.lock()[idx].payload, json!({ "type": "allMids" }));
        transport.emit_index(idx, json!({ "mids": { "BTC": "1" }, "dex": "unit" }));
        transport.emit_index(idx, json!({ "mids": { "BTC": "2" } }));
        assert_eq!(got.lock().len(), 1);
        assert_eq!(got.lock()[0].mids["BTC"], "2");

        // 7. asset_ctxs (default "" + post-filter)
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        client
            .asset_ctxs(
                AssetCtxsParams::default(),
                move |e| g.lock().push(e),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        let idx = transport.calls.lock().len() - 1;
        assert_eq!(
            transport.calls.lock()[idx].payload,
            json!({ "type": "assetCtxs", "dex": "" })
        );
        transport.emit_index(idx, json!({ "dex": "unit", "ctxs": [] }));
        transport.emit_index(idx, json!({ "dex": "", "ctxs": [] }));
        assert_eq!(got.lock().len(), 1);

        // 8. bbo
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        client
            .bbo(
                BboParams::new("BTC"),
                move |e| g.lock().push(e),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        let idx = transport.calls.lock().len() - 1;
        transport.emit_index(
            idx,
            json!({ "coin": "BTC", "time": 123, "bbo": [{ "px": "100", "sz": "1", "n": 2 }, null] }),
        );
        assert_eq!(got.lock()[0].bbo[0].as_ref().unwrap().px, "100");
        assert!(got.lock()[0].bbo[1].is_none());

        // 9. candle (interval validation + post-filter)
        assert!(client
            .candle(
                CandleParams::new("ETH", "7m"),
                |_| {},
                SubscribeOptions::default()
            )
            .await
            .is_err());
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        client
            .candle(
                CandleParams::new("ETH", "1h"),
                move |e| g.lock().push(e),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        let idx = transport.calls.lock().len() - 1;
        transport.emit_index(idx, json!({ "s": "ETH", "i": "1m", "t": 1, "T": 2 }));
        transport.emit_index(idx, json!({ "s": "ETH", "i": "1h", "t": 1, "T": 2 }));
        assert_eq!(got.lock().len(), 1);
        assert_eq!(got.lock()[0].t_close, 2);

        // 10. clearinghouse_state (default "" + post-filter)
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        client
            .clearinghouse_state(
                ClearinghouseStateParams::new(USER_LOWER),
                move |e| g.lock().push(e),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        let idx = transport.calls.lock().len() - 1;
        assert_eq!(
            transport.calls.lock()[idx].payload,
            json!({ "type": "clearinghouseState", "user": USER_LOWER, "dex": "" })
        );
        transport.emit_index(idx, json!({ "dex": "unit", "user": USER_LOWER, "clearinghouseState": {} }));
        transport.emit_index(idx, json!({ "dex": "", "user": USER_LOWER, "clearinghouseState": {} }));
        assert_eq!(got.lock().len(), 1);

        // 13. l2_book (validation + null defaults + optional fast)
        assert!(client
            .l2_book(
                L2BookParams::new("ETH").with_n_sig_figs(6),
                |_| {},
                SubscribeOptions::default()
            )
            .await
            .is_err());
        client
            .l2_book(L2BookParams::new("ETH"), |_| {}, SubscribeOptions::default())
            .await
            .unwrap();
        assert_eq!(
            transport.calls.lock().last().unwrap().payload,
            json!({ "type": "l2Book", "coin": "ETH", "nSigFigs": null, "mantissa": null })
        );
        client
            .l2_book(
                L2BookParams::new("ETH")
                    .with_n_sig_figs(5)
                    .with_mantissa(2)
                    .with_fast(true),
                |_| {},
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            transport.calls.lock().last().unwrap().payload,
            json!({ "type": "l2Book", "coin": "ETH", "nSigFigs": 5, "mantissa": 2, "fast": true })
        );

        // 14-17, 20-23, 25-32 wire payload checks
        client
            .notification(NotificationParams::new(USER_LOWER), |_| {}, SubscribeOptions::default())
            .await
            .unwrap();
        client
            .open_orders(OpenOrdersParams::new(USER_LOWER), |_| {}, SubscribeOptions::default())
            .await
            .unwrap();
        assert_eq!(
            transport.calls.lock().last().unwrap().payload,
            json!({ "type": "openOrders", "user": USER_LOWER, "dex": "" })
        );
        client
            .order_updates(OrderUpdatesParams::new(USER_LOWER), |_| {}, SubscribeOptions::default())
            .await
            .unwrap();
        client
            .outcome_meta_updates(|_| {}, SubscribeOptions::default())
            .await
            .unwrap();
        client
            .spot_asset_ctxs(|_| {}, SubscribeOptions::default())
            .await
            .unwrap();
        client
            .spot_state(
                SpotStateParams::new(USER_LOWER).with_ignore_portfolio_margin(true),
                |_| {},
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            transport.calls.lock().last().unwrap().payload,
            json!({ "type": "spotState", "user": USER_LOWER, "ignorePortfolioMargin": true })
        );
        client
            .trades(TradesParams::new("ETH"), |_| {}, SubscribeOptions::default())
            .await
            .unwrap();
        client
            .twap_states(TwapStatesParams::new(USER_LOWER), |_| {}, SubscribeOptions::default())
            .await
            .unwrap();
        assert_eq!(
            transport.calls.lock().last().unwrap().payload,
            json!({ "type": "twapStates", "user": USER_LOWER, "dex": "" })
        );

        // 25. user_events -> channel "user", forward-compat Unknown(Value)
        let ue = Arc::new(Mutex::new(Vec::new()));
        let uec = ue.clone();
        client
            .user_events(
                UserEventsParams::new(USER_LOWER),
                move |e| uec.lock().push(e),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        let idx = transport.calls.lock().len() - 1;
        assert_eq!(transport.calls.lock()[idx].channel, "user");
        assert_eq!(
            transport.calls.lock()[idx].payload,
            json!({ "type": "userEvents", "user": USER_LOWER })
        );
        transport.emit_index(idx, json!({ "fills": [] }));
        transport.emit_index(idx, json!({ "brandNewVariant": { "k": 42 } }));
        assert_eq!(ue.lock().len(), 2);
        assert!(matches!(ue.lock()[0], UserEventsEvent::Fills(_)));
        assert_eq!(
            ue.lock()[1],
            UserEventsEvent::Unknown(json!({ "brandNewVariant": { "k": 42 } }))
        );

        // 26. user_fills (aggregateByTime defaults to false)
        client
            .user_fills(UserFillsParams::new(USER_LOWER), |_| {}, SubscribeOptions::default())
            .await
            .unwrap();
        assert_eq!(
            transport.calls.lock().last().unwrap().payload,
            json!({ "type": "userFills", "user": USER_LOWER, "aggregateByTime": false })
        );

        // 27-32
        client
            .user_fundings(UserFundingsParams::new(USER_LOWER), |_| {}, SubscribeOptions::default())
            .await
            .unwrap();
        client
            .user_historical_orders(
                UserHistoricalOrdersParams::new(USER_LOWER),
                |_| {},
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        client
            .user_non_funding_ledger_updates(
                UserNonFundingLedgerUpdatesParams::new(USER_LOWER),
                |_| {},
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        client
            .user_twap_history(
                UserTwapHistoryParams::new(USER_LOWER),
                |_| {},
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        client
            .user_twap_slice_fills(
                UserTwapSliceFillsParams::new(USER_LOWER),
                |_| {},
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        client
            .web_data3(WebData3Params::new(USER_LOWER), |_| {}, SubscribeOptions::default())
            .await
            .unwrap();

        // Address validation check
        assert!(client
            .web_data3(WebData3Params::new("0x123"), |_| {}, SubscribeOptions::default())
            .await
            .is_err());

        // 24. unsubscribe_all tears down every tracked sub
        let total = transport.calls.lock().len();
        client.unsubscribe_all().await.unwrap();
        assert_eq!(transport.unsub_count(), total);
        client.unsubscribe_all().await.unwrap();
        assert_eq!(transport.unsub_count(), total);
    }

    #[tokio::test]
    async fn fast_asset_ctxs_fanout_pac_sac_and_l2() {
        let transport = MockTransport::new();
        let dyn_transport: Arc<dyn SubscriptionTransport> = transport.clone();
        let client = SubscriptionClient::new(dyn_transport);

        // 10 fastAssetCtxs listeners + decode error callback
        let deliveries = Arc::new(AtomicUsize::new(0));
        let decode_errors = Arc::new(AtomicUsize::new(0));
        for _ in 0..10 {
            let d = deliveries.clone();
            let de = decode_errors.clone();
            client
                .fast_asset_ctxs(
                    move |m| {
                        assert_eq!(m["ETH"].mark_px.as_deref(), Some("3000"));
                        d.fetch_add(1, Ordering::SeqCst);
                    },
                    SubscribeOptions {
                        on_decode_error: Some(Arc::new(move |_| {
                            de.fetch_add(1, Ordering::SeqCst);
                        })),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }

        let frame = Value::String(compress_b64(&json!({ "ETH": { "markPx": "3000", "midPx": "3001" } })));
        transport.emit_all("fastAssetCtxs", frame.clone());
        transport.emit_all("fastAssetCtxs", frame);
        assert_eq!(deliveries.load(Ordering::SeqCst), 20);

        transport.emit_all("fastAssetCtxs", Value::String("%%%bad%%%".to_owned()));
        assert_eq!(decode_errors.load(Ordering::SeqCst), 10);

        // l2 snapshots, uncompressed diffs, compressed diffs, coin filter, corrupt diff
        let btc_events = Arc::new(Mutex::new(Vec::new()));
        let eth_events = Arc::new(Mutex::new(Vec::new()));
        let l2_errs = Arc::new(AtomicUsize::new(0));
        {
            let b = btc_events.clone();
            let errs = l2_errs.clone();
            client
                .l2(
                    L2Params::new("BTC"),
                    move |e| b.lock().push(e),
                    SubscribeOptions {
                        on_decode_error: Some(Arc::new(move |_| {
                            errs.fetch_add(1, Ordering::SeqCst);
                        })),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        {
            let e = eth_events.clone();
            client
                .l2(L2Params::new("ETH"), move |ev| e.lock().push(ev), SubscribeOptions::default())
                .await
                .unwrap();
        }

        transport.emit_all(
            "l2",
            json!({ "s": { "coin": "BTC", "time": 1, "levels": [[{ "px": "100", "sz": "1", "n": 1 }], []] } }),
        );
        transport.emit_all(
            "l2",
            json!({ "u": { "c": "ETH", "t": 2, "l": [[], []], "r": [[], []] } }),
        );
        transport.emit_all(
            "l2",
            json!({ "c": compress_b64(&json!({ "c": "BTC", "t": 3, "l": [[{ "p": "101", "s": "2" }], []], "r": [[0], []] })) }),
        );
        transport.emit_all("l2", json!({ "c": "invalid" }));
        transport.emit_all("l2", json!({ "c": compress_b64(&json!({ "missingCoin": true })) }));
        transport.emit_all("l2", Value::Null);

        assert_eq!(btc_events.lock().len(), 2);
        assert!(matches!(btc_events.lock()[0], L2Event::Snapshot(_)));
        assert!(matches!(btc_events.lock()[1], L2Event::Update(_)));
        assert_eq!(eth_events.lock().len(), 1);
        assert_eq!(l2_errs.load(Ordering::SeqCst), 2);

        // pac + sac
        let pac_got = Arc::new(Mutex::new(Vec::new()));
        let pg = pac_got.clone();
        client
            .pac(move |e| pg.lock().push(e), SubscribeOptions::default())
            .await
            .unwrap();
        transport.emit_all(
            "pac",
            Value::String(compress_b64(&json!([["", [{ "markPx": "50000" }]]]))),
        );
        assert_eq!(pac_got.lock().len(), 1);
        assert_eq!(pac_got.lock()[0][0].0, "");

        let sac_got = Arc::new(Mutex::new(Vec::new()));
        let sg = sac_got.clone();
        client
            .sac(move |e| sg.lock().push(e), SubscribeOptions::default())
            .await
            .unwrap();
        transport.emit_all(
            "sac",
            Value::String(compress_b64(&json!({ "@1": { "markPx": "1.5" } }))),
        );
        assert_eq!(sac_got.lock().len(), 1);
        assert_eq!(sac_got.lock()[0]["@1"]["markPx"], "1.5");
    }

    #[tokio::test]
    async fn unsubscribe_all_shared_scope_failure_signal_and_inflight_epoch_retirement() {
        // Two clients sharing one transport share teardown scope + failure_signal synthesis.
        let transport = MockTransport::new();
        let dyn_t: Arc<dyn SubscriptionTransport> = transport.clone();
        let client_a = SubscriptionClient::new(dyn_t.clone());
        let client_b = SubscriptionClient::new(dyn_t.clone());

        let err_count = Arc::new(AtomicUsize::new(0));
        let ec = err_count.clone();
        let sub_fail = client_a
            .all_mids(
                AllMidsParams::default(),
                |_| {},
                SubscribeOptions {
                    on_error: Some(Arc::new(move |_| {
                        ec.fetch_add(1, Ordering::SeqCst);
                    })),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let sub_live = client_b
            .bbo(BboParams::new("ETH"), |_| {}, SubscribeOptions::default())
            .await
            .unwrap();

        assert!(!sub_fail.failure_signal().is_cancelled());
        transport.trigger_error(0, &HyperliquidError::transport("boom"));
        assert_eq!(err_count.load(Ordering::SeqCst), 1);
        assert!(sub_fail.failure_signal().is_cancelled());
        assert_eq!(sub_fail.failure_reason().as_deref(), Some("transport error: boom"));

        // Failed sub already left the registry; unsubscribe_all only unsubscribes sub_live.
        unsubscribe_all(&dyn_t).await.unwrap();
        assert_eq!(transport.unsub_count(), 1);
        assert!(!sub_live.failure_signal().is_cancelled());

        // In-flight confirmation retired by epoch bump.
        let pending = PendingTransport::new();
        let dyn_p: Arc<dyn SubscriptionTransport> = pending.clone();
        let pclient = SubscriptionClient::new(dyn_p);

        let pclient_clone = pclient.clone();
        let handle = tokio::spawn(async move {
            pclient_clone
                .all_mids(AllMidsParams::default(), |_| {}, SubscribeOptions::default())
                .await
        });
        tokio::task::yield_now().await;

        pclient.unsubscribe_all().await.unwrap();
        assert_eq!(pending.unsub_count(), 0);

        // Confirm after unsubscribe_all with a failing teardown — caller still resolves Ok!
        pending.confirm_next(true);
        let sub = handle.await.unwrap().unwrap();
        tokio::task::yield_now().await;
        assert_eq!(pending.unsub_count(), 1);
        assert_eq!(pclient.tracker().active_count(), 0);
        let _ = sub;

        // In-flight subscribe that fails after unsubscribe_all returns Err normally.
        let pclient_clone2 = pclient.clone();
        let handle2 = tokio::spawn(async move {
            pclient_clone2
                .all_mids(AllMidsParams::default(), |_| {}, SubscribeOptions::default())
                .await
        });
        tokio::task::yield_now().await;
        pclient.unsubscribe_all().await.unwrap();
        pending.fail_next("subscription refused");
        assert!(handle2.await.unwrap().is_err());
        assert_eq!(pending.unsub_count(), 1);
    }

    #[tokio::test]
    async fn single_decode_fanout_panic_isolation_cancellation_and_late_join() {
        use flate2::write::ZlibEncoder;

        // Zlib-wrapped (non-raw) deflate must be rejected.
        let mut zenc = ZlibEncoder::new(Vec::new(), Compression::default());
        zenc.write_all(br#"{"BTC":{"markPx":"1"}}"#).unwrap();
        let zlib_b64 = BASE64_STANDARD.encode(zenc.finish().unwrap());
        assert!(decompress_raw_deflate_value(&zlib_b64).is_err());

        // Empty raw deflate stream must fail JSON parse without poisoning thread-local scratch.
        let mut empty_enc = DeflateEncoder::new(Vec::new(), Compression::default());
        empty_enc.write_all(b"").unwrap();
        let empty_b64 = BASE64_STANDARD.encode(empty_enc.finish().unwrap());
        assert!(decompress_raw_deflate_value(&empty_b64).is_err());

        // 10 fastAssetCtxs listeners across 20 frames (including 1 panicking listener + 1 cancelled listener).
        let transport = MockTransport::new();
        let dyn_t: Arc<dyn SubscriptionTransport> = transport.clone();
        let client = SubscriptionClient::new(dyn_t);

        let deliveries = Arc::new(AtomicUsize::new(0));
        let cancel_tok = CancellationToken::new();

        // Listener 0: panics on every frame (must NOT break listeners 1..9 or poison mutex).
        client
            .fast_asset_ctxs(
                |_| panic!("isolated listener fault"),
                SubscribeOptions::default(),
            )
            .await
            .unwrap();
        // Listener 1: cancelled mid-stream.
        {
            let d = deliveries.clone();
            client
                .fast_asset_ctxs(
                    move |_| {
                        d.fetch_add(1, Ordering::SeqCst);
                    },
                    SubscribeOptions {
                        cancel: Some(cancel_tok.clone()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        // Listeners 2..10: healthy listeners.
        let mut healthy_subs = Vec::new();
        for _ in 0..8 {
            let d = deliveries.clone();
            healthy_subs.push(
                client
                    .fast_asset_ctxs(
                        move |m| {
                            assert!(m.contains_key("COIN0"));
                            d.fetch_add(1, Ordering::SeqCst);
                        },
                        SubscribeOptions::default(),
                    )
                    .await
                    .unwrap(),
            );
        }

        let frame_a = Value::String(compress_b64(&json!({ "COIN0": { "markPx": "100" } })));
        let frame_b = Value::String(compress_b64(&json!({ "COIN0": { "markPx": "101" } })));

        let before = TEST_DECOMPRESS_CALLS.with(|c| c.get());
        for i in 0..20 {
            transport.emit_all(
                "fastAssetCtxs",
                if i % 2 == 0 {
                    frame_a.clone()
                } else {
                    frame_b.clone()
                },
            );
        }
        let decodes_batch1 = TEST_DECOMPRESS_CALLS.with(|c| c.get()) - before;
        assert_eq!(
            decodes_batch1, 20,
            "must decode strictly once per frame across 10 listeners"
        );
        // 9 non-panicking listeners * 20 frames = 180 deliveries
        assert_eq!(deliveries.load(Ordering::SeqCst), 180);

        // Cancel listener 1, unsubscribe listener 2, join a new late listener 10, then re-emit identical frame_a.
        cancel_tok.cancel();
        healthy_subs[0].unsubscribe().await.unwrap();
        let late_count = Arc::new(AtomicUsize::new(0));
        {
            let lc = late_count.clone();
            client
                .fast_asset_ctxs(
                    move |_| {
                        lc.fetch_add(1, Ordering::SeqCst);
                    },
                    SubscribeOptions::default(),
                )
                .await
                .unwrap();
        }

        let before2 = TEST_DECOMPRESS_CALLS.with(|c| c.get());
        transport.emit_all("fastAssetCtxs", frame_a.clone());
        transport.emit_all("fastAssetCtxs", frame_a);
        let decodes_batch2 = TEST_DECOMPRESS_CALLS.with(|c| c.get()) - before2;
        assert_eq!(
            decodes_batch2, 2,
            "must decode strictly once per repeated frame after churn"
        );
        // Remaining 7 healthy listeners * 2 = 14 added to deliveries
        assert_eq!(deliveries.load(Ordering::SeqCst), 194);
        assert_eq!(late_count.load(Ordering::SeqCst), 2);

        // Multi-coin l2 compressed diff single-decode verification (BTC x4, ETH x1, SOL x1).
        let btc_hits = Arc::new(AtomicUsize::new(0));
        for _ in 0..4 {
            let h = btc_hits.clone();
            client
                .l2(
                    L2Params::new("BTC"),
                    move |_| {
                        h.fetch_add(1, Ordering::SeqCst);
                    },
                    SubscribeOptions::default(),
                )
                .await
                .unwrap();
        }
        let eth_hits = Arc::new(AtomicUsize::new(0));
        {
            let h = eth_hits.clone();
            client
                .l2(
                    L2Params::new("ETH"),
                    move |_| {
                        h.fetch_add(1, Ordering::SeqCst);
                    },
                    SubscribeOptions::default(),
                )
                .await
                .unwrap();
        }
        client
            .l2(L2Params::new("SOL"), |_| {}, SubscribeOptions::default())
            .await
            .unwrap();

        let l2_before = TEST_DECOMPRESS_CALLS.with(|c| c.get());
        transport.emit_all(
            "l2",
            json!({ "c": compress_b64(&json!({ "c": "BTC", "t": 1, "l": [[], []], "r": [[], []] })) }),
        );
        transport.emit_all(
            "l2",
            json!({ "c": compress_b64(&json!({ "c": "ETH", "t": 2, "l": [[], []], "r": [[], []] })) }),
        );
        let l2_decodes = TEST_DECOMPRESS_CALLS.with(|c| c.get()) - l2_before;
        assert_eq!(
            l2_decodes, 2,
            "l2 compressed frames must decode once across all sibling coins"
        );
        assert_eq!(btc_hits.load(Ordering::SeqCst), 4);
        assert_eq!(eth_hits.load(Ordering::SeqCst), 1);

        client.unsubscribe_all().await.unwrap();
    }

    #[test]
    fn full_schema_roundtrips_for_complex_enums() {
        // UserEventsEvent: all 6 known variants + Unknown
        let user_events = vec![
            json!({ "fills": [{ "coin": "ETH", "px": "3000", "sz": "1", "side": "B", "time": 1, "startPosition": "0", "dir": "Open Long", "closedPnl": "0", "hash": "0x0", "oid": 1, "crossed": true, "fee": "0.1", "tid": 1, "feeToken": "USDC", "twapId": null }] }),
            json!({ "funding": { "time": 1, "coin": "BTC", "usdc": "-1.5", "szi": "1", "fundingRate": "0.0001", "nSamples": 1 } }),
            json!({ "liquidation": { "lid": 9, "liquidator": USER_LOWER, "liquidated_user": OTHER_USER, "liquidated_ntl_pos": "100", "liquidated_account_value": "50" } }),
            json!({ "nonUserCancel": [{ "coin": "SOL", "oid": 42 }] }),
            json!({ "twapHistory": [{ "time": 1, "state": { "coin": "ETH", "executedNtl": "0", "executedSz": "0", "minutes": 5, "randomize": false, "reduceOnly": false, "side": "B", "sz": "1", "timestamp": 1, "user": USER_LOWER }, "status": { "status": "activated" }, "twapId": 7 }] }),
            json!({ "twapSliceFills": [{ "fill": { "coin": "ETH", "px": "3000", "sz": "0.1", "side": "B", "time": 1, "startPosition": "0", "dir": "Open Long", "closedPnl": "0", "hash": "0x0", "oid": 1, "crossed": true, "fee": "0.01", "tid": 2, "feeToken": "USDC", "twapId": 7 }, "twapId": 7 }] }),
            json!({ "futureEvent": { "foo": "bar" } }),
        ];
        for raw in user_events {
            let parsed: UserEventsEvent = serde_json::from_value(raw.clone()).unwrap();
            let back = serde_json::to_value(&parsed).unwrap();
            assert_eq!(
                back.as_object().unwrap().keys().next(),
                raw.as_object().unwrap().keys().next()
            );
        }

        // OutcomeMetaUpdate: all 4 known variants + Unknown
        let outcome_raw = json!({
            "updates": [
                { "outcomeCreated": { "outcome": 1, "name": "Yes", "description": "desc", "sideSpecs": [{ "name": "YES", "token": 10 }], "quoteToken": "USDC" } },
                { "outcomeSettled": { "outcome": 1 } },
                { "questionUpdated": { "question": 2, "name": "Q", "description": "D", "fallbackOutcome": 0, "namedOutcomes": [1], "settledNamedOutcomes": [] } },
                { "questionSettled": { "question": 2 } },
                { "brandNewOutcomeEvent": { "x": 1 } }
            ]
        });
        let parsed_om: OutcomeMetaUpdatesEvent = serde_json::from_value(outcome_raw).unwrap();
        assert_eq!(parsed_om.updates.len(), 5);
        assert!(matches!(
            parsed_om.updates[0],
            OutcomeMetaUpdate::OutcomeCreated(_)
        ));
        assert!(matches!(
            parsed_om.updates[1],
            OutcomeMetaUpdate::OutcomeSettled(_)
        ));
        assert!(matches!(
            parsed_om.updates[2],
            OutcomeMetaUpdate::QuestionUpdated(_)
        ));
        assert!(matches!(
            parsed_om.updates[3],
            OutcomeMetaUpdate::QuestionSettled(_)
        ));
        assert!(matches!(
            parsed_om.updates[4],
            OutcomeMetaUpdate::Unknown(_)
        ));

        // OrderProcessingStatus: known + unknown
        let status_open: OrderProcessingStatus = serde_json::from_value(json!("open")).unwrap();
        assert_eq!(status_open, OrderProcessingStatus::Open);
        assert_eq!(status_open, "open");
        let status_custom: OrderProcessingStatus =
            serde_json::from_value(json!("futureRejected")).unwrap();
        assert_eq!(
            status_custom,
            OrderProcessingStatus::Unknown("futureRejected".to_owned())
        );

        // LedgerDelta: known + unknown
        let ledger_raw = json!({
            "user": USER_LOWER,
            "nonFundingLedgerUpdates": [
                { "time": 1, "hash": "0x0", "delta": { "type": "deposit", "usdc": "500" } },
                { "time": 2, "hash": "0x1", "delta": { "type": "accountClassTransfer", "usdc": "100", "toPerp": true } },
                { "time": 3, "hash": "0x2", "delta": { "type": "borrowLend", "token": "USDC", "operation": "supply", "amount": "50", "interestAmount": "0.1" } },
                { "time": 4, "hash": "0x3", "delta": { "type": "futureDeltaType", "extra": 123 } }
            ],
            "isSnapshot": true
        });
        let parsed_ledger: UserNonFundingLedgerUpdatesEvent =
            serde_json::from_value(ledger_raw).unwrap();
        assert_eq!(parsed_ledger.non_funding_ledger_updates.len(), 4);
        assert!(matches!(
            parsed_ledger.non_funding_ledger_updates[0].delta,
            LedgerDelta::Deposit { .. }
        ));
        assert!(matches!(
            parsed_ledger.non_funding_ledger_updates[3].delta,
            LedgerDelta::Unknown(_)
        ));
    }

    #[test]
    fn decompress_first_frame_exceeding_16kib_on_fresh_thread() {
        // Regression test: first frame >16 KiB on a fresh thread (before scratch buffer grows)
        // must expand and decompress cleanly on pass 1.
        let mut big = serde_json::Map::new();
        for i in 0..400 {
            big.insert(
                format!("COIN{i}"),
                json!({
                    "markPx": format!("{:.4}", 100.0 + i as f64 * 1.2345),
                    "midPx": format!("{:.4}", 100.005 + i as f64 * 1.2345)
                }),
            );
        }
        let val = Value::Object(big);
        let raw_json = serde_json::to_string(&val).unwrap();
        assert!(raw_json.len() > 20_000);
        let compressed = compress_b64(&val);

        let handle = std::thread::spawn(move || {
            let decoded: FastAssetCtxsEvent = decompress_raw_deflate_json(&compressed).unwrap();
            assert_eq!(decoded.len(), 400);
            assert!(decoded.contains_key("COIN0"));
            assert!(decoded.contains_key("COIN399"));
        });
        handle.join().unwrap();
    }
}
