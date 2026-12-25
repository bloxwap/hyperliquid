//! Monotonic per-key nonce manager with throttled stale-only pruning, plus Hyperliquid
//! protocol timestamp window assertions.

use crate::errors::{HyperliquidError, Result};
use crate::transport::runtime::{Runtime, SystemRuntime};
use dashmap::DashMap;
use rustc_hash::FxBuildHasher;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// Default upper bound on map size before stale entries are pruned.
pub const DEFAULT_MAX_ENTRIES: usize = 10_000;

/// Minimum wall-clock interval between full prune scans, in milliseconds.
pub const PRUNE_INTERVAL_MS: i64 = 1_000;

/// Maximum age of a nonce relative to exchange wall clock (`2 days` in ms).
pub const NONCE_MAX_AGE_MS: i64 = 2 * 86_400_000;

/// Maximum lead of a nonce or `expiresAfter` relative to exchange wall clock (`1 day` in ms).
pub const NONCE_MAX_LEAD_MS: i64 = 86_400_000;

/// Minimum millisecond epoch (`1e12`, 2001-09-09) separating ms timestamps from seconds-scale ones.
pub const MILLISECOND_TIMESTAMP_FLOOR: u64 = 1_000_000_000_000;

/// Process-wide or isolated monotonic nonce manager keyed by signer identifier (`address:isTestnet`).
///
/// Guarantees per-key strict monotonicity (`max(now_ms, last + 1)`). When the entry count exceeds
/// `max_entries`, runs a throttled stale-only prune scan at most once per [`PRUNE_INTERVAL_MS`]
/// (or immediately if the wall clock steps backwards). Live entries (`now <= last`) are never
/// evicted so nonces can never regress.
pub struct NonceManager {
    map: DashMap<String, i64, FxBuildHasher>,
    count: AtomicUsize,
    last_prune_at: AtomicI64,
    max_pruned_ts: AtomicI64,
    max_entries: usize,
    runtime: Arc<dyn Runtime>,
    prune_scans: AtomicU64,
    prune_deletes: AtomicU64,
}

impl std::fmt::Debug for NonceManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NonceManager")
            .field("len", &self.count.load(Ordering::Relaxed))
            .field("max_entries", &self.max_entries)
            .field("last_prune_at", &self.last_prune_at.load(Ordering::Relaxed))
            .finish()
    }
}

impl Default for NonceManager {
    fn default() -> Self {
        Self::new()
    }
}

impl NonceManager {
    /// Create a new private nonce manager with [`DEFAULT_MAX_ENTRIES`] and [`SystemRuntime`].
    pub fn new() -> Self {
        Self::with_config(DEFAULT_MAX_ENTRIES, SystemRuntime::shared())
    }

    /// Create a nonce manager with custom `max_entries` capacity threshold and `runtime` clock.
    pub fn with_config(max_entries: usize, runtime: Arc<dyn Runtime>) -> Self {
        Self {
            map: DashMap::with_hasher(FxBuildHasher),
            count: AtomicUsize::new(0),
            last_prune_at: AtomicI64::new(0),
            max_pruned_ts: AtomicI64::new(0),
            max_entries,
            runtime,
            prune_scans: AtomicU64::new(0),
            prune_deletes: AtomicU64::new(0),
        }
    }

    /// Process-wide singleton nonce manager shared across clients in the same process.
    pub fn global() -> &'static NonceManager {
        static INSTANCE: OnceLock<NonceManager> = OnceLock::new();
        INSTANCE.get_or_init(NonceManager::new)
    }

    /// Issue the next strictly monotonically increasing millisecond nonce for `key`.
    pub fn get_nonce(&self, key: &str) -> u64 {
        let mut now = self.runtime.now_ms();

        // Throttled stale-only prune when over capacity (O(1) atomic length check!).
        if self.count.load(Ordering::Relaxed) > self.max_entries {
            let last_prune = self.last_prune_at.load(Ordering::Relaxed);
            let should_prune =
                now < last_prune || now.saturating_sub(last_prune) >= PRUNE_INTERVAL_MS;
            if should_prune
                && self
                    .last_prune_at
                    .compare_exchange(last_prune, now, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                let prune_now = now;
                // Record the prune watermark BEFORE retain() so any thread re-inserting an evicted
                // key under the shard write lock strictly observes `max_pruned_ts >= prune_now > old_last`.
                self.max_pruned_ts.fetch_max(prune_now, Ordering::AcqRel);
                self.prune_scans.fetch_add(1, Ordering::Relaxed);
                let mut deleted: usize = 0;
                self.map.retain(|_, last| {
                    if prune_now > *last {
                        // Decrement under the shard write lock so `count` can never race ahead of
                        // `or_insert_with`'s increment and underflow.
                        self.count.fetch_sub(1, Ordering::AcqRel);
                        deleted += 1;
                        false
                    } else {
                        true
                    }
                });
                if deleted > 0 {
                    self.prune_deletes.fetch_add(deleted as u64, Ordering::Relaxed);
                }
                // Re-read clock after prune so a newly-reclaimed key cannot observe an earlier wall time.
                now = self.runtime.now_ms();
            }
        }

        // Allocation-free fast path when `key` already exists in the map.
        if let Some(mut entry) = self.map.get_mut(key) {
            let last = *entry;
            let next = if now > last {
                now
            } else {
                last.saturating_add(1)
            };
            *entry = next;
            return next as u64;
        }

        // Slow path: first time seeing `key` (or immediately after stale pruning).
        let mut issued: i64 = 0;
        self.map
            .entry(key.to_owned())
            .and_modify(|last| {
                let next = if now > *last {
                    now
                } else {
                    last.saturating_add(1)
                };
                *last = next;
                issued = next;
            })
            .or_insert_with(|| {
                // Increment count and compute a post-prune monotonic floor while holding the shard
                // write lock so neither count underflow nor stale-prune nonce regression can occur.
                self.count.fetch_add(1, Ordering::AcqRel);
                let floor = self.max_pruned_ts.load(Ordering::Acquire);
                let fresh_now = self.runtime.now_ms().max(now).max(floor);
                let next = if fresh_now > 0 { fresh_now } else { 1 };
                issued = next;
                next
            });
        issued as u64
    }

    /// Current number of tracked keys in the nonce map.
    #[inline]
    pub fn len(&self) -> usize {
        self.count.load(Ordering::Relaxed)
    }

    /// Returns `true` if no keys are currently tracked.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count.load(Ordering::Relaxed) == 0
    }

    /// Number of full stale-prune scans executed by this manager.
    #[inline]
    pub fn prune_scans(&self) -> u64 {
        self.prune_scans.load(Ordering::Relaxed)
    }

    /// Total number of stale entries reclaimed across all prune scans.
    #[inline]
    pub fn prune_deletes(&self) -> u64 {
        self.prune_deletes.load(Ordering::Relaxed)
    }
}

/// Assert that `nonce` is a millisecond timestamp (`>= 1e12`) strictly inside
/// `(now_ms - 2 days, now_ms + 1 day)`.
pub fn assert_nonce_window(nonce: u64, now_ms: i64) -> Result<()> {
    if nonce < MILLISECOND_TIMESTAMP_FLOOR {
        return Err(HyperliquidError::general(format!(
            "Nonce must be a millisecond timestamp, received {nonce}. \
             A seconds value such as Unix seconds is about 1000x too small."
        )));
    }
    let n = nonce as i128;
    let now = now_ms as i128;
    if n <= now - (NONCE_MAX_AGE_MS as i128) || n >= now + (NONCE_MAX_LEAD_MS as i128) {
        return Err(HyperliquidError::general(format!(
            "Nonce {nonce} is outside the protocol timestamp window (now - 2 days, now + 1 day)"
        )));
    }
    Ok(())
}

/// Assert that `expires_after` is a future millisecond timestamp (`>= 1e12`) strictly inside
/// `(now_ms, now_ms + 1 day)`.
pub fn assert_expires_after_window(expires_after: u64, now_ms: i64) -> Result<()> {
    if expires_after < MILLISECOND_TIMESTAMP_FLOOR {
        return Err(HyperliquidError::general(format!(
            "expiresAfter must be a millisecond timestamp, received {expires_after}. \
             A seconds value such as Unix seconds is about 1000x too small."
        )));
    }
    let exp = expires_after as i128;
    let now = now_ms as i128;
    if exp <= now {
        return Err(HyperliquidError::general(format!(
            "expiresAfter {expires_after} is already expired; it must be a future millisecond timestamp"
        )));
    }
    if exp >= now + (NONCE_MAX_LEAD_MS as i128) {
        return Err(HyperliquidError::general(format!(
            "expiresAfter {expires_after} is outside the protocol timestamp window (now, now + 1 day)"
        )));
    }
    Ok(())
}
