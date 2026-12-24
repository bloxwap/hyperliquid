//! Latency sampling, multi-source event delivery races, and read-only gossip priority
//! auction monitoring.
//!
//! Mirrors `packages/hyperliquid/src/core/metrics.ts` 1:1.

use crate::api::info::{
    GossipPriorityAuctionStatusResponse, InfoClient, InfoRequestOptions,
    PerpDeployAuctionStatusResponse,
};
use crate::errors::Result;
use crate::transport::base::RequestTransport;
use crate::transport::runtime::{Runtime, SystemRuntime};
use indexmap::IndexMap;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Nearest-rank percentile summary over a sliding window of up to 256 samples.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SampleSummary {
    pub count: usize,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub p99: Option<f64>,
}

/// 256-slot ring buffer computing nearest-rank percentiles (`p50`, `p95`, `p99`).
#[derive(Debug, Clone, Default)]
pub struct Samples {
    values: Vec<f64>,
    count: usize,
}

impl Samples {
    /// Create an empty sample ring buffer.
    pub fn new() -> Self {
        Self {
            values: Vec::new(),
            count: 0,
        }
    }

    /// Record one sample value (milliseconds). Non-finite values are ignored.
    pub fn add(&mut self, ms: f64) {
        if !ms.is_finite() {
            return;
        }
        let idx = self.count % 256;
        self.count += 1;
        if self.values.len() < 256 {
            self.values.push(ms);
        } else {
            self.values[idx] = ms;
        }
    }

    /// Compute the total sample count and nearest-rank percentiles across the retained ring.
    pub fn summary(&self) -> SampleSummary {
        if self.values.is_empty() {
            return SampleSummary {
                count: self.count,
                p50: None,
                p95: None,
                p99: None,
            };
        }
        let mut sorted = self.values.clone();
        sorted.sort_by(f64::total_cmp);
        let pick = |q: f64| -> Option<f64> {
            let idx = ((q * sorted.len() as f64).ceil() as usize).saturating_sub(1);
            sorted.get(idx).copied()
        };
        SampleSummary {
            count: self.count,
            p50: pick(0.5),
            p95: pick(0.95),
            p99: pick(0.99),
        }
    }
}

/// Per-source timing and win-count telemetry from an [`EventRace`].
#[derive(Debug, Clone, PartialEq)]
pub struct EventRaceStats {
    pub source: String,
    pub wins: usize,
    pub behind_first_ms: SampleSummary,
    pub age_ms: SampleSummary,
}

struct SeenEvent {
    first: f64,
    sources: HashSet<String>,
}

#[derive(Default)]
struct SourceRaceStats {
    wins: usize,
    lag: Samples,
    age: Samples,
}

struct EventRaceInner {
    seen: HashMap<String, SeenEvent>,
    seen_order: VecDeque<String>,
    sources: IndexMap<String, SourceRaceStats>,
}

/// Match identical exchange events across multiple sources on a single monotonic clock,
/// independent of wall-clock skew.
pub struct EventRace {
    runtime: Arc<dyn Runtime>,
    inner: Mutex<EventRaceInner>,
}

impl std::fmt::Debug for EventRace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventRace")
            .field("sources", &self.stats())
            .finish()
    }
}

impl Default for EventRace {
    fn default() -> Self {
        Self::new(None)
    }
}

impl EventRace {
    /// Create a new `EventRace` backed by `runtime` (or [`SystemRuntime::shared`]).
    pub fn new(runtime: Option<Arc<dyn Runtime>>) -> Self {
        Self {
            runtime: runtime.unwrap_or_else(SystemRuntime::shared),
            inner: Mutex::new(EventRaceInner {
                seen: HashMap::new(),
                seen_order: VecDeque::new(),
                sources: IndexMap::new(),
            }),
        }
    }

    /// Record observation of `event_id` from `source`, optionally with the exchange's
    /// wall-clock timestamp `source_time_ms`.
    ///
    /// Deduplicates repeated `(event_id, source)` observations across a 4096-entry FIFO window.
    pub fn record(&self, source: &str, event_id: &str, source_time_ms: Option<i64>) {
        let now = self.runtime.monotonic_ms();
        let wall = source_time_ms.map(|_| self.runtime.now_ms());

        let mut inner = self.inner.lock();
        if !inner.seen.contains_key(event_id) {
            if inner.seen.len() >= 4096 {
                if let Some(oldest) = inner.seen_order.pop_front() {
                    inner.seen.remove(&oldest);
                }
            }
            let id = event_id.to_owned();
            inner.seen_order.push_back(id.clone());
            inner.seen.insert(
                id,
                SeenEvent {
                    first: now,
                    sources: HashSet::new(),
                },
            );
        }

        let (first, is_winner) = {
            let event = inner
                .seen
                .get_mut(event_id)
                .expect("event inserted or present");
            if !event.sources.insert(source.to_owned()) {
                return;
            }
            (event.first, event.sources.len() == 1)
        };

        let stats = inner
            .sources
            .entry(source.to_owned())
            .or_insert_with(SourceRaceStats::default);
        if is_winner {
            stats.wins += 1;
        }
        stats.lag.add(now - first);
        if let (Some(w), Some(st)) = (wall, source_time_ms) {
            stats.age.add((i128::from(w) - i128::from(st)) as f64);
        }
    }

    /// Snapshot per-source win counts, delivery lag behind first observer, and state age.
    pub fn stats(&self) -> Vec<EventRaceStats> {
        let inner = self.inner.lock();
        inner
            .sources
            .iter()
            .map(|(source, s)| EventRaceStats {
                source: source.clone(),
                wins: s.wins,
                behind_first_ms: s.lag.summary(),
                age_ms: s.age.summary(),
            })
            .collect()
    }
}

/// Per-slot delivery age summary from [`GossipPriorityMonitor`].
#[derive(Debug, Clone, PartialEq)]
pub struct GossipPriorityWindow {
    /// Priority slot index (`None` represents baseline observations outside priority slots).
    pub slot: Option<usize>,
    pub age_ms: SampleSummary,
    /// `baseline.p50 - slot.p50` when both medians are available.
    pub median_savings_ms: Option<f64>,
}

/// Snapshot of [`GossipPriorityMonitor`] auction epochs and per-slot latency statistics.
#[derive(Debug, Clone, PartialEq)]
pub struct GossipPriorityStats {
    pub auctions: Option<Vec<PerpDeployAuctionStatusResponse>>,
    pub windows: Vec<GossipPriorityWindow>,
}

struct GossipInner {
    samples: IndexMap<Option<usize>, Samples>,
    status: Option<GossipPriorityAuctionStatusResponse>,
}

/// Read-only comparison of observed node delivery age inside and outside gossip priority slots.
pub struct GossipPriorityMonitor {
    info: InfoClient,
    ip: String,
    runtime: Arc<dyn Runtime>,
    inner: Mutex<GossipInner>,
}

impl std::fmt::Debug for GossipPriorityMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GossipPriorityMonitor")
            .field("ip", &self.ip)
            .field("stats", &self.stats())
            .finish()
    }
}

impl GossipPriorityMonitor {
    /// Create a monitor for node IP `ip` querying `gossipPriorityAuctionStatus` over `transport`.
    pub fn new(transport: Arc<dyn RequestTransport>, ip: impl Into<String>) -> Self {
        Self::with_runtime(transport, ip, SystemRuntime::shared())
    }

    /// Create a monitor with a custom [`Runtime`] clock.
    pub fn with_runtime(
        transport: Arc<dyn RequestTransport>,
        ip: impl Into<String>,
        runtime: Arc<dyn Runtime>,
    ) -> Self {
        Self {
            info: InfoClient::new(transport),
            ip: ip.into(),
            runtime,
            inner: Mutex::new(GossipInner {
                samples: IndexMap::new(),
                status: None,
            }),
        }
    }

    /// Fetch the latest `gossipPriorityAuctionStatus` snapshot.
    pub async fn refresh(
        &self,
        cancel: Option<CancellationToken>,
    ) -> Result<GossipPriorityAuctionStatusResponse> {
        let status = self
            .info
            .gossip_priority_auction_status_with_options(InfoRequestOptions {
                cancel,
                skip_validation: false,
            })
            .await?;
        self.inner.lock().status = Some(status.clone());
        Ok(status)
    }

    /// Record a block delivery timestamp (`block_time_ms`, `received_at_ms`).
    ///
    /// Samples outside the current auction epoch window are ignored.
    pub fn record(&self, block_time_ms: i64, received_at_ms: Option<i64>) {
        let received = received_at_ms.unwrap_or_else(|| self.runtime.now_ms());
        let mut inner = self.inner.lock();
        let Some((winners, auctions)) = inner.status.as_ref() else {
            return;
        };
        let Some(epoch) = auctions.first() else {
            return;
        };
        let start_ms = (epoch.start_time_seconds as i64).saturating_mul(1000);
        let end_ms = ((epoch.start_time_seconds.saturating_add(epoch.duration_seconds)) as i64)
            .saturating_mul(1000);
        if block_time_ms < start_ms || block_time_ms >= end_ms {
            return;
        }
        let slot = winners
            .iter()
            .position(|winner| winner.as_deref() == Some(self.ip.as_str()));
        inner
            .samples
            .entry(slot)
            .or_default()
            .add((i128::from(received) - i128::from(block_time_ms)) as f64);
    }

    /// Return current auction epochs and per-slot delivery age / median savings statistics.
    pub fn stats(&self) -> GossipPriorityStats {
        let inner = self.inner.lock();
        let baseline = inner.samples.get(&None).and_then(|s| s.summary().p50);
        let windows = inner
            .samples
            .iter()
            .map(|(&slot, s)| {
                let age_ms = s.summary();
                let median_savings_ms = match (baseline, age_ms.p50) {
                    (Some(b), Some(p)) => Some(b - p),
                    _ => None,
                };
                GossipPriorityWindow {
                    slot,
                    age_ms,
                    median_savings_ms,
                }
            })
            .collect();
        GossipPriorityStats {
            auctions: inner.status.as_ref().map(|(_, auctions)| auctions.clone()),
            windows,
        }
    }
}
