//! Freshness-ranked info read routing with EWMA state-age scoring, monotonic watermarks,
//! delayed hedging, selection windows, and bounded rotating probes.
//!
//! Mirrors `packages/hyperliquid/src/core/routing.ts` 1:1.

use crate::core::book::MAX_SAFE_INT;
use crate::core::metrics::{SampleSummary, Samples};
use crate::errors::{HyperliquidError, Result};
use crate::transport::base::{Endpoint, RequestTransport};
use crate::transport::runtime::{Runtime, SystemRuntime};
use async_trait::async_trait;
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, StreamExt};
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Named read provider participating in [`FreshInfoTransport`].
#[derive(Clone)]
pub struct ReadProvider {
    pub name: String,
    pub transport: Arc<dyn RequestTransport>,
    /// Optional allowlist of `info` request `type`s this provider serves. `None` serves all types.
    pub info_types: Option<Vec<String>>,
}

impl ReadProvider {
    /// Construct a provider serving all `info` request types.
    pub fn new(name: impl Into<String>, transport: Arc<dyn RequestTransport>) -> Self {
        Self {
            name: name.into(),
            transport,
            info_types: None,
        }
    }

    /// Restrict this provider to the listed `info` request types.
    pub fn with_info_types(mut self, types: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.info_types = Some(types.into_iter().map(Into::into).collect());
        self
    }
}

impl std::fmt::Debug for ReadProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadProvider")
            .field("name", &self.name)
            .field("is_testnet", &self.transport.is_testnet())
            .field("info_types", &self.info_types)
            .finish()
    }
}

/// Configuration options for [`FreshInfoTransport`].
#[derive(Clone)]
pub struct FreshInfoOptions {
    /// Maximum acceptable state age in ms for versioned responses. Default: `2000`.
    pub max_age_ms: u64,
    /// Delay in ms before launching a backup hedge arm. Default: `75`.
    pub hedge_delay_ms: u64,
    /// Every Nth read also probes one rotating alternative (`0` disables probing). Default: `0`.
    pub probe_every: usize,
    /// Wait up to this many ms for an already-running fresher arm to arrive. Default: `0`.
    pub selection_window_ms: u64,
    /// Minimum monotonic interval in ms between probes across all routes. Default: `1000`.
    pub probe_interval_ms: u64,
    /// Overall request deadline in ms. Default: `5000`.
    pub timeout_ms: u64,
    /// Optional clock runtime (defaults to [`SystemRuntime::shared`]).
    pub runtime: Option<Arc<dyn Runtime>>,
}

impl Default for FreshInfoOptions {
    fn default() -> Self {
        Self {
            max_age_ms: 2000,
            hedge_delay_ms: 75,
            probe_every: 0,
            selection_window_ms: 0,
            probe_interval_ms: 1000,
            timeout_ms: 5000,
            runtime: None,
        }
    }
}

impl std::fmt::Debug for FreshInfoOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FreshInfoOptions")
            .field("max_age_ms", &self.max_age_ms)
            .field("hedge_delay_ms", &self.hedge_delay_ms)
            .field("probe_every", &self.probe_every)
            .field("selection_window_ms", &self.selection_window_ms)
            .field("probe_interval_ms", &self.probe_interval_ms)
            .field("timeout_ms", &self.timeout_ms)
            .field("has_custom_runtime", &self.runtime.is_some())
            .finish()
    }
}

/// Per-(route, provider) telemetry reported by [`FreshInfoTransport::stats`].
#[derive(Debug, Clone, PartialEq)]
pub struct FreshInfoRouteStats {
    pub route: String,
    pub source: String,
    pub rtt_ms: SampleSummary,
    pub age_ms: SampleSummary,
    pub wins: usize,
    pub errors: usize,
    pub stale: usize,
}

#[derive(Default)]
struct RouteStats {
    rtt: Samples,
    age: Samples,
    wins: usize,
    stale: usize,
    errors: usize,
    score: Option<f64>,
}

impl RouteStats {
    fn update(&mut self, score: f64) {
        self.score = Some(match self.score {
            None => score,
            Some(old) => 0.75 * old + 0.25 * score,
        });
    }
}

struct FreshInfoInner {
    routes: IndexMap<String, IndexMap<String, Arc<Mutex<RouteStats>>>>,
    latest: HashMap<String, i64>,
    latest_order: VecDeque<String>,
    counter: usize,
    cursor: usize,
    last_probe: f64,
}

impl FreshInfoInner {
    fn new() -> Self {
        Self {
            routes: IndexMap::new(),
            latest: HashMap::new(),
            latest_order: VecDeque::new(),
            counter: 0,
            cursor: 0,
            last_probe: f64::NEG_INFINITY,
        }
    }

    fn record_watermark(&mut self, key: &str, time: i64) {
        if !self.latest.contains_key(key) {
            if self.latest.len() >= 4096 {
                if let Some(oldest) = self.latest_order.pop_front() {
                    self.latest.remove(&oldest);
                }
            }
            self.latest_order.push_back(key.to_owned());
        }
        self.latest.insert(key.to_owned(), time);
    }
}

struct ArmOutcome {
    stats: Arc<Mutex<RouteStats>>,
    start_ms: f64,
    result: Result<Value>,
}

type ArmFuture = Pin<Box<dyn Future<Output = ArmOutcome> + Send>>;

struct ChosenCandidate {
    result: Value,
    time: Option<i64>,
    stats: Arc<Mutex<RouteStats>>,
}

struct EvalContext {
    inner: Arc<Mutex<FreshInfoInner>>,
    runtime: Arc<dyn Runtime>,
    versioned: bool,
    req_type: String,
    req_coin: Option<String>,
    key: String,
    max_age_ms: u64,
    timeout_ms: u64,
}

impl EvalContext {
    fn evaluate_arm(&self, outcome: ArmOutcome) -> Result<(Value, Option<i64>, Arc<Mutex<RouteStats>>)> {
        let ArmOutcome {
            stats,
            start_ms,
            result,
        } = outcome;

        let value = match result {
            Ok(v) => v,
            Err(err) => {
                let mut st = stats.lock();
                st.errors += 1;
                st.update(self.timeout_ms as f64);
                return Err(err);
            }
        };

        let rtt = self.runtime.monotonic_ms() - start_ms;
        let (has_watermark, watermark) = {
            let guard = self.inner.lock();
            match guard.latest.get(&self.key) {
                Some(&wm) => (true, wm),
                None => (false, 0),
            }
        };

        let null_book = self.req_type == "l2Book" && value.is_null() && !has_watermark;
        let time: Option<i64> = if self.versioned {
            value.get("time").and_then(|v| {
                v.as_i64()
                    .filter(|&t| t >= 0 && (t as u64) <= MAX_SAFE_INT)
            })
        } else {
            None
        };

        if self.versioned && !null_book {
            let now = self.runtime.now_ms();
            let age = time.map(|t| (i128::from(now) - i128::from(t)) as f64);
            let coin_mismatch = self.req_type == "l2Book"
                && value.get("coin").and_then(Value::as_str) != self.req_coin.as_deref();

            let mut st = stats.lock();
            st.rtt.add(rtt);
            if let Some(a) = age {
                st.age.add(a);
            }

            let invalid = match (time, age) {
                (Some(t), Some(a)) => {
                    a > self.max_age_ms as f64 || a < -1000.0 || t < watermark || coin_mismatch
                }
                _ => true,
            };

            if invalid {
                st.stale += 1;
                st.errors += 1;
                st.update(self.timeout_ms as f64);
                return Err(HyperliquidError::transport(
                    "Unusable provider timestamp or market",
                ));
            }

            st.update(age.unwrap_or(0.0).max(0.0));
            drop(st);
            Ok((value, time, stats))
        } else {
            {
                let mut st = stats.lock();
                st.rtt.add(rtt);
                st.update(rtt);
            }
            Ok((value, time, stats))
        }
    }
}

/// Rank read providers by observed state age at delivery, falling back to RTT for
/// unversioned info results.
pub struct FreshInfoTransport {
    is_testnet: bool,
    providers: Vec<ReadProvider>,
    options: FreshInfoOptions,
    runtime: Arc<dyn Runtime>,
    inner: Arc<Mutex<FreshInfoInner>>,
}

impl std::fmt::Debug for FreshInfoTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FreshInfoTransport")
            .field("is_testnet", &self.is_testnet)
            .field("providers", &self.providers)
            .field("options", &self.options)
            .finish()
    }
}

impl FreshInfoTransport {
    /// Create a new freshness-ranked info transport over distinct providers on the same network.
    pub fn new(providers: Vec<ReadProvider>, options: FreshInfoOptions) -> Result<Self> {
        if providers.is_empty() {
            return Err(HyperliquidError::validation("Expected distinct providers"));
        }
        let mut names = HashSet::with_capacity(providers.len());
        for p in &providers {
            if !names.insert(p.name.as_str()) {
                return Err(HyperliquidError::validation("Expected distinct providers"));
            }
        }
        let is_testnet = providers[0].transport.is_testnet();
        if providers
            .iter()
            .any(|p| p.transport.is_testnet() != is_testnet)
        {
            return Err(HyperliquidError::validation("Mixed networks"));
        }
        let runtime = options
            .runtime
            .clone()
            .unwrap_or_else(SystemRuntime::shared);
        Ok(Self {
            is_testnet,
            providers,
            options,
            runtime,
            inner: Arc::new(Mutex::new(FreshInfoInner::new())),
        })
    }

    /// Snapshot per-route, per-provider latency, state-age, win, error, and staleness metrics.
    pub fn stats(&self) -> Vec<FreshInfoRouteStats> {
        let inner = self.inner.lock();
        let mut out = Vec::new();
        for (route, providers) in &inner.routes {
            for (source, stats_lock) in providers {
                let s = stats_lock.lock();
                out.push(FreshInfoRouteStats {
                    route: route.clone(),
                    source: source.clone(),
                    rtt_ms: s.rtt.summary(),
                    age_ms: s.age.summary(),
                    wins: s.wins,
                    errors: s.errors,
                    stale: s.stale,
                });
            }
        }
        out
    }

    fn spawn_arm(
        &self,
        provider: Arc<dyn RequestTransport>,
        stats: Arc<Mutex<RouteStats>>,
        payload: Value,
        cancel: CancellationToken,
    ) -> ArmFuture {
        let start_ms = self.runtime.monotonic_ms();
        Box::pin(async move {
            let result = provider.request(Endpoint::Info, &payload, Some(cancel)).await;
            ArmOutcome {
                stats,
                start_ms,
                result,
            }
        })
    }

    fn commit_chosen(
        &self,
        chosen: ChosenCandidate,
        key: &str,
        max_age_ms: u64,
    ) -> Result<Value> {
        let ChosenCandidate {
            result,
            time,
            stats,
        } = chosen;

        if let Some(t) = time {
            let mut inner = self.inner.lock();
            let wm = inner.latest.get(key).copied().unwrap_or(0);
            if t < wm || (i128::from(self.runtime.now_ms()) - i128::from(t)) > i128::from(max_age_ms) {
                return Err(HyperliquidError::transport("Selected response expired"));
            }
            inner.record_watermark(key, t);
        }

        stats.lock().wins += 1;
        Ok(result)
    }
}

#[async_trait]
impl RequestTransport for FreshInfoTransport {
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

        let req_type = payload.get("type").and_then(Value::as_str);
        if endpoint != Endpoint::Info || req_type.is_none() {
            return Err(HyperliquidError::validation("Expected an info read"));
        }
        let req_type = req_type.unwrap();
        let req_coin = payload.get("coin").and_then(Value::as_str);
        let req_dex = payload.get("dex").and_then(Value::as_str);
        let req_user = payload
            .get("user")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);

        let route = serde_json::to_string(&(req_type, req_coin, req_dex))
            .unwrap_or_else(|_| format!("[\"{req_type}\",null,null]"));
        let key = serde_json::to_string(&(&route, req_user.as_deref()))
            .unwrap_or_else(|_| format!("[\"{route}\",null]"));

        let (mut candidates, probe) = {
            let mut inner = self.inner.lock();
            if !inner.routes.contains_key(&route) && inner.routes.len() >= 1024 {
                inner.routes.shift_remove_index(0);
            }
            let entries = inner.routes.entry(route.clone()).or_default();

            let mut list: Vec<(Arc<dyn RequestTransport>, Arc<Mutex<RouteStats>>, f64)> =
                Vec::new();
            for provider in &self.providers {
                let capable = provider
                    .info_types
                    .as_ref()
                    .map_or(true, |types| types.iter().any(|t| t == req_type));
                if !capable {
                    continue;
                }
                let stats = entries
                    .entry(provider.name.clone())
                    .or_insert_with(|| Arc::new(Mutex::new(RouteStats::default())))
                    .clone();
                let score = stats.lock().score.unwrap_or(f64::INFINITY);
                list.push((Arc::clone(&provider.transport), stats, score));
            }

            if list.is_empty() {
                return Err(HyperliquidError::transport("No capable provider"));
            }

            // Stable sort preserves provider order on ties.
            list.sort_by(|a, b| a.2.total_cmp(&b.2));

            let now = self.runtime.monotonic_ms();
            let probe = list.len() > 1
                && self.options.probe_every > 0
                && {
                    inner.counter += 1;
                    inner.counter % self.options.probe_every == 0
                }
                && (now - inner.last_probe >= self.options.probe_interval_ms as f64);

            if probe {
                inner.last_probe = now;
                let rot = 1 + (inner.cursor % (list.len() - 1));
                inner.cursor += 1;
                let picked = list.remove(rot);
                list.insert(1, picked);
            }

            let ordered: Vec<(Arc<dyn RequestTransport>, Arc<Mutex<RouteStats>>)> =
                list.into_iter().map(|(t, s, _)| (t, s)).collect();
            (ordered, probe)
        };

        let versioned = matches!(req_type, "l2Book" | "clearinghouseState" | "exchangeStatus");
        let max_age_ms = self.options.max_age_ms;
        let hedge_delay_ms = self.options.hedge_delay_ms;
        let selection_window_ms = self.options.selection_window_ms;
        let timeout_ms = self.options.timeout_ms;

        let eval_ctx = Arc::new(EvalContext {
            inner: Arc::clone(&self.inner),
            runtime: Arc::clone(&self.runtime),
            versioned,
            req_type: req_type.to_owned(),
            req_coin: req_coin.map(ToOwned::to_owned),
            key: key.clone(),
            max_age_ms,
            timeout_ms,
        });

        let arm_cancel = CancellationToken::new();
        let mut in_flight: FuturesUnordered<ArmFuture> = FuturesUnordered::new();
        let mut next_idx: usize = 0;

        // Launch primary arm.
        let (t0, s0) = candidates[next_idx].clone();
        next_idx += 1;
        in_flight.push(self.spawn_arm(t0, s0, payload.clone(), arm_cancel.clone()));

        let mut hedge_sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;
        if candidates.len() > 1 {
            if probe || hedge_delay_ms == 0 {
                let (t1, s1) = candidates[next_idx].clone();
                next_idx += 1;
                in_flight.push(self.spawn_arm(t1, s1, payload.clone(), arm_cancel.clone()));
            } else {
                hedge_sleep = Some(Box::pin(tokio::time::sleep(Duration::from_millis(
                    hedge_delay_ms,
                ))));
            }
        }
        // Release candidate vec references beyond what remains needed.
        let _ = &mut candidates;

        const MAX_TIMEOUT_MS: u64 = 365 * 24 * 60 * 60 * 1_000;
        let bounded_timeout = Duration::from_millis(timeout_ms.min(MAX_TIMEOUT_MS));
        let deadline_instant = tokio::time::Instant::now()
            .checked_add(bounded_timeout)
            .unwrap_or_else(tokio::time::Instant::now);
        let mut overall_deadline = Box::pin(tokio::time::sleep_until(deadline_instant));
        let mut selection_sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;
        let mut chosen: Option<ChosenCandidate> = None;

        let cancel_and_drain =
            |arm_cancel: &CancellationToken, remaining: &mut FuturesUnordered<ArmFuture>| {
                arm_cancel.cancel();
                while let Some(Some(_)) = remaining.next().now_or_never() {}
            };

        let finish_with_probe =
            |res: Result<Value>,
             mut remaining: FuturesUnordered<ArmFuture>,
             arm_cancel: CancellationToken,
             eval_ctx: Arc<EvalContext>| {
                if !probe || remaining.is_empty() || res.is_err() {
                    cancel_and_drain(&arm_cancel, &mut remaining);
                    return res;
                }
                // Drain any probe arms that are already ready synchronously so immediate
                // follow-up calls observe updated EWMA scores without scheduling jitter.
                while let Some(maybe_outcome) = remaining.next().now_or_never() {
                    match maybe_outcome {
                        Some(outcome) => {
                            if !arm_cancel.is_cancelled() {
                                let _ = eval_ctx.evaluate_arm(outcome);
                            }
                        }
                        None => break,
                    }
                }
                if remaining.is_empty() {
                    arm_cancel.cancel();
                } else {
                    // Let remaining slower probe arms finish in the background up to the original deadline.
                    tokio::spawn(async move {
                        let bg_deadline = tokio::time::sleep_until(deadline_instant);
                        tokio::pin!(bg_deadline);
                        loop {
                            tokio::select! {
                                biased;
                                _ = &mut bg_deadline => {
                                    arm_cancel.cancel();
                                    while let Some(Some(_)) = remaining.next().now_or_never() {}
                                    break;
                                }
                                maybe = remaining.next() => {
                                    match maybe {
                                        Some(outcome) => {
                                            if !arm_cancel.is_cancelled() {
                                                let _ = eval_ctx.evaluate_arm(outcome);
                                            }
                                        }
                                        None => {
                                            arm_cancel.cancel();
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    });
                }
                res
            };

        loop {
            tokio::select! {
                biased;

                _ = async {
                    match cancel.as_ref() {
                        Some(tok) => tok.cancelled().await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    cancel_and_drain(&arm_cancel, &mut in_flight);
                    return Err(HyperliquidError::transport("Request aborted"));
                }

                _ = &mut overall_deadline => {
                    if let Some(c) = chosen.take() {
                        let res = self.commit_chosen(c, &key, max_age_ms);
                        cancel_and_drain(&arm_cancel, &mut in_flight);
                        return res;
                    }
                    cancel_and_drain(&arm_cancel, &mut in_flight);
                    return Err(HyperliquidError::transport("Read timed out"));
                }

                _ = async {
                    match selection_sleep.as_mut() {
                        Some(sleep) => sleep.as_mut().await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    selection_sleep = None;
                    if let Some(c) = chosen.take() {
                        let res = self.commit_chosen(c, &key, max_age_ms);
                        return finish_with_probe(res, in_flight, arm_cancel, eval_ctx);
                    }
                }

                _ = async {
                    match hedge_sleep.as_mut() {
                        Some(sleep) => sleep.as_mut().await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    hedge_sleep = None;
                    if next_idx < candidates.len() {
                        let (t, s) = candidates[next_idx].clone();
                        next_idx += 1;
                        in_flight.push(self.spawn_arm(t, s, payload.clone(), arm_cancel.clone()));
                    }
                }

                maybe_outcome = in_flight.next(), if !in_flight.is_empty() => {
                    let Some(outcome) = maybe_outcome else {
                        continue;
                    };
                    match eval_ctx.evaluate_arm(outcome) {
                        Ok((value, time, stats)) => {
                            let replace = match &chosen {
                                None => true,
                                Some(prev) => time.unwrap_or(i64::MIN) > prev.time.unwrap_or(i64::MIN),
                            };
                            if replace {
                                chosen = Some(ChosenCandidate {
                                    result: value,
                                    time,
                                    stats,
                                });
                            }
                            if !versioned || selection_window_ms == 0 || in_flight.is_empty() {
                                let c = chosen.take().expect("chosen just populated");
                                let res = self.commit_chosen(c, &key, max_age_ms);
                                return finish_with_probe(res, in_flight, arm_cancel, eval_ctx);
                            } else if selection_sleep.is_none() {
                                selection_sleep = Some(Box::pin(tokio::time::sleep(
                                    Duration::from_millis(selection_window_ms),
                                )));
                            }
                        }
                        Err(err) => {
                            if in_flight.is_empty() {
                                hedge_sleep = None;
                                if let Some(c) = chosen.take() {
                                    let res = self.commit_chosen(c, &key, max_age_ms);
                                    return finish_with_probe(res, in_flight, arm_cancel, eval_ctx);
                                }
                                if next_idx < candidates.len() {
                                    let (t, s) = candidates[next_idx].clone();
                                    next_idx += 1;
                                    in_flight.push(self.spawn_arm(t, s, payload.clone(), arm_cancel.clone()));
                                } else {
                                    arm_cancel.cancel();
                                    return Err(err);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
