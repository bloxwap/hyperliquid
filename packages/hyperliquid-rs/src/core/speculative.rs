//! Speculative order book predictions from pre-block mempool / ALO order observations.
//!
//! Never mutates or serves confirmed reads; reconciles against the next confirmed snapshot
//! to track accuracy and lead time.
//!
//! Mirrors `packages/hyperliquid/src/core/speculative.ts` 1:1.

use crate::core::book::{project, units, CoreBook, PendingLevel};
use crate::errors::{HyperliquidError, Result};
use crate::transport::runtime::{Runtime, SystemRuntime};
use chrono::DateTime;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

/// Callback returning the latest confirmed [`CoreBook`] for a coin, if any.
pub type ConfirmedBookFn = Arc<dyn Fn(&str) -> Option<CoreBook> + Send + Sync>;

/// Unconfirmed speculative view over a [`CoreBook`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeculativeBookView {
    /// Always `false` — explicitly marks this view as unconfirmed.
    pub confirmed: bool,
    pub data: CoreBook,
    pub base_time: u64,
}

/// Cumulative reconciliation telemetry for [`SpeculativeBooks`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SpeculativeStats {
    pub matches: usize,
    pub divergences: usize,
    pub expired: usize,
    pub accuracy: Option<f64>,
    pub mean_lead_ms: Option<f64>,
}

struct Prediction {
    book: CoreBook,
    changes: Vec<PendingLevel>,
    expires: f64,
    at: f64,
}

struct SpeculativeInner {
    predictions: HashMap<String, Prediction>,
    transactions: HashSet<String>,
    tx_order: VecDeque<String>,
    matches: usize,
    divergences: usize,
    expired: usize,
    lead_ms: f64,
}

impl SpeculativeInner {
    fn new() -> Self {
        Self {
            predictions: HashMap::new(),
            transactions: HashSet::new(),
            tx_order: VecDeque::new(),
            matches: 0,
            divergences: 0,
            expired: 0,
            lead_ms: 0.0,
        }
    }
}

/// Maintains short-lived speculative projections for upcoming books without ever mutating
/// confirmed state.
pub struct SpeculativeBooks {
    confirmed: ConfirmedBookFn,
    runtime: Arc<dyn Runtime>,
    inner: Mutex<SpeculativeInner>,
}

impl std::fmt::Debug for SpeculativeBooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpeculativeBooks")
            .field("stats", &self.stats())
            .finish()
    }
}

impl SpeculativeBooks {
    /// Create a speculative book tracker bound to `confirmed` book lookup and `runtime`.
    pub fn new(confirmed: ConfirmedBookFn, runtime: Option<Arc<dyn Runtime>>) -> Self {
        Self {
            confirmed,
            runtime: runtime.unwrap_or_else(SystemRuntime::shared),
            inner: Mutex::new(SpeculativeInner::new()),
        }
    }

    /// Convenience constructor accepting any closure returning `Option<CoreBook>`.
    pub fn from_fn<F>(confirmed: F, runtime: Option<Arc<dyn Runtime>>) -> Self
    where
        F: Fn(&str) -> Option<CoreBook> + Send + Sync + 'static,
    {
        Self::new(Arc::new(confirmed), runtime)
    }

    /// Apply a normalized mempool size delta with optional TTL in ms (defaults to `1000`).
    pub fn observe(&self, delta: PendingLevel, ttl_ms: Option<u64>) -> Result<()> {
        let ttl = ttl_ms.unwrap_or(1000);
        // Query confirmed state outside self.inner lock to avoid any lock-ordering cycle.
        let base = (self.confirmed)(&delta.coin);
        let Some(base) = base else {
            return Err(HyperliquidError::validation(
                "Invalid prediction or missing confirmed base",
            ));
        };
        if ttl == 0 || (delta.side != "A" && delta.side != "B") {
            return Err(HyperliquidError::validation(
                "Invalid prediction or missing confirmed base",
            ));
        }

        let at = self.runtime.monotonic_ms();
        let mut inner = self.inner.lock();

        // Expire stale existing prediction for this coin if needed (matches TS `this.book(delta.coin)`).
        if let Some(prev) = inner.predictions.get(&delta.coin) {
            if at >= prev.expires || base.time != prev.book.time {
                inner.predictions.remove(&delta.coin);
                inner.expired += 1;
            }
        }

        let (prev_expires, mut changes) = match inner.predictions.get(&delta.coin) {
            Some(prev) => (prev.expires, prev.changes.clone()),
            None => (f64::INFINITY, Vec::new()),
        };

        changes.push(delta.clone());
        if changes.len() > 1024 {
            return Err(HyperliquidError::validation("Too many pending updates"));
        }

        let book = project(&base, &changes)?;
        let expires = prev_expires.min(at + ttl as f64);
        inner.predictions.insert(
            delta.coin,
            Prediction {
                book,
                changes,
                expires,
                at,
            },
        );
        Ok(())
    }

    /// Accept a decoded `[timestamp, transaction]` split-client record, ignoring duplicates
    /// across a 4096-entry FIFO transaction-hash window and records outside `±1000ms` of wall time.
    pub fn observe_transaction(
        &self,
        record: &Value,
        symbol: impl Fn(u64) -> Option<String>,
    ) -> usize {
        let Some(arr) = record.as_array() else {
            return 0;
        };
        if arr.len() != 2 {
            return 0;
        }

        let Some(time_ms) = parse_record_timestamp_ms(&arr[0]) else {
            return 0;
        };
        let age = self.runtime.now_ms() as f64 - time_ms;
        if !age.is_finite() || age > 1000.0 || age < -1000.0 {
            return 0;
        }

        let Some(tx) = arr[1].as_object() else {
            return 0;
        };
        let Some(tx_hash) = tx.get("tx_hash").and_then(Value::as_str) else {
            return 0;
        };
        if tx_hash.is_empty() {
            return 0;
        }
        let Some(signed_actions) = tx.get("signed_actions").and_then(Value::as_array) else {
            return 0;
        };

        {
            let mut inner = self.inner.lock();
            if inner.transactions.contains(tx_hash) {
                return 0;
            }
            if inner.transactions.len() >= 4096 {
                if let Some(oldest) = inner.tx_order.pop_front() {
                    inner.transactions.remove(&oldest);
                }
            }
            let owned = tx_hash.to_owned();
            inner.tx_order.push_back(owned.clone());
            inner.transactions.insert(owned);
        }

        let mut count = 0;
        for signed in signed_actions {
            if let Some(action) = signed.get("action") {
                count += self.observe_action(action, &symbol);
            }
        }
        count
    }

    /// Extract simple non-reduce-only resting ALO limit orders from a decoded order action.
    pub fn observe_action(
        &self,
        action: &Value,
        symbol: impl Fn(u64) -> Option<String>,
    ) -> usize {
        let Some(obj) = action.as_object() else {
            return 0;
        };
        if obj.get("type").and_then(Value::as_str) != Some("order") {
            return 0;
        }
        let Some(orders) = obj.get("orders").and_then(Value::as_array) else {
            return 0;
        };

        let mut applied = 0;
        for order in orders {
            let Some(item) = order.as_object() else {
                continue;
            };
            let tif = item
                .get("t")
                .and_then(|t| t.get("limit"))
                .and_then(|l| l.get("tif"))
                .and_then(Value::as_str);
            if tif != Some("Alo") {
                continue;
            }
            // Reject reduce-only orders (`item.r` truthy).
            if item.get("r").and_then(Value::as_bool).unwrap_or(false) {
                continue;
            }
            let Some(asset) = item.get("a").and_then(Value::as_u64) else {
                continue;
            };
            let Some(is_buy) = item.get("b").and_then(Value::as_bool) else {
                continue;
            };
            let Some(px) = item.get("p").and_then(Value::as_str) else {
                continue;
            };
            let Some(sz) = item.get("s").and_then(Value::as_str) else {
                continue;
            };

            let Some(coin) = symbol(asset) else {
                continue;
            };
            if (self.confirmed)(&coin).is_none() {
                continue;
            }
            match units(sz) {
                Ok(u) if u > 0 => {}
                _ => continue,
            }

            let delta = PendingLevel {
                coin,
                side: if is_buy { "B" } else { "A" }.to_owned(),
                px: px.to_owned(),
                size_delta: sz.to_owned(),
            };
            if self.observe(delta, None).is_ok() {
                applied += 1;
            }
        }
        applied
    }

    /// Read the active speculative view for `coin`, expiring it if TTL elapsed or confirmed
    /// base timestamp advanced.
    pub fn book(&self, coin: &str) -> Option<SpeculativeBookView> {
        let confirmed_time = (self.confirmed)(coin).map(|b| b.time);
        let now = self.runtime.monotonic_ms();
        let mut inner = self.inner.lock();
        let pred = inner.predictions.get(coin)?;
        if now >= pred.expires || confirmed_time != Some(pred.book.time) {
            inner.predictions.remove(coin);
            inner.expired += 1;
            return None;
        }
        Some(SpeculativeBookView {
            confirmed: false,
            data: pred.book.clone(),
            base_time: pred.book.time,
        })
    }

    /// Reconcile an active prediction for `next.coin` against a newer confirmed snapshot,
    /// comparing only the predicted price levels.
    pub fn reconcile(&self, next: &CoreBook) {
        let confirmed_time = (self.confirmed)(&next.coin).map(|b| b.time);
        let now = self.runtime.monotonic_ms();
        let mut inner = self.inner.lock();

        let should_skip = match inner.predictions.get(&next.coin) {
            None => return,
            Some(pred) => {
                if next.time <= pred.book.time {
                    return;
                }
                if now >= pred.expires || confirmed_time != Some(pred.book.time) {
                    true
                } else {
                    false
                }
            }
        };

        if should_skip {
            inner.predictions.remove(&next.coin);
            inner.expired += 1;
            return;
        }

        let Some(pred) = inner.predictions.remove(&next.coin) else {
            return;
        };

        let level_qty = |book: &CoreBook, side: &str, target_px: u128| -> u128 {
            let side_idx = if side == "B" { 0 } else { 1 };
            book.levels[side_idx]
                .iter()
                .find(|lvl| units(&lvl.px).ok() == Some(target_px))
                .and_then(|lvl| units(&lvl.sz).ok())
                .unwrap_or(0)
        };

        let matched = pred.changes.iter().all(|chg| {
            let Ok(target_px) = units(&chg.px) else {
                return false;
            };
            level_qty(next, &chg.side, target_px) == level_qty(&pred.book, &chg.side, target_px)
        });

        if matched {
            inner.matches += 1;
        } else {
            inner.divergences += 1;
        }
        inner.lead_ms += now - pred.at;
    }

    /// Drop all active speculative predictions (retains cumulative stats and tx dedup history).
    pub fn clear(&self) {
        self.inner.lock().predictions.clear();
    }

    /// Snapshot reconciliation accuracy, expiry count, and mean lead time in ms.
    pub fn stats(&self) -> SpeculativeStats {
        let inner = self.inner.lock();
        let total = inner.matches + inner.divergences;
        SpeculativeStats {
            matches: inner.matches,
            divergences: inner.divergences,
            expired: inner.expired,
            accuracy: if total > 0 {
                Some(inner.matches as f64 / total as f64)
            } else {
                None
            },
            mean_lead_ms: if total > 0 {
                Some(inner.lead_ms / total as f64)
            } else {
                None
            },
        }
    }
}

fn parse_record_timestamp_ms(stamp: &Value) -> Option<f64> {
    if let Some(n) = stamp.as_f64() {
        return n.is_finite().then_some(n);
    }
    if let Some(s) = stamp.as_str() {
        let has_tz = s.ends_with('Z')
            || s.ends_with('z')
            || (s.len() >= 6 && {
                let tail = &s.as_bytes()[s.len() - 6..];
                (tail[0] == b'+' || tail[0] == b'-')
                    && tail[1].is_ascii_digit()
                    && tail[2].is_ascii_digit()
                    && tail[3] == b':'
                    && tail[4].is_ascii_digit()
                    && tail[5].is_ascii_digit()
            });
        let normalized = if has_tz {
            s.to_owned()
        } else {
            format!("{s}Z")
        };
        if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
            return Some(dt.timestamp_millis() as f64);
        }
    }
    None
}
