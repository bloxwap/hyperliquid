//! Adaptive multi-upstream request transport with EWMA latency routing, circuit breaking,
//! tail-latency read hedging, and optional exchange racing with duplicate-nonce holding.
//!
//! Mirrors `packages/hyperliquid/src/transport/_hedged.ts`.

use crate::errors::{HyperliquidError, Result};
use crate::transport::base::{Endpoint, RequestTransport};
use crate::transport::runtime::{Runtime, SystemRuntime};
use async_trait::async_trait;
use futures_util::stream::{FuturesUnordered, StreamExt};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use serde_json::Value;
use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Named upstream entry with optional endpoint and `info`-type capability scoping.
#[derive(Clone)]
pub struct HedgedUpstream {
    /// Human-readable identifier reported in [`HedgedTransport::stats`].
    pub name: String,
    /// Underlying request transport.
    pub transport: Arc<dyn RequestTransport>,
    /// Endpoints this upstream supports (`None` defaults to all three endpoints).
    pub endpoints: Option<Vec<Endpoint>>,
    /// Optional allowlist of `info` request `type`s supported by this upstream.
    pub info_types: Option<Vec<String>>,
}

impl fmt::Debug for HedgedUpstream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HedgedUpstream")
            .field("name", &self.name)
            .field("is_testnet", &self.transport.is_testnet())
            .field("endpoints", &self.endpoints)
            .field("info_types", &self.info_types)
            .finish()
    }
}

/// Delay mode before launching a hedged backup arm on read (`info` / `explorer`) endpoints.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HedgeDelay {
    /// Disables hedging (pure latency-ranked failover on errors only).
    Disabled,
    /// Fixed delay in ms (`0` races backups immediately).
    Fixed(u64),
    /// Adaptive delay: `clamp(min, primary_ewma * hedge_factor, max)` or `initial_hedge_delay_ms`
    /// before the primary's first RTT sample.
    #[default]
    Adaptive,
}

/// Routing policy for `Endpoint::Exchange` write requests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExchangePolicy {
    /// Send strictly to the highest-ranked healthy exchange-capable upstream (never duplicates).
    #[default]
    Primary,
    /// Submit the same pre-signed payload concurrently to up to `1 + max_hedges` upstreams,
    /// holding HyperCore duplicate-nonce rejections while other arms remain in flight.
    Race,
}

/// Configuration options for [`HedgedTransport`].
pub struct HedgedTransportOptions {
    /// Clock source for EWMA latency measurement and circuit-breaker cooldowns.
    pub runtime: Option<Arc<dyn Runtime>>,
    /// Read hedging delay policy (default: [`HedgeDelay::Adaptive`]).
    pub hedge_delay: HedgeDelay,
    /// Initial adaptive hedge delay in ms before an upstream has a measured RTT (default: `75`).
    pub initial_hedge_delay_ms: u64,
    /// Minimum adaptive hedge delay in ms (default: `20`).
    pub min_hedge_delay_ms: u64,
    /// Maximum adaptive hedge delay in ms (default: `250`).
    pub max_hedge_delay_ms: u64,
    /// Multiplier applied to the primary's EWMA RTT in adaptive mode (default: `1.5`).
    pub hedge_factor: f64,
    /// Maximum concurrent hedged backup arms launched alongside the primary (default: `1`).
    pub max_hedges: usize,
    /// Write policy for `Endpoint::Exchange` (default: [`ExchangePolicy::Primary`]).
    pub exchange_policy: ExchangePolicy,
    /// EWMA smoothing factor in `(0, 1]` applied to measured RTT samples (default: `0.25`).
    pub ewma_alpha: f64,
    /// Consecutive non-abort failures before opening an upstream's circuit breaker (default: `3`).
    pub failure_threshold: u32,
    /// Milliseconds an open circuit breaker cools down before probing again (default: `5_000`).
    pub cooldown_ms: u64,
}

impl Default for HedgedTransportOptions {
    fn default() -> Self {
        Self {
            runtime: None,
            hedge_delay: HedgeDelay::Adaptive,
            initial_hedge_delay_ms: 75,
            min_hedge_delay_ms: 20,
            max_hedge_delay_ms: 250,
            hedge_factor: 1.5,
            max_hedges: 1,
            exchange_policy: ExchangePolicy::Primary,
            ewma_alpha: 0.25,
            failure_threshold: 3,
            cooldown_ms: 5_000,
        }
    }
}

impl fmt::Debug for HedgedTransportOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HedgedTransportOptions")
            .field("has_custom_runtime", &self.runtime.is_some())
            .field("hedge_delay", &self.hedge_delay)
            .field("initial_hedge_delay_ms", &self.initial_hedge_delay_ms)
            .field("min_hedge_delay_ms", &self.min_hedge_delay_ms)
            .field("max_hedge_delay_ms", &self.max_hedge_delay_ms)
            .field("hedge_factor", &self.hedge_factor)
            .field("max_hedges", &self.max_hedges)
            .field("exchange_policy", &self.exchange_policy)
            .field("ewma_alpha", &self.ewma_alpha)
            .field("failure_threshold", &self.failure_threshold)
            .field("cooldown_ms", &self.cooldown_ms)
            .finish()
    }
}

/// Point-in-time telemetry snapshot for one upstream in [`HedgedTransport`].
#[derive(Debug, Clone, PartialEq)]
pub struct HedgedUpstreamStats {
    /// Upstream name.
    pub name: String,
    /// Smoothed RTT in ms, or `None` before the first successful response.
    pub ewma_ms: Option<f64>,
    /// Total request attempts launched against this upstream.
    pub requests: u64,
    /// Completed successful responses from this upstream.
    pub successes: u64,
    /// Non-abort failures recorded for this upstream.
    pub failures: u64,
    /// Number of times this upstream was launched as a hedged backup arm.
    pub hedges_triggered: u64,
    /// Number of times a hedged backup arm on this upstream won the race.
    pub hedge_wins: u64,
    /// Current consecutive failure streak.
    pub consecutive_failures: u32,
    /// Whether the upstream's circuit breaker is currently open.
    pub circuit_open: bool,
}

struct UpstreamEntry {
    index: usize,
    name: String,
    transport: Arc<dyn RequestTransport>,
    endpoints: HashSet<Endpoint>,
    info_types: Option<HashSet<String>>,
}

#[derive(Default)]
struct UpstreamMetrics {
    ewma_ms: Option<f64>,
    requests: u64,
    successes: u64,
    failures: u64,
    hedges_triggered: u64,
    hedge_wins: u64,
    consecutive_failures: u32,
    open_until: f64,
}

type ArmFuture<'a> =
    Pin<Box<dyn Future<Output = (u64, usize, bool, f64, Result<Value>)> + Send + 'a>>;

/// Cancels every remaining in-flight arm cancellation token when dropped.
struct ArmCancelGuard {
    tokens: FxHashMap<u64, CancellationToken>,
}

impl ArmCancelGuard {
    fn new() -> Self {
        Self {
            tokens: FxHashMap::default(),
        }
    }

    fn insert(&mut self, arm_id: u64, token: CancellationToken) {
        self.tokens.insert(arm_id, token);
    }

    fn remove(&mut self, arm_id: u64) {
        self.tokens.remove(&arm_id);
    }

    fn cancel_all(&mut self) {
        for (_, tok) in self.tokens.drain() {
            tok.cancel();
        }
    }
}

impl Drop for ArmCancelGuard {
    fn drop(&mut self) {
        self.cancel_all();
    }
}

/// Multi-upstream request transport with EWMA latency ranking, circuit breaking, and
/// tail-latency hedging.
pub struct HedgedTransport {
    is_testnet: bool,
    upstreams: Vec<UpstreamEntry>,
    metrics: Mutex<Vec<UpstreamMetrics>>,
    runtime: Arc<dyn Runtime>,
    hedge_delay: HedgeDelay,
    initial_hedge_delay_ms: u64,
    min_hedge_delay_ms: u64,
    max_hedge_delay_ms: u64,
    hedge_factor: f64,
    max_hedges: usize,
    exchange_policy: ExchangePolicy,
    ewma_alpha: f64,
    failure_threshold: u32,
    cooldown_ms: u64,
}

impl fmt::Debug for HedgedTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HedgedTransport")
            .field("is_testnet", &self.is_testnet)
            .field("upstream_count", &self.upstreams.len())
            .field("hedge_delay", &self.hedge_delay)
            .field("max_hedges", &self.max_hedges)
            .field("exchange_policy", &self.exchange_policy)
            .finish()
    }
}

impl HedgedTransport {
    /// Creates a new [`HedgedTransport`] across `upstreams`.
    ///
    /// Returns `Err(HyperliquidError::Validation)` if `upstreams` is empty or if upstreams
    /// disagree on `is_testnet()`.
    pub fn new(upstreams: Vec<HedgedUpstream>, options: HedgedTransportOptions) -> Result<Self> {
        if upstreams.is_empty() {
            return Err(HyperliquidError::validation(
                "HedgedTransport requires at least one upstream",
            ));
        }
        if !options.ewma_alpha.is_finite() || options.ewma_alpha <= 0.0 || options.ewma_alpha > 1.0
        {
            return Err(HyperliquidError::validation(
                "HedgedTransport: ewma_alpha must be a finite number in (0, 1]",
            ));
        }
        if !options.hedge_factor.is_finite() || options.hedge_factor <= 0.0 {
            return Err(HyperliquidError::validation(
                "HedgedTransport: hedge_factor must be a positive finite number",
            ));
        }
        if options.failure_threshold == 0 {
            return Err(HyperliquidError::validation(
                "HedgedTransport: failure_threshold must be at least 1",
            ));
        }
        if options.min_hedge_delay_ms > options.max_hedge_delay_ms {
            return Err(HyperliquidError::validation(
                "HedgedTransport: min_hedge_delay_ms must not exceed max_hedge_delay_ms",
            ));
        }

        let is_testnet = upstreams[0].transport.is_testnet();
        let mut entries = Vec::with_capacity(upstreams.len());
        let mut metrics = Vec::with_capacity(upstreams.len());

        for (index, u) in upstreams.into_iter().enumerate() {
            if u.transport.is_testnet() != is_testnet {
                return Err(HyperliquidError::validation(format!(
                    "HedgedTransport: upstream \"{}\" has is_testnet={}, expected {is_testnet}",
                    u.name,
                    u.transport.is_testnet()
                )));
            }
            let endpoints: HashSet<Endpoint> = match u.endpoints {
                Some(list) => list.into_iter().collect(),
                None => [Endpoint::Info, Endpoint::Exchange, Endpoint::Explorer]
                    .into_iter()
                    .collect(),
            };
            let info_types = u.info_types.map(|list| list.into_iter().collect());
            entries.push(UpstreamEntry {
                index,
                name: u.name,
                transport: u.transport,
                endpoints,
                info_types,
            });
            metrics.push(UpstreamMetrics::default());
        }

        Ok(Self {
            is_testnet,
            upstreams: entries,
            metrics: Mutex::new(metrics),
            runtime: options.runtime.unwrap_or_else(SystemRuntime::shared),
            hedge_delay: options.hedge_delay,
            initial_hedge_delay_ms: options.initial_hedge_delay_ms,
            min_hedge_delay_ms: options.min_hedge_delay_ms,
            max_hedge_delay_ms: options.max_hedge_delay_ms,
            hedge_factor: options.hedge_factor,
            max_hedges: options.max_hedges,
            exchange_policy: options.exchange_policy,
            ewma_alpha: options.ewma_alpha,
            failure_threshold: options.failure_threshold,
            cooldown_ms: options.cooldown_ms,
        })
    }

    /// Returns a point-in-time health and latency snapshot for every configured upstream.
    pub fn stats(&self) -> Vec<HedgedUpstreamStats> {
        let now = self.runtime.monotonic_ms();
        let metrics = self.metrics.lock();
        self.upstreams
            .iter()
            .zip(metrics.iter())
            .map(|(u, m)| HedgedUpstreamStats {
                name: u.name.clone(),
                ewma_ms: m.ewma_ms,
                requests: m.requests,
                successes: m.successes,
                failures: m.failures,
                hedges_triggered: m.hedges_triggered,
                hedge_wins: m.hedge_wins,
                consecutive_failures: m.consecutive_failures,
                circuit_open: m.open_until > now,
            })
            .collect()
    }

    fn select_candidates(&self, endpoint: Endpoint, payload: &Value) -> Vec<usize> {
        let info_type = if endpoint == Endpoint::Info {
            payload.get("type").and_then(Value::as_str)
        } else {
            None
        };
        let now = self.runtime.monotonic_ms();
        let metrics = self.metrics.lock();

        let mut healthy: Vec<(f64, usize)> = Vec::new();
        let mut cooling: Vec<(f64, usize)> = Vec::new();

        for (idx, u) in self.upstreams.iter().enumerate() {
            if !u.endpoints.contains(&endpoint) {
                continue;
            }
            if endpoint == Endpoint::Info {
                if let Some(ref allowed) = u.info_types {
                    if !info_type.is_some_and(|t| allowed.contains(t)) {
                        continue;
                    }
                }
            }
            let m = &metrics[idx];
            if m.open_until > now {
                cooling.push((m.open_until, u.index));
            } else {
                healthy.push((m.ewma_ms.unwrap_or(f64::INFINITY), u.index));
            }
        }

        healthy.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        cooling.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        let mut ranked = Vec::with_capacity(healthy.len() + cooling.len());
        ranked.extend(healthy.into_iter().map(|(_, idx)| idx));
        ranked.extend(cooling.into_iter().map(|(_, idx)| idx));
        ranked
    }

    fn compute_hedge_delay(&self, primary_ewma: Option<f64>) -> Option<u64> {
        match self.hedge_delay {
            HedgeDelay::Disabled => None,
            HedgeDelay::Fixed(ms) => Some(ms),
            HedgeDelay::Adaptive => match primary_ewma {
                None => Some(self.initial_hedge_delay_ms),
                Some(ewma) => {
                    let scaled = ewma * self.hedge_factor;
                    let bounded = scaled
                        .max(self.min_hedge_delay_ms as f64)
                        .min(self.max_hedge_delay_ms as f64);
                    Some(bounded.max(0.0).round() as u64)
                }
            },
        }
    }

    fn record_launch(&self, idx: usize, is_hedge: bool) -> Option<f64> {
        let mut metrics = self.metrics.lock();
        let m = &mut metrics[idx];
        m.requests += 1;
        if is_hedge {
            m.hedges_triggered += 1;
        }
        m.ewma_ms
    }

    fn record_success(&self, idx: usize, rtt_ms: f64, is_hedge: bool) {
        let rtt = rtt_ms.max(0.0);
        let mut metrics = self.metrics.lock();
        let m = &mut metrics[idx];
        m.successes += 1;
        if is_hedge {
            m.hedge_wins += 1;
        }
        m.consecutive_failures = 0;
        m.open_until = 0.0;
        m.ewma_ms = Some(match m.ewma_ms {
            None => rtt,
            Some(prev) => self.ewma_alpha * rtt + (1.0 - self.ewma_alpha) * prev,
        });
    }

    fn record_failure(&self, idx: usize) {
        let now = self.runtime.monotonic_ms();
        let mut metrics = self.metrics.lock();
        let m = &mut metrics[idx];
        m.failures += 1;
        m.consecutive_failures = m.consecutive_failures.saturating_add(1);
        if m.consecutive_failures >= self.failure_threshold {
            m.open_until = now + self.cooldown_ms as f64;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_read_arms<'a>(
        &self,
        candidates: &[usize],
        endpoint: Endpoint,
        payload: &'a Value,
        max_concurrent: usize,
        initial_is_hedge: bool,
        next_index: &mut usize,
        active_count: &mut usize,
        next_arm_id: &mut u64,
        arm_guard: &mut ArmCancelGuard,
        in_flight: &mut FuturesUnordered<ArmFuture<'a>>,
        hedge_sleep: &mut Option<Pin<Box<tokio::time::Sleep>>>,
    ) {
        let mut is_hedge = initial_is_hedge;
        while *next_index < candidates.len() {
            let cand_idx = candidates[*next_index];
            *next_index += 1;

            let arm_id = *next_arm_id;
            *next_arm_id += 1;
            let arm_token = CancellationToken::new();
            arm_guard.insert(arm_id, arm_token.clone());

            let ewma = self.record_launch(cand_idx, is_hedge);
            let started_at = self.runtime.monotonic_ms();
            let transport = Arc::clone(&self.upstreams[cand_idx].transport);

            *active_count += 1;
            in_flight.push(Box::pin(async move {
                let res = transport.request(endpoint, payload, Some(arm_token)).await;
                (arm_id, cand_idx, is_hedge, started_at, res)
            }));

            *hedge_sleep = None;
            if *active_count >= max_concurrent || *next_index >= candidates.len() {
                break;
            }
            match self.compute_hedge_delay(ewma) {
                None => break,
                Some(0) => {
                    is_hedge = true;
                    continue;
                }
                Some(ms) => {
                    *hedge_sleep = Some(Box::pin(tokio::time::sleep(Duration::from_millis(ms))));
                    break;
                }
            }
        }
    }

    async fn request_read<'a>(
        &self,
        candidates: Vec<usize>,
        endpoint: Endpoint,
        payload: &'a Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        let max_concurrent = 1usize.saturating_add(self.max_hedges);
        let mut next_index = 0usize;
        let mut active_count = 0usize;
        let mut next_arm_id = 1u64;
        let mut last_error: Option<HyperliquidError> = None;
        let mut arm_guard = ArmCancelGuard::new();
        let mut in_flight: FuturesUnordered<ArmFuture<'a>> = FuturesUnordered::new();
        let mut hedge_sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;

        self.launch_read_arms(
            &candidates,
            endpoint,
            payload,
            max_concurrent,
            false,
            &mut next_index,
            &mut active_count,
            &mut next_arm_id,
            &mut arm_guard,
            &mut in_flight,
            &mut hedge_sleep,
        );

        loop {
            enum Event {
                Aborted,
                HedgeTimer,
                ArmDone(Option<(u64, usize, bool, f64, Result<Value>)>),
            }

            let event = match (&cancel, &mut hedge_sleep) {
                (Some(tok), Some(sleep)) => {
                    tokio::select! {
                        biased;
                        _ = tok.cancelled() => Event::Aborted,
                        res = in_flight.next() => Event::ArmDone(res),
                        _ = sleep.as_mut() => Event::HedgeTimer,
                    }
                }
                (Some(tok), None) => {
                    tokio::select! {
                        biased;
                        _ = tok.cancelled() => Event::Aborted,
                        res = in_flight.next() => Event::ArmDone(res),
                    }
                }
                (None, Some(sleep)) => {
                    tokio::select! {
                        biased;
                        res = in_flight.next() => Event::ArmDone(res),
                        _ = sleep.as_mut() => Event::HedgeTimer,
                    }
                }
                (None, None) => Event::ArmDone(in_flight.next().await),
            };

            match event {
                Event::Aborted => {
                    arm_guard.cancel_all();
                    return Err(HyperliquidError::transport("Request aborted"));
                }
                Event::HedgeTimer => {
                    hedge_sleep = None;
                    self.launch_read_arms(
                        &candidates,
                        endpoint,
                        payload,
                        max_concurrent,
                        true,
                        &mut next_index,
                        &mut active_count,
                        &mut next_arm_id,
                        &mut arm_guard,
                        &mut in_flight,
                        &mut hedge_sleep,
                    );
                }
                Event::ArmDone(None) => {
                    return Err(last_error.unwrap_or_else(|| {
                        HyperliquidError::transport("HedgedTransport: all upstreams failed")
                    }));
                }
                Event::ArmDone(Some((arm_id, cand_idx, is_hedge, started_at, res))) => {
                    arm_guard.remove(arm_id);
                    active_count = active_count.saturating_sub(1);
                    match res {
                        Ok(value) => {
                            let rtt_ms = self.runtime.monotonic_ms() - started_at;
                            self.record_success(cand_idx, rtt_ms, is_hedge);
                            arm_guard.cancel_all();
                            return Ok(value);
                        }
                        Err(err) => {
                            self.record_failure(cand_idx);
                            last_error = Some(err);
                            if next_index < candidates.len() {
                                if active_count == 0 {
                                    hedge_sleep = None;
                                    self.launch_read_arms(
                                        &candidates,
                                        endpoint,
                                        payload,
                                        max_concurrent,
                                        false,
                                        &mut next_index,
                                        &mut active_count,
                                        &mut next_arm_id,
                                        &mut arm_guard,
                                        &mut in_flight,
                                        &mut hedge_sleep,
                                    );
                                }
                            } else if active_count == 0 {
                                return Err(last_error.unwrap_or_else(|| {
                                    HyperliquidError::transport(
                                        "HedgedTransport: all upstreams failed",
                                    )
                                }));
                            }
                        }
                    }
                }
            }
        }
    }

    async fn request_exchange(
        &self,
        candidates: Vec<usize>,
        raw_json: Option<String>,
        payload: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        if self.exchange_policy == ExchangePolicy::Primary
            || candidates.len() == 1
            || self.max_hedges == 0
        {
            let primary = candidates[0];
            self.record_launch(primary, false);
            let started_at = self.runtime.monotonic_ms();
            let transport = Arc::clone(&self.upstreams[primary].transport);
            let res = match raw_json {
                Some(raw) => {
                    transport
                        .request_raw_json(Endpoint::Exchange, raw, payload, cancel.clone())
                        .await
                }
                None => {
                    transport
                        .request(Endpoint::Exchange, payload, cancel.clone())
                        .await
                }
            };
            return match res {
                Ok(val) => {
                    let rtt = self.runtime.monotonic_ms() - started_at;
                    self.record_success(primary, rtt, false);
                    Ok(val)
                }
                Err(err) => {
                    if !cancel
                        .as_ref()
                        .is_some_and(CancellationToken::is_cancelled)
                    {
                        self.record_failure(primary);
                    }
                    Err(err)
                }
            };
        }

        // ExchangePolicy::Race
        let racer_count = candidates.len().min(1usize.saturating_add(self.max_hedges));
        let racers = &candidates[..racer_count];

        type RaceFuture<'a> = Pin<Box<dyn Future<Output = (u64, usize, bool, f64, Result<Value>)> + Send + 'a>>;
        let mut arm_guard = ArmCancelGuard::new();
        let mut in_flight: FuturesUnordered<RaceFuture<'_>> = FuturesUnordered::new();

        for (i, &cand_idx) in racers.iter().enumerate() {
            let is_hedge = i > 0;
            let arm_id = (i + 1) as u64;
            let arm_token = CancellationToken::new();
            arm_guard.insert(arm_id, arm_token.clone());
            self.record_launch(cand_idx, is_hedge);
            let started_at = self.runtime.monotonic_ms();
            let transport = Arc::clone(&self.upstreams[cand_idx].transport);
            let raw_clone = raw_json.clone();

            in_flight.push(Box::pin(async move {
                let res = match raw_clone {
                    Some(raw) => {
                        transport
                            .request_raw_json(Endpoint::Exchange, raw, payload, Some(arm_token))
                            .await
                    }
                    None => {
                        transport
                            .request(Endpoint::Exchange, payload, Some(arm_token))
                            .await
                    }
                };
                (arm_id, cand_idx, is_hedge, started_at, res)
            }));
        }

        let mut remaining = racers.len();
        let mut held_nonce: Option<(Value, usize, f64, bool)> = None;
        let mut last_error: Option<HyperliquidError> = None;

        loop {
            let next_done = if let Some(ref tok) = cancel {
                tokio::select! {
                    biased;
                    _ = tok.cancelled() => {
                        arm_guard.cancel_all();
                        return Err(HyperliquidError::transport("Request aborted"));
                    }
                    res = in_flight.next() => res,
                }
            } else {
                in_flight.next().await
            };

            let Some((arm_id, cand_idx, is_hedge, started_at, res)) = next_done else {
                break;
            };
            arm_guard.remove(arm_id);
            remaining = remaining.saturating_sub(1);

            match res {
                Ok(value) => {
                    let rtt_ms = self.runtime.monotonic_ms() - started_at;
                    if remaining > 0 && is_duplicate_nonce_response(&value) {
                        if held_nonce.is_none() {
                            held_nonce = Some((value, cand_idx, rtt_ms, is_hedge));
                        }
                        continue;
                    }
                    self.record_success(cand_idx, rtt_ms, is_hedge);
                    arm_guard.cancel_all();
                    return Ok(value);
                }
                Err(err) => {
                    self.record_failure(cand_idx);
                    last_error = Some(err);
                    if remaining == 0 {
                        if let Some((val, idx, rtt, is_h)) = held_nonce.take() {
                            self.record_success(idx, rtt, is_h);
                            return Ok(val);
                        }
                        return Err(last_error.unwrap_or_else(|| {
                            HyperliquidError::transport("HedgedTransport: all exchange arms failed")
                        }));
                    }
                }
            }
        }

        if let Some((val, idx, rtt, is_h)) = held_nonce {
            self.record_success(idx, rtt, is_h);
            return Ok(val);
        }
        Err(last_error.unwrap_or_else(|| {
            HyperliquidError::transport("HedgedTransport: all exchange arms failed")
        }))
    }
}

#[async_trait]
impl RequestTransport for HedgedTransport {
    #[inline]
    fn is_testnet(&self) -> bool {
        self.is_testnet
    }

    async fn request(
        &self,
        endpoint: Endpoint,
        payload: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        if cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(HyperliquidError::transport("Request aborted"));
        }
        let candidates = self.select_candidates(endpoint, payload);
        if candidates.is_empty() {
            return Err(HyperliquidError::transport(format!(
                "HedgedTransport: no upstream supports endpoint \"{}\"",
                endpoint.as_str()
            )));
        }
        match endpoint {
            Endpoint::Exchange => self.request_exchange(candidates, None, payload, cancel).await,
            Endpoint::Info | Endpoint::Explorer => {
                self.request_read(candidates, endpoint, payload, cancel)
                    .await
            }
        }
    }

    async fn request_raw_json(
        &self,
        endpoint: Endpoint,
        raw_json: String,
        payload_for_billing: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        if endpoint == Endpoint::Exchange {
            if cancel
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                return Err(HyperliquidError::transport("Request aborted"));
            }
            let candidates = self.select_candidates(endpoint, payload_for_billing);
            if candidates.is_empty() {
                return Err(HyperliquidError::transport(format!(
                    "HedgedTransport: no upstream supports endpoint \"{}\"",
                    endpoint.as_str()
                )));
            }
            return self
                .request_exchange(candidates, Some(raw_json), payload_for_billing, cancel)
                .await;
        }
        self.request(endpoint, payload_for_billing, cancel).await
    }
}

/// Detects HyperCore's duplicate/already-used nonce envelope (`{ status: "err", response: "..." }`).
fn is_duplicate_nonce_response(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    if obj.get("status").and_then(Value::as_str) != Some("err") {
        return false;
    }
    let Some(resp) = obj.get("response").and_then(Value::as_str) else {
        return false;
    };
    let lower = resp.to_ascii_lowercase();
    lower.contains("nonce") || lower.contains("already used")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::runtime::FakeRuntime;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct ScriptedTransport {
        is_testnet: bool,
        delay_ms: u64,
        fail: AtomicBool,
        response: Value,
        aborted: AtomicBool,
        runtime: Option<Arc<FakeRuntime>>,
    }

    #[async_trait]
    impl RequestTransport for ScriptedTransport {
        fn is_testnet(&self) -> bool {
            self.is_testnet
        }

        async fn request(
            &self,
            _endpoint: Endpoint,
            _payload: &Value,
            cancel: Option<CancellationToken>,
        ) -> Result<Value> {
            struct AbortObserver<'a> {
                tok: CancellationToken,
                aborted: &'a AtomicBool,
            }
            impl Drop for AbortObserver<'_> {
                fn drop(&mut self) {
                    if self.tok.is_cancelled() {
                        self.aborted.store(true, Ordering::SeqCst);
                    }
                }
            }
            if self.delay_ms > 0 {
                if let Some(tok) = cancel {
                    let _observer = AbortObserver {
                        tok: tok.clone(),
                        aborted: &self.aborted,
                    };
                    tokio::select! {
                        _ = tok.cancelled() => {
                            self.aborted.store(true, Ordering::SeqCst);
                            return Err(HyperliquidError::transport("Request aborted"));
                        }
                        _ = tokio::time::sleep(Duration::from_millis(self.delay_ms)) => {
                            if let Some(ref rt) = self.runtime {
                                rt.advance_ms(self.delay_ms as f64);
                            }
                        }
                    }
                } else {
                    tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
                    if let Some(ref rt) = self.runtime {
                        rt.advance_ms(self.delay_ms as f64);
                    }
                }
            }
            if self.fail.load(Ordering::SeqCst) {
                return Err(HyperliquidError::transport("boom"));
            }
            Ok(self.response.clone())
        }
    }

    #[test]
    fn validates_non_empty_and_matching_network() {
        assert!(matches!(
            HedgedTransport::new(vec![], HedgedTransportOptions::default()),
            Err(HyperliquidError::Validation(_))
        ));

        let main = Arc::new(ScriptedTransport {
            is_testnet: false,
            delay_ms: 0,
            fail: AtomicBool::new(false),
            response: json!({}),
            aborted: AtomicBool::new(false),
            runtime: None,
        });
        let test = Arc::new(ScriptedTransport {
            is_testnet: true,
            delay_ms: 0,
            fail: AtomicBool::new(false),
            response: json!({}),
            aborted: AtomicBool::new(false),
            runtime: None,
        });
        assert!(matches!(
            HedgedTransport::new(
                vec![
                    HedgedUpstream {
                        name: "main".into(),
                        transport: main,
                        endpoints: None,
                        info_types: None,
                    },
                    HedgedUpstream {
                        name: "test".into(),
                        transport: test,
                        endpoints: None,
                        info_types: None,
                    },
                ],
                HedgedTransportOptions::default()
            ),
            Err(HyperliquidError::Validation(_))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn hedges_slow_primary_and_aborts_loser() {
        let rt = Arc::new(FakeRuntime::default());
        let slow = Arc::new(ScriptedTransport {
            is_testnet: false,
            delay_ms: 150,
            fail: AtomicBool::new(false),
            response: json!({ "from": "slow" }),
            aborted: AtomicBool::new(false),
            runtime: Some(rt.clone()),
        });
        let fast = Arc::new(ScriptedTransport {
            is_testnet: false,
            delay_ms: 5,
            fail: AtomicBool::new(false),
            response: json!({ "from": "fast" }),
            aborted: AtomicBool::new(false),
            runtime: Some(rt.clone()),
        });

        let hedged = HedgedTransport::new(
            vec![
                HedgedUpstream {
                    name: "slow".into(),
                    transport: slow.clone(),
                    endpoints: None,
                    info_types: None,
                },
                HedgedUpstream {
                    name: "fast".into(),
                    transport: fast.clone(),
                    endpoints: None,
                    info_types: None,
                },
            ],
            HedgedTransportOptions {
                runtime: Some(rt.clone()),
                hedge_delay: HedgeDelay::Fixed(15),
                ..Default::default()
            },
        )
        .unwrap();

        let res = hedged
            .request(Endpoint::Info, &json!({ "type": "allMids" }), None)
            .await
            .unwrap();
        assert_eq!(res, json!({ "from": "fast" }));
        tokio::task::yield_now().await;
        assert!(slow.aborted.load(Ordering::SeqCst), "expected slow primary arm to be aborted");

        let stats = hedged.stats();
        assert_eq!(stats[1].hedges_triggered, 1);
        assert_eq!(stats[1].hedge_wins, 1);
        assert!(stats[1].ewma_ms.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn exchange_race_holds_duplicate_nonce_until_winner_arrives() {
        let rt = Arc::new(FakeRuntime::default());
        let dup_arm = Arc::new(ScriptedTransport {
            is_testnet: false,
            delay_ms: 5,
            fail: AtomicBool::new(false),
            response: json!({ "status": "err", "response": "Duplicate nonce already used" }),
            aborted: AtomicBool::new(false),
            runtime: Some(rt.clone()),
        });
        let win_arm = Arc::new(ScriptedTransport {
            is_testnet: false,
            delay_ms: 30,
            fail: AtomicBool::new(false),
            response: json!({ "status": "ok", "response": { "type": "order" } }),
            aborted: AtomicBool::new(false),
            runtime: Some(rt.clone()),
        });

        let hedged = HedgedTransport::new(
            vec![
                HedgedUpstream {
                    name: "dup".into(),
                    transport: dup_arm,
                    endpoints: None,
                    info_types: None,
                },
                HedgedUpstream {
                    name: "win".into(),
                    transport: win_arm,
                    endpoints: None,
                    info_types: None,
                },
            ],
            HedgedTransportOptions {
                runtime: Some(rt.clone()),
                exchange_policy: ExchangePolicy::Race,
                max_hedges: 1,
                ..Default::default()
            },
        )
        .unwrap();

        let res = hedged
            .request(Endpoint::Exchange, &json!({ "action": { "type": "order" } }), None)
            .await
            .unwrap();
        assert_eq!(res["status"], json!("ok"));
    }

    #[tokio::test(start_paused = true)]
    async fn circuit_breaker_opens_after_threshold_and_fails_over() {
        let rt = Arc::new(FakeRuntime::default());
        let primary = Arc::new(ScriptedTransport {
            is_testnet: false,
            delay_ms: 0,
            fail: AtomicBool::new(false),
            response: json!({ "from": "primary" }),
            aborted: AtomicBool::new(false),
            runtime: Some(rt.clone()),
        });
        let backup = Arc::new(ScriptedTransport {
            is_testnet: false,
            delay_ms: 15,
            fail: AtomicBool::new(false),
            response: json!({ "from": "backup" }),
            aborted: AtomicBool::new(false),
            runtime: Some(rt.clone()),
        });

        let hedged = HedgedTransport::new(
            vec![
                HedgedUpstream {
                    name: "primary".into(),
                    transport: primary.clone(),
                    endpoints: None,
                    info_types: None,
                },
                HedgedUpstream {
                    name: "backup".into(),
                    transport: backup.clone(),
                    endpoints: None,
                    info_types: None,
                },
            ],
            HedgedTransportOptions {
                runtime: Some(rt.clone()),
                hedge_delay: HedgeDelay::Disabled,
                failure_threshold: 2,
                cooldown_ms: 5_000,
                ..Default::default()
            },
        )
        .unwrap();

        // Warm up primary so it has a low EWMA (~0ms) and stays ranked ahead of backup (~15ms)
        let first = hedged
            .request(Endpoint::Info, &json!({ "type": "meta" }), None)
            .await
            .unwrap();
        assert_eq!(first, json!({ "from": "primary" }));

        // Now primary starts failing; 2 consecutive failures should open its circuit breaker
        primary.fail.store(true, Ordering::SeqCst);
        for _ in 0..2 {
            let res = hedged
                .request(Endpoint::Info, &json!({ "type": "meta" }), None)
                .await
                .unwrap();
            assert_eq!(res, json!({ "from": "backup" }));
        }

        let stats = hedged.stats();
        assert!(stats[0].circuit_open);
        assert_eq!(stats[0].failures, 2);
        assert_eq!(stats[0].requests, 3);
        assert_eq!(stats[1].successes, 2);

        // Next request skips cooling primary completely and hits backup directly
        let after_open = hedged
            .request(Endpoint::Info, &json!({ "type": "meta" }), None)
            .await
            .unwrap();
        assert_eq!(after_open, json!({ "from": "backup" }));
        let stats2 = hedged.stats();
        assert_eq!(stats2[0].requests, 3);
        assert_eq!(stats2[1].successes, 3);
    }
}
