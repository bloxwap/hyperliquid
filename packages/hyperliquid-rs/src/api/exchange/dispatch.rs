//! Per-`(signer_address, is_testnet)` concurrent dispatch coordinator supporting:
//! - [`DispatchPolicy::Ordered`] (default): concurrent signing outside the lock with strictly
//!   ordered wire dispatch without waiting for network responses, plus a zero-allocation fast
//!   path when uncontended.
//! - [`DispatchPolicy::Bounded`]: models HyperCore's 100-highest-nonces window (`max_overtakes <= 99`,
//!   `max_pending >= 1`), tracking cumulative overtakes until responses settle and rejecting mixed
//!   policies or detached calls on an active bounded lane.

use crate::api::exchange::types::DispatchPolicy;
use crate::errors::{HyperliquidError, Result};
use crate::signing::{assert_nonce_window, NonceManager};
use crate::transport::runtime::Runtime;
use dashmap::DashMap;
use parking_lot::Mutex;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::Poll;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// Process-wide coordinator table keyed by `"${leader_address}:${is_testnet}"`.
fn lanes() -> &'static DashMap<String, Arc<Mutex<KeyLane>>> {
    static LANES: OnceLock<DashMap<String, Arc<Mutex<KeyLane>>>> = OnceLock::new();
    LANES.get_or_init(DashMap::new)
}

#[derive(Default)]
struct KeyLane {
    ordered: OrderedLane,
    bounded: Option<BoundedLane>,
}

impl KeyLane {
    #[inline]
    fn is_idle(&self) -> bool {
        self.ordered.is_idle() && self.bounded.is_none()
    }
}

#[derive(Default)]
struct OrderedLane {
    next_ticket: u64,
    next_to_dispatch: u64,
    in_flight: usize,
    skipped: BTreeSet<u64>,
    waiters: BTreeMap<u64, oneshot::Sender<()>>,
}

impl OrderedLane {
    #[inline]
    fn is_idle(&self) -> bool {
        self.in_flight == 0 && self.skipped.is_empty() && self.waiters.is_empty()
    }
}

struct BoundedSlot {
    credit: usize,
    waiter: Option<oneshot::Sender<()>>,
}

struct BoundedLane {
    max_overtakes: usize,
    max_pending: usize,
    size: usize,
    latest_nonce: Option<u64>,
    slots: BTreeMap<u64, BoundedSlot>,
}

impl BoundedLane {
    fn new(max_overtakes: usize, max_pending: usize) -> Self {
        Self {
            max_overtakes,
            max_pending,
            size: 0,
            latest_nonce: None,
            slots: BTreeMap::new(),
        }
    }

    /// True if `nonce` may be dispatched now: no earlier slot is already waiting (FIFO among
    /// ready slots) and no older active slot has exhausted its overtake budget (`credit == 0`).
    fn can_admit(&self, nonce: u64) -> bool {
        for (_, older) in self.slots.range(..nonce) {
            if older.waiter.is_some() || older.credit == 0 {
                return false;
            }
        }
        true
    }

    /// Charge every older active slot for `nonce` overtaking it (for `max_overtakes > 0`).
    fn charge_overtake(&mut self, nonce: u64) {
        if self.max_overtakes > 0 {
            for (_, older) in self.slots.range_mut(..nonce) {
                older.credit = older.credit.saturating_sub(1);
            }
        }
    }

    /// Wake the earliest unblocked waiting slot(s).
    ///
    /// For `max_overtakes == 0`, admits at most one ready slot at a time (leaving it in `slots`
    /// until its wire dispatch initiates in [`BoundedGuard::on_dispatched`]).
    fn drain(&mut self) -> Vec<oneshot::Sender<()>> {
        let mut to_wake = Vec::new();
        loop {
            let next_ready = self
                .slots
                .iter()
                .find(|(_, s)| s.waiter.is_some())
                .map(|(&n, _)| n);
            let Some(nonce) = next_ready else {
                break;
            };
            // Check whether any older slot has exhausted its overtake budget.
            let blocked = self.slots.range(..nonce).any(|(_, older)| older.credit == 0);
            if blocked {
                break;
            }
            let tx = self
                .slots
                .get_mut(&nonce)
                .and_then(|s| s.waiter.take())
                .expect("waiter existed");
            if self.max_overtakes == 0 {
                // Keep this slot as the head constraint until `on_dispatched` runs; only wake
                // this single waiter now.
                to_wake.push(tx);
                break;
            }
            self.charge_overtake(nonce);
            to_wake.push(tx);
        }
        to_wake
    }
}

/// Build the canonical signer-network lane key `"${address}:${is_testnet}"`.
#[inline]
pub fn make_signing_key(leader_address: &str, is_testnet: bool) -> String {
    format!("{leader_address}:{is_testnet}")
}

#[inline]
fn get_or_create_lane(key: &str) -> Arc<Mutex<KeyLane>> {
    let map = lanes();
    if let Some(existing) = map.get(key) {
        return existing.clone();
    }
    map.entry(key.to_owned())
        .or_insert_with(|| Arc::new(Mutex::new(KeyLane::default())))
        .clone()
}

/// Drop an idle lane entry without racing concurrent acquisitions.
#[inline]
fn cleanup_if_idle(key: &str) {
    lanes().remove_if(key, |_, arc| {
        Arc::strong_count(arc) == 1 && arc.lock().is_idle()
    });
}

/// Returns `true` if a detached operation needs a signer-specific bounded-lane check.
#[inline]
pub fn needs_detached_check(policy: DispatchPolicy) -> bool {
    policy.is_bounded() || !lanes().is_empty()
}

/// Reject detached signing (`sign`, `prepare_request`, `submit`, `submit_prepared`) when bounded
/// dispatch policy is configured or a bounded lane is currently active for `key`.
pub fn assert_detached_allowed(key: &str, policy: DispatchPolicy) -> Result<()> {
    if policy.is_bounded() {
        return Err(HyperliquidError::general(
            "Bounded dispatch supports managed execute calls only; detached signing/prepared submission is unavailable",
        ));
    }
    if let Some(arc) = lanes().get(key) {
        if arc.lock().bounded.is_some() {
            return Err(HyperliquidError::general(
                "Bounded dispatch supports managed execute calls only; detached signing/prepared submission is unavailable",
            ));
        }
    }
    Ok(())
}

/// Reservation returned after policy verification and monotonic nonce allocation.
pub(crate) enum DispatchReservation {
    /// Detached signing (`prepare_only = true`); holds no active lane slot.
    Detached,
    /// Ordered dispatch ticket; releases on wire dispatch initiation or Drop.
    Ordered(OrderedGuard),
    /// Bounded dispatch slot; remains occupied until the transport response settles or Drop.
    Bounded(BoundedGuard),
}

impl DispatchReservation {
    /// Returns `true` if this reservation had no active predecessor and runs on the zero-hop path.
    #[inline]
    pub(crate) fn is_zero_hop(&self) -> bool {
        matches!(self, Self::Ordered(g) if !g.had_predecessor)
    }

    /// Wait until this reservation is allowed to hand its signed request to the transport.
    /// Returns `Ok(true)` if the caller actually waited (requiring a dispatch-time timestamp
    /// re-check) or `Ok(false)` if admitted immediately without suspending.
    pub(crate) async fn wait_turn(&mut self, cancel: Option<&CancellationToken>) -> Result<bool> {
        match self {
            Self::Detached => Ok(false),
            Self::Ordered(g) => g.wait_turn(cancel).await,
            Self::Bounded(g) => g.wait_turn(cancel).await,
        }
    }

    /// Notify the coordinator immediately after the transport request future has executed its
    /// first poll (wire dispatch initiated).
    ///
    /// - Ordered mode: advances the dispatch gate so the next nonce can dispatch concurrently
    ///   while this request awaits its network response.
    /// - Bounded mode with `max_overtakes == 0`: removes the constraint so the next nonce can
    ///   dispatch while still holding `lane.size` until `release()`.
    /// - Bounded mode with `max_overtakes > 0`: keeps the constraint active until `release()`.
    #[inline]
    pub(crate) fn on_dispatched(&mut self) {
        match self {
            Self::Detached => {}
            Self::Ordered(g) => g.complete_dispatch(),
            Self::Bounded(g) => g.on_dispatched(),
        }
    }

    /// Release any remaining slot after the response has settled (idempotent; also invoked on Drop).
    #[inline]
    pub(crate) fn release(&mut self) {
        match self {
            Self::Detached => {}
            Self::Ordered(g) => g.complete_dispatch(),
            Self::Bounded(g) => g.release(),
        }
    }
}

/// Atomically check dispatch policy compatibility, allocate a monotonic nonce (or validate a
/// fixed `noop` nonce), verify `assert_nonce_window`, and claim the dispatch reservation.
///
/// Rejected calls consume NO nonce and claim NO slot.
pub(crate) fn reserve_dispatch(
    key: &str,
    policy: DispatchPolicy,
    prepare_only: bool,
    fixed_nonce: Option<u64>,
    nonce_manager: &NonceManager,
    runtime: &dyn Runtime,
) -> Result<(u64, DispatchReservation)> {
    policy.validate()?;

    let key_lane = get_or_create_lane(key);
    let result = {
        let mut lane = key_lane.lock();

        // 1. Policy & mixing checks BEFORE nonce allocation so rejections consume no nonce.
        if prepare_only {
            if policy.is_bounded() || lane.bounded.is_some() {
                return Err(HyperliquidError::general(
                    "Bounded dispatch supports managed execute calls only; detached signing/prepared submission is unavailable",
                ));
            }
        } else {
            match policy {
                DispatchPolicy::Bounded {
                    max_overtakes,
                    max_pending,
                } => {
                    if lane.ordered.in_flight > 0 {
                        return Err(HyperliquidError::general(
                            "Cannot mix ordered and bounded calls for an active signer/network",
                        ));
                    }
                    if let Some(ref bounded) = lane.bounded {
                        if bounded.max_overtakes != max_overtakes
                            || bounded.max_pending != max_pending
                        {
                            return Err(HyperliquidError::general(
                                "Active signer/network dispatch policy does not match this call",
                            ));
                        }
                        if bounded.size >= max_pending {
                            return Err(HyperliquidError::general(
                                "Bounded dispatch queue is full",
                            ));
                        }
                    }
                }
                DispatchPolicy::Ordered => {
                    if lane.bounded.is_some() {
                        return Err(HyperliquidError::general(
                            "All active calls for this signer/network must use the same bounded dispatch policy",
                        ));
                    }
                }
            }
        }

        // 2. Nonce allocation & protocol window check.
        let now_ms = runtime.now_ms();
        let nonce = match fixed_nonce {
            Some(n) => n,
            None => nonce_manager.get_nonce(key),
        };
        assert_nonce_window(nonce, now_ms)?;

        // 3. Slot reservation.
        if prepare_only {
            Ok((nonce, DispatchReservation::Detached))
        } else {
            match policy {
                DispatchPolicy::Ordered => {
                    let ticket = lane.ordered.next_ticket;
                    lane.ordered.next_ticket += 1;
                    lane.ordered.in_flight += 1;
                    let had_predecessor = ticket != lane.ordered.next_to_dispatch;
                    Ok((
                        nonce,
                        DispatchReservation::Ordered(OrderedGuard {
                            key: key.to_owned(),
                            lane: Some(key_lane.clone()),
                            ticket,
                            completed: false,
                            had_predecessor,
                        }),
                    ))
                }
                DispatchPolicy::Bounded {
                    max_overtakes,
                    max_pending,
                } => {
                    let bounded = lane
                        .bounded
                        .get_or_insert_with(|| BoundedLane::new(max_overtakes, max_pending));
                    if bounded.latest_nonce.is_some_and(|last| nonce <= last) {
                        if bounded.size == 0 {
                            lane.bounded = None;
                        }
                        return Err(HyperliquidError::general(
                            "Bounded dispatch requires strictly increasing unique nonces",
                        ));
                    }
                    bounded.latest_nonce = Some(nonce);
                    bounded.slots.insert(
                        nonce,
                        BoundedSlot {
                            credit: max_overtakes,
                            waiter: None,
                        },
                    );
                    bounded.size += 1;
                    Ok((
                        nonce,
                        DispatchReservation::Bounded(BoundedGuard {
                            key: key.to_owned(),
                            lane: Some(key_lane.clone()),
                            nonce,
                            dispatched_zero_overtake: false,
                            released: false,
                        }),
                    ))
                }
            }
        }
    };

    if result.is_err() || prepare_only {
        drop(key_lane);
        cleanup_if_idle(key);
    }

    result
}

pub(crate) struct OrderedGuard {
    key: String,
    lane: Option<Arc<Mutex<KeyLane>>>,
    ticket: u64,
    completed: bool,
    had_predecessor: bool,
}

impl OrderedGuard {
    async fn wait_turn(&mut self, cancel: Option<&CancellationToken>) -> Result<bool> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(HyperliquidError::transport("Request aborted"));
        }

        let rx = {
            let arc = self.lane.as_ref().expect("ordered lane present");
            let mut lane = arc.lock();
            if lane.ordered.next_to_dispatch == self.ticket {
                return Ok(false);
            }
            let (tx, rx) = oneshot::channel();
            lane.ordered.waiters.insert(self.ticket, tx);
            rx
        };

        if let Some(tok) = cancel {
            tokio::select! {
                res = rx => {
                    res.map_err(|_| HyperliquidError::transport("Dispatch gate closed"))?;
                    Ok(true)
                }
                _ = tok.cancelled() => {
                    Err(HyperliquidError::transport("Request aborted"))
                }
            }
        } else {
            rx.await
                .map_err(|_| HyperliquidError::transport("Dispatch gate closed"))?;
            Ok(true)
        }
    }

    fn complete_dispatch(&mut self) {
        if self.completed {
            return;
        }
        self.completed = true;
        let Some(arc) = self.lane.take() else {
            return;
        };

        let next_waiter = {
            let mut lane = arc.lock();
            let ord = &mut lane.ordered;
            ord.waiters.remove(&self.ticket);
            ord.in_flight = ord.in_flight.saturating_sub(1);

            if self.ticket == ord.next_to_dispatch {
                ord.next_to_dispatch += 1;
                while ord.skipped.remove(&ord.next_to_dispatch) {
                    ord.next_to_dispatch += 1;
                }
                ord.waiters.remove(&ord.next_to_dispatch)
            } else {
                ord.skipped.insert(self.ticket);
                None
            }
        };

        if let Some(tx) = next_waiter {
            let _ = tx.send(());
        }

        drop(arc);
        cleanup_if_idle(&self.key);
    }
}

impl Drop for OrderedGuard {
    fn drop(&mut self) {
        self.complete_dispatch();
    }
}

pub(crate) struct BoundedGuard {
    key: String,
    lane: Option<Arc<Mutex<KeyLane>>>,
    nonce: u64,
    dispatched_zero_overtake: bool,
    released: bool,
}

impl BoundedGuard {
    async fn wait_turn(&mut self, cancel: Option<&CancellationToken>) -> Result<bool> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(HyperliquidError::transport("Request aborted"));
        }

        let (rx_opt, to_wake) = {
            let arc = self.lane.as_ref().expect("bounded lane present");
            let mut lane = arc.lock();
            let bounded = lane.bounded.as_mut().expect("bounded lane active");
            if bounded.can_admit(self.nonce) {
                bounded.charge_overtake(self.nonce);
                let to_wake = if bounded.max_overtakes > 0 {
                    bounded.drain()
                } else {
                    Vec::new()
                };
                (None, to_wake)
            } else {
                let (tx, rx) = oneshot::channel();
                if let Some(slot) = bounded.slots.get_mut(&self.nonce) {
                    slot.waiter = Some(tx);
                }
                (Some(rx), Vec::new())
            }
        };

        for tx in to_wake {
            let _ = tx.send(());
        }

        let Some(rx) = rx_opt else {
            return Ok(false);
        };

        if let Some(tok) = cancel {
            tokio::select! {
                res = rx => {
                    res.map_err(|_| HyperliquidError::general("Dispatch reservation was released"))?;
                    Ok(true)
                }
                _ = tok.cancelled() => {
                    if let Some(ref arc) = self.lane {
                        let to_wake = {
                            let mut lane = arc.lock();
                            if let Some(ref mut bounded) = lane.bounded {
                                if let Some(slot) = bounded.slots.get_mut(&self.nonce) {
                                    slot.waiter = None;
                                }
                                bounded.drain()
                            } else {
                                Vec::new()
                            }
                        };
                        for tx in to_wake {
                            let _ = tx.send(());
                        }
                    }
                    Err(HyperliquidError::transport("Request aborted"))
                }
            }
        } else {
            rx.await
                .map_err(|_| HyperliquidError::general("Dispatch reservation was released"))?;
            Ok(true)
        }
    }

    fn on_dispatched(&mut self) {
        if self.released || self.dispatched_zero_overtake {
            return;
        }
        let Some(ref arc) = self.lane else {
            return;
        };
        let to_wake = {
            let mut lane = arc.lock();
            let Some(ref mut bounded) = lane.bounded else {
                return;
            };
            if bounded.max_overtakes == 0 {
                self.dispatched_zero_overtake = true;
                bounded.slots.remove(&self.nonce);
                bounded.drain()
            } else {
                Vec::new()
            }
        };
        for tx in to_wake {
            let _ = tx.send(());
        }
    }

    fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let Some(arc) = self.lane.take() else {
            return;
        };

        let to_wake = {
            let mut lane = arc.lock();
            if let Some(ref mut bounded) = lane.bounded {
                bounded.slots.remove(&self.nonce);
                bounded.size = bounded.size.saturating_sub(1);
                let to_wake = bounded.drain();
                if bounded.size == 0 {
                    lane.bounded = None;
                }
                to_wake
            } else {
                Vec::new()
            }
        };

        for tx in to_wake {
            let _ = tx.send(());
        }

        drop(arc);
        cleanup_if_idle(&self.key);
    }
}

impl Drop for BoundedGuard {
    fn drop(&mut self) {
        self.release();
    }
}

/// Drive `fut` through its very first poll (initiating the transport call synchronously up to its
/// first `.await`), invoke `on_initiated` immediately afterward to open the dispatch gate, and
/// then await the response to completion.
///
/// If `fut` completes on its first poll (e.g. fast-fail or synchronous in-memory mock), no extra
/// Tokio yield occurs.
pub(crate) async fn dispatch_initiated_future<T, F>(
    mut fut: Pin<Box<dyn Future<Output = T> + Send + '_>>,
    on_initiated: F,
) -> T
where
    F: FnOnce(),
{
    let mut polled = false;
    let immediate = std::future::poll_fn(|cx| {
        if !polled {
            polled = true;
            match fut.as_mut().poll(cx) {
                Poll::Ready(val) => Poll::Ready(Some(val)),
                Poll::Pending => Poll::Ready(None),
            }
        } else {
            Poll::Ready(None)
        }
    })
    .await;

    on_initiated();

    match immediate {
        Some(val) => val,
        None => fut.await,
    }
}
