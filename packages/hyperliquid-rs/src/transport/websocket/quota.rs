//! Per-IP WebSocket connection, subscription, unique-user, and outbound message budget.
//!
//! Mirrors `packages/hyperliquid/src/transport/websocket/_quota.ts`.

use crate::errors::{HyperliquidError, Result};
use crate::transport::rate_limiter::TokenBucketRateLimiter;
use crate::transport::runtime::{Runtime, SystemRuntime};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::{oneshot, Notify};
use tokio_util::sync::CancellationToken;

/// Default maximum concurrent connecting/open/closing sockets per IP.
pub const DEFAULT_MAX_CONNECTIONS: usize = 10;
/// Default maximum new connection attempts per rolling 60-second window per IP.
pub const DEFAULT_MAX_CONNECTION_ATTEMPTS_PER_MINUTE: usize = 30;
/// Default maximum concurrent subscriptions per IP.
pub const DEFAULT_MAX_SUBSCRIPTIONS: usize = 1_000;
/// Default maximum distinct users across user-specific subscriptions per IP.
/// (The server's error text says 15, while enforcing 14; erring at 14 prevents 10s timeouts.)
pub const DEFAULT_MAX_UNIQUE_USERS: usize = 14;
/// Default outbound WebSocket message budget per minute per IP across all connections.
pub const DEFAULT_MAX_MESSAGES_PER_MINUTE: f64 = 2_000.0;
/// Maximum simultaneous inflight `post` requests per IP across all connections.
pub const MAX_INFLIGHT_POSTS: usize = 100;

const ATTEMPT_WINDOW_MS: f64 = 60_000.0;

/// Why a subscription reservation was refused by [`WebSocketQuota`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuotaRefusal {
    Subscriptions,
    Users,
}

/// Configuration options for [`WebSocketQuota`].
#[derive(Clone)]
pub struct WebSocketQuotaOptions {
    /// Maximum connecting/open/closing sockets sharing this quota; `None` disables. Default: `Some(10)`.
    pub max_connections: Option<usize>,
    /// Maximum connection attempts per rolling 60,000 ms window; `None` disables. Default: `Some(30)`.
    pub max_connection_attempts_per_minute: Option<usize>,
    /// Maximum concurrent subscriptions; `None` disables. Default: `Some(1000)`.
    pub max_subscriptions: Option<usize>,
    /// Maximum unique tracked users across subscriptions; `None` disables. Default: `Some(14)`.
    pub max_unique_users: Option<usize>,
    /// Optional outbound message pacer `(capacity, refill_per_minute)`.
    /// Default: `None` (accounting-only for direct construction; [`WebSocketQuota::shared`]
    /// enables `Some((2000.0, 2000.0))`).
    pub rate_limit: Option<(f64, f64)>,
    /// Optional monotonic clock override.
    pub runtime: Option<Arc<dyn Runtime>>,
}

impl Default for WebSocketQuotaOptions {
    fn default() -> Self {
        Self {
            max_connections: Some(DEFAULT_MAX_CONNECTIONS),
            max_connection_attempts_per_minute: Some(DEFAULT_MAX_CONNECTION_ATTEMPTS_PER_MINUTE),
            max_subscriptions: Some(DEFAULT_MAX_SUBSCRIPTIONS),
            max_unique_users: Some(DEFAULT_MAX_UNIQUE_USERS),
            rate_limit: None,
            runtime: None,
        }
    }
}

struct ConnWaiter {
    id: u64,
    tx: oneshot::Sender<ConnectionLease>,
}

struct ConnState {
    connections: usize,
    attempts: VecDeque<f64>,
    waiters: VecDeque<ConnWaiter>,
    next_waiter_id: u64,
    driver_running: bool,
}

impl ConnState {
    fn new() -> Self {
        Self {
            connections: 0,
            attempts: VecDeque::new(),
            waiters: VecDeque::new(),
            next_waiter_id: 1,
            driver_running: false,
        }
    }

    #[inline]
    fn prune_attempts(&mut self, now: f64) {
        let cutoff = now - ATTEMPT_WINDOW_MS;
        while self.attempts.front().is_some_and(|&ts| ts <= cutoff) {
            self.attempts.pop_front();
        }
    }

    #[inline]
    fn can_connect(&self, max_connections: Option<usize>, max_attempts: Option<usize>) -> bool {
        max_connections.map_or(true, |m| self.connections < m)
            && max_attempts.map_or(true, |m| self.attempts.len() < m)
    }

    fn drain(&mut self, inner: &Arc<QuotaInner>, now: f64) {
        self.prune_attempts(now);
        while !self.waiters.is_empty()
            && self.can_connect(inner.max_connections, inner.max_attempts)
        {
            let Some(waiter) = self.waiters.pop_front() else {
                break;
            };
            let lease = ConnectionLease {
                inner: Some(Arc::clone(inner)),
            };
            match waiter.tx.send(lease) {
                Ok(()) => {
                    self.connections += 1;
                    if inner.max_attempts.is_some() {
                        self.attempts.push_back(now);
                    }
                }
                Err(mut rejected) => {
                    // Waiter dropped its receiver before we sent; defuse without re-locking.
                    rejected.inner = None;
                }
            }
        }
    }

    /// Milliseconds until the oldest attempt leaves the 60s window, if waiters are blocked
    /// purely by the rolling attempt rate limit (and not by `max_connections`).
    fn next_attempt_expiry_ms(&self, inner: &QuotaInner, now: f64) -> Option<u64> {
        if self.waiters.is_empty() {
            return None;
        }
        if inner.max_connections.is_some_and(|m| self.connections >= m) {
            return None;
        }
        let oldest = *self.attempts.front()?;
        let remaining = (oldest + ATTEMPT_WINDOW_MS - now).ceil();
        Some(if remaining <= 1.0 { 1 } else { remaining as u64 })
    }
}

struct SubState {
    subscriptions: usize,
    users: FxHashMap<String, usize>,
}

struct QuotaInner {
    max_connections: Option<usize>,
    max_attempts: Option<usize>,
    max_subscriptions: Option<usize>,
    max_unique_users: Option<usize>,
    conn: Mutex<ConnState>,
    subs: Mutex<SubState>,
    limiter: Option<TokenBucketRateLimiter>,
    runtime: Arc<dyn Runtime>,
    rearm_notify: Notify,
}

impl QuotaInner {
    fn maybe_spawn_driver(self: &Arc<Self>, state: &mut ConnState, now: f64) -> bool {
        if !state.driver_running && state.next_attempt_expiry_ms(self, now).is_some() {
            state.driver_running = true;
            true
        } else {
            false
        }
    }
}

async fn run_connection_driver(weak: Weak<QuotaInner>) {
    loop {
        let Some(inner) = weak.upgrade() else {
            return;
        };
        let wait_ms = {
            let mut state = inner.conn.lock();
            let now = inner.runtime.monotonic_ms();
            state.drain(&inner, now);
            match state.next_attempt_expiry_ms(&inner, now) {
                Some(ms) => ms,
                None => {
                    state.driver_running = false;
                    return;
                }
            }
        };

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
            _ = inner.rearm_notify.notified() => {}
        }
    }
}

/// RAII lease representing one occupied WebSocket connection slot in [`WebSocketQuota`].
///
/// Automatically releases the connection slot and wakes queued FIFO waiters when dropped.
pub struct ConnectionLease {
    inner: Option<Arc<QuotaInner>>,
}

impl fmt::Debug for ConnectionLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionLease")
            .field("active", &self.inner.is_some())
            .finish()
    }
}

impl ConnectionLease {
    /// Releases the connection slot immediately (idempotent).
    pub fn release(&mut self) {
        if let Some(inner) = self.inner.take() {
            let spawn_driver = {
                let mut state = inner.conn.lock();
                state.connections = state.connections.saturating_sub(1);
                let now = inner.runtime.monotonic_ms();
                state.drain(&inner, now);
                inner.maybe_spawn_driver(&mut state, now)
            };
            if spawn_driver {
                tokio::spawn(run_connection_driver(Arc::downgrade(&inner)));
            } else {
                inner.rearm_notify.notify_one();
            }
        }
    }
}

impl Drop for ConnectionLease {
    fn drop(&mut self) {
        self.release();
    }
}

struct ConnWaiterGuard {
    inner: Arc<QuotaInner>,
    waiter_id: u64,
    active: bool,
}

impl ConnWaiterGuard {
    #[inline]
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for ConnWaiterGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let spawn_driver = {
            let mut state = self.inner.conn.lock();
            if let Some(pos) = state.waiters.iter().position(|w| w.id == self.waiter_id) {
                state.waiters.remove(pos);
            }
            let now = self.inner.runtime.monotonic_ms();
            state.drain(&self.inner, now);
            self.inner.maybe_spawn_driver(&mut state, now)
        };
        if spawn_driver {
            tokio::spawn(run_connection_driver(Arc::downgrade(&self.inner)));
        } else {
            self.inner.rearm_notify.notify_one();
        }
    }
}

/// Shared per-IP budget covering WebSocket connections, connection attempts/min,
/// subscriptions, unique tracked users, and outbound message pacing.
pub struct WebSocketQuota {
    inner: Arc<QuotaInner>,
}

impl fmt::Debug for WebSocketQuota {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebSocketQuota")
            .field("connections", &self.connections())
            .field("subscriptions", &self.subscriptions())
            .field("unique_users", &self.unique_users())
            .field("max_connections", &self.inner.max_connections)
            .field("max_attempts_per_minute", &self.inner.max_attempts)
            .field("max_subscriptions", &self.inner.max_subscriptions)
            .field("max_unique_users", &self.inner.max_unique_users)
            .finish()
    }
}

impl Default for WebSocketQuota {
    fn default() -> Self {
        Self::new(WebSocketQuotaOptions::default())
            .expect("default WebSocketQuotaOptions are valid")
    }
}

impl WebSocketQuota {
    /// Creates a new `WebSocketQuota` with the given options.
    pub fn new(options: WebSocketQuotaOptions) -> Result<Self> {
        if options.max_connections == Some(0) || options.max_connection_attempts_per_minute == Some(0) {
            return Err(HyperliquidError::validation(
                "Connection limits must be positive integers or None.",
            ));
        }
        let runtime = options.runtime.unwrap_or_else(SystemRuntime::shared);
        let limiter = match options.rate_limit {
            Some((capacity, refill_per_minute)) => Some(TokenBucketRateLimiter::new(
                capacity,
                refill_per_minute,
                Arc::clone(&runtime),
            )?),
            None => None,
        };
        Ok(Self {
            inner: Arc::new(QuotaInner {
                max_connections: options.max_connections,
                max_attempts: options.max_connection_attempts_per_minute,
                max_subscriptions: options.max_subscriptions,
                max_unique_users: options.max_unique_users,
                conn: Mutex::new(ConnState::new()),
                subs: Mutex::new(SubState {
                    subscriptions: 0,
                    users: FxHashMap::default(),
                }),
                limiter,
                runtime,
                rearm_notify: Notify::new(),
            }),
        })
    }

    /// Returns the process-wide shared quota singleton for mainnet (`false`) or testnet (`true`).
    ///
    /// Shared instances enable `2000/min` outbound message pacing by default.
    pub fn shared(is_testnet: bool) -> Arc<Self> {
        static MAINNET: OnceLock<Arc<WebSocketQuota>> = OnceLock::new();
        static TESTNET: OnceLock<Arc<WebSocketQuota>> = OnceLock::new();
        let cell = if is_testnet { &TESTNET } else { &MAINNET };
        Arc::clone(cell.get_or_init(|| {
            Arc::new(
                Self::new(WebSocketQuotaOptions {
                    rate_limit: Some((
                        DEFAULT_MAX_MESSAGES_PER_MINUTE,
                        DEFAULT_MAX_MESSAGES_PER_MINUTE,
                    )),
                    ..Default::default()
                })
                .expect("shared WebSocketQuota defaults are valid"),
            )
        }))
    }

    /// Reserves a connection slot and charges one rolling-minute attempt.
    ///
    /// Resolves immediately when a slot and attempt are available; otherwise queues in strict
    /// FIFO order and honors `cancel`. Dropping the returned [`ConnectionLease`] releases the slot.
    pub async fn acquire_connection(
        &self,
        cancel: Option<CancellationToken>,
    ) -> Result<ConnectionLease> {
        if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Err(HyperliquidError::ws_request(
                "Connection acquisition aborted",
                None,
            ));
        }

        let (waiter_id, rx, spawn_driver) = {
            let mut state = self.inner.conn.lock();
            let now = self.inner.runtime.monotonic_ms();
            state.prune_attempts(now);
            if state.waiters.is_empty()
                && state.can_connect(self.inner.max_connections, self.inner.max_attempts)
            {
                state.connections += 1;
                if self.inner.max_attempts.is_some() {
                    state.attempts.push_back(now);
                }
                return Ok(ConnectionLease {
                    inner: Some(Arc::clone(&self.inner)),
                });
            }

            let (tx, rx) = oneshot::channel();
            let id = state.next_waiter_id;
            state.next_waiter_id = state.next_waiter_id.wrapping_add(1).max(1);
            state.waiters.push_back(ConnWaiter { id, tx });
            let spawn = self.inner.maybe_spawn_driver(&mut state, now);
            (id, rx, spawn)
        };

        if spawn_driver {
            tokio::spawn(run_connection_driver(Arc::downgrade(&self.inner)));
        } else {
            self.inner.rearm_notify.notify_one();
        }

        let mut guard = ConnWaiterGuard {
            inner: Arc::clone(&self.inner),
            waiter_id,
            active: true,
        };

        let result = if let Some(tok) = cancel {
            tokio::select! {
                biased;
                _ = tok.cancelled() => Err(HyperliquidError::ws_request("Connection acquisition aborted", None)),
                res = rx => match res {
                    Ok(lease) => {
                        guard.disarm();
                        Ok(lease)
                    }
                    Err(_) => Err(HyperliquidError::ws_request("WebSocket quota closed", None)),
                }
            }
        } else {
            match rx.await {
                Ok(lease) => {
                    guard.disarm();
                    Ok(lease)
                }
                Err(_) => Err(HyperliquidError::ws_request("WebSocket quota closed", None)),
            }
        };

        result
    }

    /// Manually wakes connection waiters after a synthetic [`crate::transport::runtime::FakeRuntime`]
    /// clock advance in tests.
    pub fn poll_connections(&self) {
        let mut state = self.inner.conn.lock();
        let now = self.inner.runtime.monotonic_ms();
        state.drain(&self.inner, now);
        self.inner.rearm_notify.notify_one();
    }

    /// Reserves one subscription slot and (when `user` is `Some`) tracks the lowercased user refcount.
    pub fn reserve_subscription(&self, user: Option<&str>) -> std::result::Result<(), QuotaRefusal> {
        let user_lower: Option<Cow<'_, str>> = user.map(|u| {
            if u.bytes().any(|b| b.is_ascii_uppercase()) {
                Cow::Owned(u.to_ascii_lowercase())
            } else {
                Cow::Borrowed(u)
            }
        });

        let mut subs = self.inner.subs.lock();
        if self
            .inner
            .max_subscriptions
            .is_some_and(|max| subs.subscriptions >= max)
        {
            return Err(QuotaRefusal::Subscriptions);
        }
        if let Some(ref u) = user_lower {
            if self
                .inner
                .max_unique_users
                .is_some_and(|max| !subs.users.contains_key(u.as_ref()) && subs.users.len() >= max)
            {
                return Err(QuotaRefusal::Users);
            }
        }

        subs.subscriptions += 1;
        if let Some(u) = user_lower {
            *subs.users.entry(u.into_owned()).or_insert(0) += 1;
        }
        Ok(())
    }

    /// Releases a subscription slot and decrements the per-user refcount previously reserved.
    pub fn release_subscription(&self, user: Option<&str>) {
        let user_lower: Option<Cow<'_, str>> = user.map(|u| {
            if u.bytes().any(|b| b.is_ascii_uppercase()) {
                Cow::Owned(u.to_ascii_lowercase())
            } else {
                Cow::Borrowed(u)
            }
        });

        let mut subs = self.inner.subs.lock();
        subs.subscriptions = subs.subscriptions.saturating_sub(1);
        if let Some(u) = user_lower {
            if let Some(count) = subs.users.get_mut(u.as_ref()) {
                if *count <= 1 {
                    subs.users.remove(u.as_ref());
                } else {
                    *count -= 1;
                }
            }
        }
    }

    /// Synchronously acquires 1 outbound message token if pacing is disabled or available immediately
    /// without overtaking queued waiters.
    #[inline]
    pub fn try_acquire_send(&self) -> bool {
        match &self.inner.limiter {
            None => true,
            Some(limiter) => limiter.try_acquire(1.0),
        }
    }

    /// Waits in FIFO order until 1 outbound message token is available, or returns immediately
    /// when pacing is disabled.
    pub async fn acquire_send(&self, cancel: Option<CancellationToken>) -> Result<()> {
        let Some(ref limiter) = self.inner.limiter else {
            return Ok(());
        };
        if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Err(HyperliquidError::ws_request("Request aborted", None));
        }
        if limiter.try_acquire(1.0) {
            return Ok(());
        }
        limiter.acquire(1.0, cancel).await
    }

    /// Debits 1 outbound message immediately without waiting (for `post` frames and keep-alive pings).
    #[inline]
    pub fn charge_send(&self) {
        if let Some(ref limiter) = self.inner.limiter {
            limiter.charge(1.0);
        }
    }

    /// Current number of active connection leases.
    #[inline]
    pub fn connections(&self) -> usize {
        self.inner.conn.lock().connections
    }

    /// Current number of active subscriptions across all connections sharing this quota.
    #[inline]
    pub fn subscriptions(&self) -> usize {
        self.inner.subs.lock().subscriptions
    }

    /// Current number of distinct tracked users across all connections sharing this quota.
    #[inline]
    pub fn unique_users(&self) -> usize {
        self.inner.subs.lock().users.len()
    }

    /// Maximum simultaneous inflight `post` requests allowed per IP (`100`).
    #[inline]
    pub const fn max_inflight_posts(&self) -> usize {
        MAX_INFLIGHT_POSTS
    }

    #[inline]
    pub fn max_connections(&self) -> Option<usize> {
        self.inner.max_connections
    }

    #[inline]
    pub fn max_connection_attempts_per_minute(&self) -> Option<usize> {
        self.inner.max_attempts
    }

    #[inline]
    pub fn max_subscriptions(&self) -> Option<usize> {
        self.inner.max_subscriptions
    }

    #[inline]
    pub fn max_unique_users(&self) -> Option<usize> {
        self.inner.max_unique_users
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::runtime::FakeRuntime;

    #[tokio::test]
    async fn connection_lease_raii_and_rolling_attempt_window() {
        let fake = Arc::new(FakeRuntime::default());
        let quota = Arc::new(
            WebSocketQuota::new(WebSocketQuotaOptions {
                max_connections: Some(2),
                max_connection_attempts_per_minute: Some(2),
                runtime: Some(fake.clone()),
                ..Default::default()
            })
            .unwrap(),
        );

        let l1 = quota.acquire_connection(None).await.unwrap();
        let l2 = quota.acquire_connection(None).await.unwrap();
        assert_eq!(quota.connections(), 2);

        // 3rd connection blocks on max_connections & max_attempts; release l1 so only attempt window blocks.
        drop(l1);
        assert_eq!(quota.connections(), 1);

        let q_clone = quota.clone();
        let h = tokio::spawn(async move { q_clone.acquire_connection(None).await });
        tokio::task::yield_now().await;
        assert!(!h.is_finished());

        // Advance past 60_000 ms rolling window and poll
        fake.advance_ms(60_001.0);
        quota.poll_connections();

        let l3 = h.await.unwrap().unwrap();
        assert_eq!(quota.connections(), 2);
        drop(l2);
        drop(l3);
        assert_eq!(quota.connections(), 0);
    }

    #[test]
    fn subscription_and_user_refcount_limits() {
        let quota = WebSocketQuota::new(WebSocketQuotaOptions {
            max_subscriptions: Some(3),
            max_unique_users: Some(2),
            ..Default::default()
        })
        .unwrap();

        assert_eq!(quota.reserve_subscription(Some("0xAA")), Ok(()));
        assert_eq!(quota.reserve_subscription(Some("0xaa")), Ok(())); // same user!
        assert_eq!(quota.unique_users(), 1);
        assert_eq!(quota.subscriptions(), 2);

        assert_eq!(quota.reserve_subscription(Some("0xbb")), Ok(()));
        assert_eq!(quota.unique_users(), 2);
        assert_eq!(quota.subscriptions(), 3);

        // Subscription cap hit first
        assert_eq!(
            quota.reserve_subscription(Some("0xcc")),
            Err(QuotaRefusal::Subscriptions)
        );

        // Release one of 0xaa's two subscriptions -> user still tracked!
        quota.release_subscription(Some("0xaa"));
        assert_eq!(quota.unique_users(), 2);
        assert_eq!(
            quota.reserve_subscription(Some("0xcc")),
            Err(QuotaRefusal::Users)
        );

        // Release second of 0xaa -> now 0xcc fits
        quota.release_subscription(Some("0xAA"));
        assert_eq!(quota.unique_users(), 1);
        assert_eq!(quota.reserve_subscription(Some("0xcc")), Ok(()));
        assert_eq!(quota.unique_users(), 2);
    }

    #[test]
    fn shared_singletons_are_separate_per_network() {
        let m1 = WebSocketQuota::shared(false);
        let m2 = WebSocketQuota::shared(false);
        let t1 = WebSocketQuota::shared(true);
        assert!(Arc::ptr_eq(&m1, &m2));
        assert!(!Arc::ptr_eq(&m1, &t1));
        assert_eq!(m1.max_inflight_posts(), 100);
    }
}
