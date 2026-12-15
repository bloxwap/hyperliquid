//! Optional bounded microbatching for independent `order` callers.
//!
//! Mirrors `packages/hyperliquid/src/actions/orderBatcher.ts`:
//! - Partitions queued orders strictly by `(grouping, builder, vault_address, expires_after, order_class)`
//!   (`"alo"` vs `"other"` under `"na"`, `"${tif}:${r}"` under priority `{ p }`).
//! - Rejects `NormalTpsl` / `PositionTpsl` groupings (which link orders within a single action).
//! - Flushes immediately when a partition hits `max_batch_size` or when `flush_interval_ms` fires.
//! - Rejects expired static `expires_after <= now` before dispatch.
//! - Unwraps partial-failure `ApiRequest` responses so each caller receives its own [`OrderStatus`].
//! - Supports pre-dispatch cancellation (frees capacity immediately), post-dispatch cancellation
//!   (retains capacity until batch settlement), `pending()`, `flush()`, and `close(drain)`.

use crate::api::exchange::client::{execute_l1_action_raw, ExchangeConfig};
use crate::api::exchange::types::{
    builder_fee_to_value, canonicalize_builder_fee, canonicalize_order_wire, grouping_to_value,
    order_wire_to_value, validate_grouping, BuilderFee, ExchangeRequestOptions, OrderGrouping,
    OrderStatus, OrderType, OrderWire, Tif,
};
use crate::errors::{HyperliquidError, Result};
use crate::transport::runtime::{Runtime, SystemRuntime};
use crate::types::normalize_address;
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use serde_json::{Map, Value};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio::task::AbortHandle;
use tokio_util::sync::CancellationToken;

/// Queue limits and scheduling options for [`OrderBatcher`].
#[derive(Clone)]
pub struct OrderBatcherOptions {
    /// Maximum queued plus in-flight orders. Default: `1000`.
    pub max_queue_size: usize,
    /// Maximum orders per batched Exchange request. Default: `100`.
    pub max_batch_size: usize,
    /// Delay in milliseconds before automatically flushing queued orders. Default: `1`.
    pub flush_interval_ms: u64,
    /// Clock runtime used for pre-dispatch `expires_after` checks. Default: [`SystemRuntime`].
    pub runtime: Arc<dyn Runtime>,
}

impl Default for OrderBatcherOptions {
    fn default() -> Self {
        Self {
            max_queue_size: 1_000,
            max_batch_size: 100,
            flush_interval_ms: 1,
            runtime: SystemRuntime::shared(),
        }
    }
}

/// Per-order options for [`OrderBatcher::enqueue`].
///
/// Grouping, builder, vault address, and `expires_after` must match for orders to share a batch.
/// `NormalTpsl` and `PositionTpsl` groupings are rejected; use `ExchangeClient::order` directly.
#[derive(Debug, Clone, Default)]
pub struct EnqueueOrderOptions {
    pub builder: Option<BuilderFee>,
    pub grouping: Option<OrderGrouping>,
    pub vault_address: Option<String>,
    pub expires_after: Option<u64>,
    pub cancel: Option<CancellationToken>,
}

/// Future returned by [`OrderBatcher::enqueue`].
///
/// The order is validated, counted in [`OrderBatcher::pending`], and enqueued eagerly when
/// `enqueue` is called — before this future is polled.
pub struct PendingOrder {
    state: PendingOrderState,
}

enum PendingOrderState {
    Ready(Option<Result<OrderStatus>>),
    Waiting(oneshot::Receiver<Result<OrderStatus>>),
}

impl PendingOrder {
    #[inline]
    fn ready(res: Result<OrderStatus>) -> Self {
        Self {
            state: PendingOrderState::Ready(Some(res)),
        }
    }

    #[inline]
    fn waiting(rx: oneshot::Receiver<Result<OrderStatus>>) -> Self {
        Self {
            state: PendingOrderState::Waiting(rx),
        }
    }
}

impl Future for PendingOrder {
    type Output = Result<OrderStatus>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match &mut this.state {
            PendingOrderState::Ready(opt) => {
                Poll::Ready(opt.take().expect("PendingOrder polled after completion"))
            }
            PendingOrderState::Waiting(rx) => match Pin::new(rx).poll(cx) {
                Poll::Ready(Ok(res)) => Poll::Ready(res),
                Poll::Ready(Err(_)) => Poll::Ready(Err(HyperliquidError::general(
                    "Order batcher dropped before settling order",
                ))),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PartitionKey {
    grouping: OrderGrouping,
    builder_key: String,
    vault_address: Option<String>,
    expires_after: Option<u64>,
    order_class: String,
}

fn format_builder_key(builder: Option<&BuilderFee>) -> String {
    let Some(b) = builder else {
        return String::new();
    };
    let mut key = format!("{}:{}", b.b, b.f);
    if let Some(ref subs) = b.s {
        for sub in subs {
            key.push(',');
            key.push_str(&sub.b);
            key.push(':');
            key.push_str(&sub.s.to_string());
        }
    }
    key
}

fn order_class(order: &OrderWire, priority: bool) -> String {
    let tif = match &order.t {
        OrderType::Limit { tif } => tif.as_str(),
        OrderType::Trigger { .. } => "trigger",
    };
    if priority {
        format!("{tif}:{}", order.r)
    } else if matches!(order.t, OrderType::Limit { tif: Tif::Alo }) {
        "alo".to_owned()
    } else {
        "other".to_owned()
    }
}

struct EntryState {
    dispatched: bool,
    settled: bool,
    tx: Option<oneshot::Sender<Result<OrderStatus>>>,
    cancel_task: Option<AbortHandle>,
}

struct Entry {
    id: u64,
    key: PartitionKey,
    order: OrderWire,
    grouping: OrderGrouping,
    builder: Option<BuilderFee>,
    vault_address: Option<String>,
    expires_after: Option<u64>,
    state: Mutex<EntryState>,
}

struct BatcherState {
    next_id: u64,
    next_batch_id: u64,
    closed: bool,
    active: FxHashMap<u64, Arc<Entry>>,
    queue: Vec<Arc<Entry>>,
    queued_by_key: FxHashMap<PartitionKey, usize>,
    timer_abort: Option<AbortHandle>,
    in_flight: FxHashMap<u64, watch::Receiver<bool>>,
}

struct OrderBatcherInner {
    config: ExchangeConfig,
    runtime: Arc<dyn Runtime>,
    max_queue: usize,
    max_batch: usize,
    interval_ms: u64,
    close_abort: CancellationToken,
    state: Mutex<BatcherState>,
}

/// Bounded microbatcher that groups independent raw-asset orders into bulk `order` requests.
#[derive(Clone)]
pub struct OrderBatcher {
    inner: Arc<OrderBatcherInner>,
}

impl OrderBatcher {
    /// Construct a new [`OrderBatcher`], validating queue limits and exchange config.
    pub fn new(config: ExchangeConfig, options: OrderBatcherOptions) -> Result<Self> {
        if options.max_queue_size < 1
            || options.max_batch_size < 1
            || options.flush_interval_ms > 2_147_483_647
        {
            return Err(HyperliquidError::validation(
                "Batch limits must be positive integers and flush_interval_ms a finite timer delay (<= 2147483647)",
            ));
        }
        config.signer.validate()?;
        config.dispatch_policy.validate()?;

        Ok(Self {
            inner: Arc::new(OrderBatcherInner {
                config,
                runtime: options.runtime,
                max_queue: options.max_queue_size,
                max_batch: options.max_batch_size,
                interval_ms: options.flush_interval_ms,
                close_abort: CancellationToken::new(),
                state: Mutex::new(BatcherState {
                    next_id: 1,
                    next_batch_id: 1,
                    closed: false,
                    active: FxHashMap::default(),
                    queue: Vec::new(),
                    queued_by_key: FxHashMap::default(),
                    timer_abort: None,
                    in_flight: FxHashMap::default(),
                }),
            }),
        })
    }

    /// Number of outstanding queued and dispatched orders (including post-dispatch cancelled
    /// callers whose batch has not yet settled).
    #[inline]
    pub fn pending(&self) -> usize {
        self.inner.state.lock().active.len()
    }

    /// Validate and enqueue one raw-asset order.
    ///
    /// - Pre-dispatch cancellation removes the order from the queue and frees capacity immediately.
    /// - Post-dispatch cancellation rejects only this caller's future while retaining capacity
    ///   until the batch settles.
    pub fn enqueue(&self, order: OrderWire, options: EnqueueOrderOptions) -> PendingOrder {
        if options.cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return PendingOrder::ready(Err(HyperliquidError::transport("Request aborted")));
        }

        // Validate grouping, order, builder, and vault address eagerly before locking.
        let grouping = options.grouping.unwrap_or(OrderGrouping::Na);
        if matches!(
            grouping,
            OrderGrouping::NormalTpsl | OrderGrouping::PositionTpsl
        ) {
            return PendingOrder::ready(Err(HyperliquidError::general(
                "TP/SL groupings link orders within one action; use exchange.order with the full group",
            )));
        }
        if let Err(e) = validate_grouping(grouping, false) {
            return PendingOrder::ready(Err(e));
        }
        let canon_order = match canonicalize_order_wire(&order, false) {
            Ok(o) => o,
            Err(e) => return PendingOrder::ready(Err(e)),
        };
        let canon_builder = match &options.builder {
            Some(b) => match canonicalize_builder_fee(b, false) {
                Ok(cb) => Some(cb),
                Err(e) => return PendingOrder::ready(Err(e)),
            },
            None => None,
        };
        let vault_raw = options
            .vault_address
            .as_deref()
            .or(self.inner.config.default_vault_address.as_deref());
        let vault_address = match vault_raw {
            Some(v) => match normalize_address(v) {
                Ok(addr) => Some(addr),
                Err(e) => return PendingOrder::ready(Err(e)),
            },
            None => None,
        };
        let expires_after = options
            .expires_after
            .or(self.inner.config.default_expires_after);

        let cls = order_class(
            &canon_order,
            matches!(grouping, OrderGrouping::Priority { .. }),
        );
        let key = PartitionKey {
            grouping,
            builder_key: format_builder_key(canon_builder.as_ref()),
            vault_address: vault_address.clone(),
            expires_after,
            order_class: cls,
        };

        let (tx, rx) = oneshot::channel();
        let entry;
        let batches_to_spawn;
        let need_timer;

        {
            let mut state = self.inner.state.lock();
            if state.closed {
                return PendingOrder::ready(Err(HyperliquidError::general(
                    "Order batcher is closed",
                )));
            }
            if state.active.len() >= self.inner.max_queue {
                return PendingOrder::ready(Err(HyperliquidError::general(
                    "Order batcher queue is full",
                )));
            }

            let id = state.next_id;
            state.next_id += 1;

            entry = Arc::new(Entry {
                id,
                key: key.clone(),
                order: canon_order,
                grouping,
                builder: canon_builder,
                vault_address,
                expires_after,
                state: Mutex::new(EntryState {
                    dispatched: false,
                    settled: false,
                    tx: Some(tx),
                    cancel_task: None,
                }),
            });

            state.active.insert(id, entry.clone());
            state.queue.push(entry.clone());
            let queued = {
                let count = state.queued_by_key.entry(key).or_insert(0);
                *count += 1;
                *count
            };

            if queued >= self.inner.max_batch {
                batches_to_spawn = self.inner.take_dispatch_batches_locked(&mut state);
                need_timer = false;
            } else {
                batches_to_spawn = Vec::new();
                need_timer = state.timer_abort.is_none() && !state.queue.is_empty();
                if need_timer {
                    let inner_timer = self.inner.clone();
                    let delay_ms = self.inner.interval_ms;
                    let handle = tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        inner_timer.on_timer_fired();
                    });
                    state.timer_abort = Some(handle.abort_handle());
                }
            }
        }

        let _ = need_timer;

        // Spawn cancellation watcher if caller provided a CancellationToken.
        if let Some(cancel) = options.cancel {
            let inner_cancel = self.inner.clone();
            let entry_cancel = entry.clone();
            let handle = tokio::spawn(async move {
                cancel.cancelled().await;
                inner_cancel.handle_entry_cancel(&entry_cancel);
            });
            let mut es = entry.state.lock();
            if es.settled {
                handle.abort();
            } else {
                es.cancel_task = Some(handle.abort_handle());
            }
        }

        for (batch_id, batch_entries, done_tx) in batches_to_spawn {
            self.inner.spawn_batch(batch_id, batch_entries, done_tx);
        }

        PendingOrder::waiting(rx)
    }

    /// Immediately dispatch all queued orders and wait for all currently in-flight batches to settle.
    pub async fn flush(&self) {
        let (batches, mut watchers) = {
            let mut state = self.inner.state.lock();
            let batches = self.inner.take_dispatch_batches_locked(&mut state);
            let watchers: Vec<watch::Receiver<bool>> = state.in_flight.values().cloned().collect();
            (batches, watchers)
        };

        for (batch_id, batch_entries, done_tx) in batches {
            self.inner.spawn_batch(batch_id, batch_entries, done_tx);
        }

        for rx in &mut watchers {
            let _ = rx.wait_for(|&done| done).await;
        }
    }

    /// Stop accepting new orders.
    ///
    /// - `drain = true`: dispatches remaining queued orders and waits for all batches to finish.
    /// - `drain = false`: aborts waiting callers immediately (without implying server-side cancel)
    ///   and clears pending state.
    pub async fn close(&self, drain: bool) {
        if !drain {
            let entries_to_fail: Vec<Arc<Entry>> = {
                let mut state = self.inner.state.lock();
                state.closed = true;
                if let Some(h) = state.timer_abort.take() {
                    h.abort();
                }
                state.queue.clear();
                state.queued_by_key.clear();
                state.active.drain().map(|(_, e)| e).collect()
            };
            self.inner.close_abort.cancel();
            for entry in entries_to_fail {
                settle_entry_result(
                    &entry,
                    Err(HyperliquidError::general(
                        "Order batcher closed; dispatched orders may already be accepted",
                    )),
                );
            }
            return;
        }

        {
            let mut state = self.inner.state.lock();
            state.closed = true;
            if let Some(h) = state.timer_abort.take() {
                h.abort();
            }
        }
        self.flush().await;
    }
}

/// Construct an [`OrderBatcher`] without altering [`crate::api::exchange::ExchangeClient::order`].
pub fn create_order_batcher(
    config: ExchangeConfig,
    options: OrderBatcherOptions,
) -> Result<OrderBatcher> {
    OrderBatcher::new(config, options)
}

impl OrderBatcherInner {
    fn on_timer_fired(self: &Arc<Self>) {
        let batches = {
            let mut state = self.state.lock();
            state.timer_abort = None;
            self.take_dispatch_batches_locked(&mut state)
        };
        for (batch_id, batch_entries, done_tx) in batches {
            self.spawn_batch(batch_id, batch_entries, done_tx);
        }
    }

    fn take_dispatch_batches_locked(
        &self,
        state: &mut BatcherState,
    ) -> Vec<(u64, Vec<Arc<Entry>>, watch::Sender<bool>)> {
        if let Some(h) = state.timer_abort.take() {
            h.abort();
        }
        if state.queue.is_empty() {
            return Vec::new();
        }
        state.queued_by_key.clear();
        let queued = std::mem::take(&mut state.queue);

        let mut finished_groups: Vec<Vec<Arc<Entry>>> = Vec::new();
        let mut active_groups: FxHashMap<PartitionKey, Vec<Arc<Entry>>> = FxHashMap::default();
        let mut group_order: Vec<PartitionKey> = Vec::new();

        for entry in queued {
            if let Some(group) = active_groups.get_mut(&entry.key) {
                if group.len() == self.max_batch {
                    let full = std::mem::replace(group, Vec::with_capacity(self.max_batch.min(16)));
                    finished_groups.push(full);
                }
                group.push(entry);
            } else {
                group_order.push(entry.key.clone());
                let mut g = Vec::with_capacity(self.max_batch.min(16));
                g.push(entry.clone());
                active_groups.insert(entry.key.clone(), g);
            }
        }

        for key in group_order {
            if let Some(group) = active_groups.remove(&key) {
                if !group.is_empty() {
                    finished_groups.push(group);
                }
            }
        }

        let mut out = Vec::with_capacity(finished_groups.len());
        for group in finished_groups {
            for entry in &group {
                entry.state.lock().dispatched = true;
            }
            let batch_id = state.next_batch_id;
            state.next_batch_id += 1;
            let (done_tx, done_rx) = watch::channel(false);
            state.in_flight.insert(batch_id, done_rx);
            out.push((batch_id, group, done_tx));
        }
        out
    }

    fn handle_entry_cancel(&self, entry: &Arc<Entry>) {
        let mut state = self.state.lock();
        let mut es = entry.state.lock();
        if es.settled {
            return;
        }
        if es.dispatched {
            // Post-dispatch cancel: reject caller immediately, retain capacity in `state.active`
            // until the batch response settles!
            es.settled = true;
            if let Some(h) = es.cancel_task.take() {
                h.abort();
            }
            if let Some(tx) = es.tx.take() {
                let _ = tx.send(Err(HyperliquidError::transport("Request aborted")));
            }
        } else {
            // Pre-dispatch cancel: remove from queue & free capacity immediately!
            if let Some(pos) = state.queue.iter().position(|e| e.id == entry.id) {
                state.queue.remove(pos);
                if let Some(count) = state.queued_by_key.get_mut(&entry.key) {
                    if *count <= 1 {
                        state.queued_by_key.remove(&entry.key);
                    } else {
                        *count -= 1;
                    }
                }
            }
            state.active.remove(&entry.id);
            if state.queue.is_empty() {
                if let Some(h) = state.timer_abort.take() {
                    h.abort();
                }
            }
            es.settled = true;
            if let Some(h) = es.cancel_task.take() {
                h.abort();
            }
            if let Some(tx) = es.tx.take() {
                let _ = tx.send(Err(HyperliquidError::transport("Request aborted")));
            }
        }
    }

    fn spawn_batch(
        self: &Arc<Self>,
        batch_id: u64,
        entries: Vec<Arc<Entry>>,
        done_tx: watch::Sender<bool>,
    ) {
        let inner = self.clone();
        tokio::spawn(async move {
            inner.send_batch(batch_id, entries, done_tx).await;
        });
    }

    async fn send_batch(
        &self,
        batch_id: u64,
        entries: Vec<Arc<Entry>>,
        done_tx: watch::Sender<bool>,
    ) {
        let outcome = self.execute_batch_request(&entries).await;

        // Release capacity for all entries in this batch and remove batch from `in_flight`.
        {
            let mut state = self.state.lock();
            for entry in &entries {
                state.active.remove(&entry.id);
            }
            state.in_flight.remove(&batch_id);
        }

        match outcome {
            Ok(statuses) => {
                for (entry, status) in entries.into_iter().zip(statuses) {
                    settle_entry_result(&entry, Ok(status));
                }
            }
            Err(err) => {
                for entry in entries {
                    settle_entry_result(&entry, Err(clone_error(&err)));
                }
            }
        }

        let _ = done_tx.send(true);
    }

    async fn execute_batch_request(&self, entries: &[Arc<Entry>]) -> Result<Vec<OrderStatus>> {
        let first = &entries[0];
        if let Some(exp) = first.expires_after {
            if (exp as i128) <= (self.runtime.now_ms() as i128) {
                return Err(HyperliquidError::general(
                    "Queued order expired before dispatch",
                ));
            }
        }

        let orders_json: Vec<Value> = entries
            .iter()
            .map(|e| order_wire_to_value(&e.order))
            .collect();
        let mut action_map = Map::with_capacity(if first.builder.is_some() { 4 } else { 3 });
        action_map.insert("type".to_owned(), Value::String("order".to_owned()));
        action_map.insert("orders".to_owned(), Value::Array(orders_json));
        action_map.insert("grouping".to_owned(), grouping_to_value(first.grouping));
        if let Some(ref b) = first.builder {
            action_map.insert("builder".to_owned(), builder_fee_to_value(b));
        }
        let batch_action = Value::Object(action_map);

        let opts = ExchangeRequestOptions {
            vault_address: first.vault_address.clone(),
            expires_after: first.expires_after,
            cancel: Some(self.close_abort.clone()),
            // Every order, grouping, builder, and vault was validated at enqueue.
            // Protocol timestamp checks still run inside `execute_l1_core`.
            skip_validation: true,
        };

        let raw_response =
            match execute_l1_action_raw(&self.config, batch_action, None, None, None, &opts).await {
                Ok(v) => v,
                // ApiRequestError retains the full raw response, including successful sibling items!
                Err(HyperliquidError::ApiRequest { response, .. }) => response,
                Err(other) => return Err(other),
            };

        extract_batch_order_statuses(&raw_response, entries.len()).ok_or_else(|| {
            HyperliquidError::ApiRequest {
                message: "Order batch rejected or response cardinality mismatch".to_owned(),
                response: raw_response,
            }
        })
    }
}

fn extract_batch_order_statuses(response: &Value, expected_len: usize) -> Option<Vec<OrderStatus>> {
    let obj = response.as_object()?;
    if obj.get("status").and_then(Value::as_str) != Some("ok") {
        return None;
    }
    let resp = obj.get("response")?.as_object()?;
    if resp.get("type").and_then(Value::as_str) != Some("order") {
        return None;
    }
    let statuses_arr = resp
        .get("data")?
        .as_object()?
        .get("statuses")?
        .as_array()?;
    if statuses_arr.len() != expected_len {
        return None;
    }
    let mut parsed = Vec::with_capacity(expected_len);
    for item in statuses_arr {
        let status: OrderStatus = serde_json::from_value(item.clone()).ok()?;
        parsed.push(status);
    }
    Some(parsed)
}

fn settle_entry_result(entry: &Entry, res: Result<OrderStatus>) {
    let mut es = entry.state.lock();
    if es.settled {
        return;
    }
    es.settled = true;
    if let Some(h) = es.cancel_task.take() {
        h.abort();
    }
    if let Some(tx) = es.tx.take() {
        let _ = tx.send(res);
    }
}

fn clone_error(err: &HyperliquidError) -> HyperliquidError {
    match err {
        HyperliquidError::General(m) => HyperliquidError::General(m.clone()),
        HyperliquidError::Validation(m) => HyperliquidError::Validation(m.clone()),
        HyperliquidError::Wallet(m) => HyperliquidError::Wallet(m.clone()),
        HyperliquidError::Canonicalize(m) => HyperliquidError::Canonicalize(m.clone()),
        HyperliquidError::Format(m) => HyperliquidError::Format(m.clone()),
        HyperliquidError::ApiRequest { message, response } => HyperliquidError::ApiRequest {
            message: message.clone(),
            response: response.clone(),
        },
        HyperliquidError::Transport(m) => HyperliquidError::Transport(m.clone()),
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
        HyperliquidError::Json(e) => HyperliquidError::General(format!("json error: {e}")),
        HyperliquidError::Io(e) => HyperliquidError::General(format!("io error: {e}")),
    }
}
