//! Native Rust Tier 1 performance benchmark suite for `bloxwap-hyperliquid`.
//!
//! Mirrors `packages/hyperliquid/tests/perf/` 1:1 in CLI flags, `schema: 1` JSON report format,
//! statistical estimators (nearest-rank percentiles, Bessel-corrected stddev, 30-entry Student-t
//! 95% RME), deterministic fixtures, and scenario names across all groups.
//!
//! Usage:
//! ```sh
//! cargo run --release --manifest-path packages/hyperliquid-rs/Cargo.toml --bin perf
//! cargo run --release --manifest-path packages/hyperliquid-rs/Cargo.toml --bin perf -- --filter signing
//! cargo run --release --manifest-path packages/hyperliquid-rs/Cargo.toml --bin perf -- --label rust --out /tmp/rust-perf.json
//! ```

use async_trait::async_trait;
use clap::Parser;
use futures_util::future::join_all;
use futures_util::task::noop_waker_ref;
use hyperliquid::actions::{
    build_order, create_order_batcher, execute_action, EnqueueOrderOptions, OrderBatcherOptions,
};
use hyperliquid::api::exchange::eip712_specs;
use hyperliquid::api::exchange::{
    ApproveAgentParams, OrderGrouping, OrderParams, OrderRequestParams, OrderType, OrderWire, Tif,
};
use hyperliquid::api::info::{ClearinghouseStateParams, L2BookParams};
use hyperliquid::api::subscription::{
    ActiveAssetCtxParams, AllMidsParams as SubAllMidsParams, BboParams, CandleParams,
    ClearinghouseStateParams as SubClearinghouseStateParams, L2BookParams as SubL2BookParams,
    L2Diff, L2LevelUpdate, SpotStateParams, TradesParams, WebData3Params,
};
use hyperliquid::core::{
    apply_l2_diff, decode_relay_frame, encode_relay_frame, snapshot, CoreBook, CoreLevel,
};
use hyperliquid::errors::{HyperliquidError, Result};
use hyperliquid::signing::{
    create_l1_action_hash_bytes, create_l1_agent_digest_bytes, create_multi_sig_digest_bytes,
    create_user_signed_digest_bytes, keccak256, sign_l1_action, sign_multi_sig_l1,
    sign_multi_sig_user_signed, CachedL1Action, NonceManager, PrivateKeyWallet, Wallet,
};
use hyperliquid::transport::{
    compress_json_for_test, is_subset, normalize_value, normalized_equals, payload_event_type,
    redact_signature, request_to_id, request_weight, response_surcharge, specificity, Endpoint,
    EventDispatcher, FakeRuntime, InfoCacheOptions, InfoCacheTransport, RawSubscriptionListener,
    RequestTransport, Runtime, SubscribeOptions, Subscription, SubscriptionListener,
    SubscriptionTransport, SystemRuntime, TokenBucketRateLimiter, WebSocketQuota,
    WebSocketQuotaOptions,
};
use hyperliquid::types::{decode_hex_fixed, Signature};
use hyperliquid::utils::{
    float_to_wire, format_price, format_size, DexSelection, MarketType, SymbolConverter,
};
use hyperliquid::{
    ExchangeClient, ExchangeConfig, ExchangeRequestOptions, ExchangeSigner, InfoClient,
    InfoRequestOptions, SubscriptionClient,
};
use indexmap::IndexMap;
use rustc_hash::FxHashMap;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::hint::black_box;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

// =============================================================================
// CLI
// =============================================================================

#[derive(Debug, Parser)]
#[command(
    name = "perf",
    about = "Native Rust Tier 1 performance benchmark suite for bloxwap-hyperliquid"
)]
struct Cli {
    /// Free-text label embedded into `meta.label` (default: "rust").
    #[arg(long, default_value = "rust")]
    label: String,

    /// Optional output path to write the `schema: 1` PerfReport JSON file.
    #[arg(long)]
    out: Option<PathBuf>,

    /// Optional substring filter matched against scenario `name` or `group`.
    #[arg(long)]
    filter: Option<String>,
}

// =============================================================================
// PerfReport JSON Schema (`schema: 1`, exact match to `_harness.ts`)
// =============================================================================

type ExtraMetrics = IndexMap<String, f64>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PerfReport {
    schema: u32,
    meta: PerfMeta,
    scenarios: Vec<ScenarioResult>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PerfMeta {
    commit: String,
    dirty: bool,
    runtime: String,
    cpu: String,
    os: String,
    date: String,
    suite_fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScenarioResult {
    name: String,
    group: String,
    description: String,
    unit: String,
    samples: usize,
    iterations: usize,
    units_per_iteration: usize,
    ns_per_unit: f64,
    units_per_sec: f64,
    min: f64,
    p50: f64,
    p75: f64,
    p99: f64,
    max: f64,
    stddev: f64,
    rme: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extra: Option<ExtraMetrics>,
}

// =============================================================================
// Statistics (exact formulas from `_harness.ts`)
// =============================================================================

/// Student's t critical values at 95% confidence, indexed by degrees of freedom (1-30).
const T_TABLE_95: [f64; 30] = [
    12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228, 2.201, 2.179, 2.16,
    2.145, 2.131, 2.12, 2.11, 2.101, 2.093, 2.086, 2.08, 2.074, 2.069, 2.064, 2.06, 2.056, 2.052,
    2.048, 2.045, 2.042,
];

/// Two-tailed t critical value at 95% confidence for `df` degrees of freedom.
#[inline]
fn t_critical_95(df: usize) -> f64 {
    if df < 1 {
        T_TABLE_95[0]
    } else if df <= 30 {
        T_TABLE_95[df - 1]
    } else {
        1.96
    }
}

/// Nearest-rank percentile of a pre-sorted slice.
#[inline]
fn percentile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let rank = ((q * sorted.len() as f64).ceil() as isize) - 1;
    let idx = rank.clamp(0, (sorted.len() - 1) as isize) as usize;
    sorted[idx]
}

#[derive(Clone)]
struct ScenarioMeta {
    name: &'static str,
    group: &'static str,
    description: String,
    unit: &'static str,
    iterations: usize,
    samples: usize,
    warmup_samples: usize,
    units_per_iteration: usize,
}

impl ScenarioMeta {
    fn new(
        name: &'static str,
        group: &'static str,
        description: impl Into<String>,
        unit: &'static str,
    ) -> Self {
        Self {
            name,
            group,
            description: description.into(),
            unit,
            iterations: 1,
            samples: 15,
            warmup_samples: 3,
            units_per_iteration: 1,
        }
    }

    fn iterations(mut self, iterations: usize) -> Self {
        self.iterations = iterations;
        self
    }

    fn samples(mut self, samples: usize) -> Self {
        self.samples = samples;
        self
    }

    fn warmup(mut self, warmup_samples: usize) -> Self {
        self.warmup_samples = warmup_samples;
        self
    }

    fn units(mut self, units_per_iteration: usize) -> Self {
        self.units_per_iteration = units_per_iteration;
        self
    }

    fn fingerprint(&self) -> String {
        let payload = json!({
            "name": self.name,
            "group": self.group,
            "description": self.description,
            "iterations": self.iterations,
            "samples": self.samples,
            "warmupSamples": self.warmup_samples,
            "unitsPerIteration": self.units_per_iteration,
            "unit": self.unit,
            "harness": "rust-tier1-v1",
        });
        let raw = serde_json::to_vec(&payload).unwrap_or_default();
        let digest = keccak256(&raw);
        hex_lower(&digest[..8])
    }
}

fn build_result(
    meta: &ScenarioMeta,
    per_unit: &[f64],
    last_extra: Option<ExtraMetrics>,
) -> ScenarioResult {
    let mut sorted = per_unit.to_vec();
    sorted.sort_by(f64::total_cmp);

    let n = per_unit.len() as f64;
    let mean = per_unit.iter().sum::<f64>() / n;
    let variance = if per_unit.len() > 1 {
        per_unit.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / ((per_unit.len() - 1) as f64)
    } else {
        0.0
    };
    let stddev = variance.sqrt();
    let stderr = stddev / n.sqrt();
    let rme = if mean > 0.0 {
        ((t_critical_95(per_unit.len().saturating_sub(1)) * stderr) / mean) * 100.0
    } else {
        0.0
    };
    let p50 = percentile(&sorted, 0.5);

    ScenarioResult {
        name: meta.name.to_owned(),
        group: meta.group.to_owned(),
        description: meta.description.clone(),
        unit: meta.unit.to_owned(),
        samples: meta.samples,
        iterations: meta.iterations,
        units_per_iteration: meta.units_per_iteration,
        ns_per_unit: p50,
        units_per_sec: if p50 > 0.0 { 1e9 / p50 } else { 0.0 },
        min: sorted[0],
        p50,
        p75: percentile(&sorted, 0.75),
        p99: percentile(&sorted, 0.99),
        max: sorted[sorted.len() - 1],
        stddev,
        rme,
        fingerprint: Some(meta.fingerprint()),
        extra: last_extra,
    }
}

/// Minimum sample floor in ns/unit so sub-nanosecond ops never produce `0.0` or `inf` units/sec.
const MIN_NS_PER_UNIT: f64 = 0.001;

fn measure_sync<Ctx, Setup, Run>(meta: &ScenarioMeta, setup: Setup, mut run: Run) -> ScenarioResult
where
    Setup: FnOnce() -> Ctx,
    Run: FnMut(&mut Ctx) -> Option<ExtraMetrics>,
{
    let mut ctx = setup();
    let denom = (meta.iterations * meta.units_per_iteration) as f64;

    for _ in 0..meta.warmup_samples {
        for _ in 0..meta.iterations {
            let _ = black_box(run(&mut ctx));
        }
    }

    let mut per_unit = Vec::with_capacity(meta.samples);
    let mut last_extra = None;
    for _ in 0..meta.samples {
        let mut sample_extra = None;
        let start = Instant::now();
        for _ in 0..meta.iterations {
            if let Some(extra) = run(&mut ctx) {
                sample_extra = Some(extra);
            }
        }
        let elapsed_ns = start.elapsed().as_nanos() as f64;
        let ns_per_unit = (elapsed_ns / denom).max(MIN_NS_PER_UNIT);
        per_unit.push(ns_per_unit);
        if sample_extra.is_some() {
            last_extra = sample_extra;
        }
    }

    build_result(meta, &per_unit, last_extra)
}

async fn measure_async<Ctx, Setup, SetupFut, Run, RunFut>(
    meta: &ScenarioMeta,
    setup: Setup,
    mut run: Run,
) -> ScenarioResult
where
    Setup: FnOnce() -> SetupFut,
    SetupFut: Future<Output = Ctx>,
    Run: FnMut(&mut Ctx) -> RunFut,
    RunFut: Future<Output = Option<ExtraMetrics>>,
{
    let mut ctx = setup().await;
    let denom = (meta.iterations * meta.units_per_iteration) as f64;

    for _ in 0..meta.warmup_samples {
        for _ in 0..meta.iterations {
            let _ = black_box(run(&mut ctx).await);
        }
    }

    let mut per_unit = Vec::with_capacity(meta.samples);
    let mut last_extra = None;
    for _ in 0..meta.samples {
        let mut sample_extra = None;
        let start = Instant::now();
        for _ in 0..meta.iterations {
            if let Some(extra) = run(&mut ctx).await {
                sample_extra = Some(extra);
            }
        }
        let elapsed_ns = start.elapsed().as_nanos() as f64;
        let ns_per_unit = (elapsed_ns / denom).max(MIN_NS_PER_UNIT);
        per_unit.push(ns_per_unit);
        if sample_extra.is_some() {
            last_extra = sample_extra;
        }
    }

    build_result(meta, &per_unit, last_extra)
}

type ScenarioBoxFn = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ScenarioResult>>>>;

struct RegisteredScenario {
    meta: ScenarioMeta,
    runner: ScenarioBoxFn,
}

fn sync_scenario<Ctx, Setup, Run>(
    meta: ScenarioMeta,
    setup: Setup,
    run: Run,
) -> RegisteredScenario
where
    Ctx: 'static,
    Setup: FnOnce() -> Ctx + 'static,
    Run: FnMut(&mut Ctx) -> Option<ExtraMetrics> + 'static,
{
    let meta_clone = meta.clone();
    RegisteredScenario {
        meta,
        runner: Box::new(move || {
            Box::pin(async move { measure_sync(&meta_clone, setup, run) })
        }),
    }
}

fn async_scenario<F, Fut>(meta: ScenarioMeta, f: F) -> RegisteredScenario
where
    F: FnOnce(ScenarioMeta) -> Fut + 'static,
    Fut: Future<Output = ScenarioResult> + 'static,
{
    let meta_clone = meta.clone();
    RegisteredScenario {
        meta,
        runner: Box::new(move || Box::pin(f(meta_clone))),
    }
}

// =============================================================================
// Formatting & Metadata (`run.ts` parity)
// =============================================================================

fn format_ns(ns: f64) -> String {
    if !ns.is_finite() {
        return "n/a".to_owned();
    }
    if ns < 1_000.0 {
        format!("{ns:.1} ns")
    } else if ns < 1_000_000.0 {
        format!("{:.2} µs", ns / 1_000.0)
    } else if ns < 1_000_000_000.0 {
        format!("{:.2} ms", ns / 1_000_000.0)
    } else {
        format!("{:.2} s", ns / 1_000_000_000.0)
    }
}

fn format_thousands(n: u64) -> String {
    let digits = n.to_string();
    let bytes = digits.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

fn format_extra_val(v: f64) -> String {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

fn render_table(results: &[ScenarioResult]) -> String {
    let mut lines = Vec::new();
    let mut groups: Vec<&str> = Vec::new();
    for r in results {
        if !groups.contains(&r.group.as_str()) {
            groups.push(r.group.as_str());
        }
    }

    for group in groups {
        let rows: Vec<&ScenarioResult> = results.iter().filter(|r| r.group == group).collect();
        lines.push(String::new());
        lines.push(format!("## {group}"));
        lines.push(String::new());

        let head = ["scenario", "per unit", "units/sec", "±rme", "extra"];
        let body: Vec<[String; 5]> = rows
            .iter()
            .map(|r| {
                let rate = if r.units_per_sec >= 1000.0 {
                    format_thousands(r.units_per_sec.round() as u64)
                } else {
                    format!("{:.1}", r.units_per_sec)
                };
                let extra = match &r.extra {
                    Some(map) => map
                        .iter()
                        .map(|(k, v)| format!("{k}={}", format_extra_val(*v)))
                        .collect::<Vec<_>>()
                        .join(" "),
                    None => String::new(),
                };
                [
                    r.name.clone(),
                    format_ns(r.ns_per_unit),
                    rate,
                    format!("{:.1}%", r.rme),
                    extra,
                ]
            })
            .collect();

        let mut widths = [0usize; 5];
        for i in 0..5 {
            widths[i] = head[i].chars().count();
            for row in &body {
                widths[i] = widths[i].max(row[i].chars().count());
            }
        }

        let pad = |cols: [&str; 5]| -> String {
            let mut s = String::new();
            for i in 0..5 {
                if i > 0 {
                    s.push_str("  ");
                }
                s.push_str(cols[i]);
                let pad_len = widths[i].saturating_sub(cols[i].chars().count());
                for _ in 0..pad_len {
                    s.push(' ');
                }
            }
            s.trim_end().to_owned()
        };

        lines.push(pad(head));
        let sep = widths
            .iter()
            .map(|&w| "-".repeat(w))
            .collect::<Vec<_>>()
            .join("  ");
        lines.push(sep);
        for row in &body {
            lines.push(pad([
                row[0].as_str(),
                row[1].as_str(),
                row[2].as_str(),
                row[3].as_str(),
                row[4].as_str(),
            ]));
        }
    }

    lines.join("\n")
}

fn cmd_stdout(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn detect_cpu() -> String {
    #[cfg(target_os = "macos")]
    if let Some(brand) = cmd_stdout("sysctl", &["-n", "machdep.cpu.brand_string"]) {
        return brand;
    }

    #[cfg(target_os = "linux")]
    if let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo") {
        for line in cpuinfo.lines() {
            if let Some(rest) = line.strip_prefix("model name") {
                if let Some((_, val)) = rest.split_once(':') {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        return trimmed.to_owned();
                    }
                }
            }
        }
    }

    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    format!("{} ({cores} cores)", std::env::consts::ARCH)
}

fn detect_runtime() -> String {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let ver = cmd_stdout("rustc", &["--version"])
        .and_then(|s| s.split_whitespace().nth(1).map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned());
    format!("rustc {ver} ({profile})")
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn suite_fingerprint() -> String {
    let src = include_str!("perf.rs");
    let digest = keccak256(src.as_bytes());
    hex_lower(&digest[..8])
}

fn collect_meta(label: &str) -> PerfMeta {
    let commit = cmd_stdout("git", &["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".to_owned());
    let dirty = cmd_stdout("git", &["status", "--porcelain"]).is_some();
    let label_opt = if label.is_empty() {
        None
    } else {
        Some(label.to_owned())
    };

    PerfMeta {
        commit,
        dirty,
        runtime: detect_runtime(),
        cpu: detect_cpu(),
        os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        date: hyperliquid::utils::time::now_rfc3339_millis(),
        suite_fingerprint: suite_fingerprint(),
        label: label_opt,
    }
}

// =============================================================================
// Deterministic Fixtures (`_fixtures.ts` & `_helpers.ts` 1:1)
// =============================================================================

const PERP_COUNT: usize = 200;
const SPOT_COUNT: usize = 150;
const BOOK_LEVELS_PER_SIDE: usize = 20;
const MIDS_COUNT: usize = 350;
const POSITION_COUNT: usize = 20;

const FIXTURE_USER: &str = "0x0000000000000000000000000000000000000001";
const TEST_PRIVATE_KEY: &str = "0x822e9959e022b78423eb653a62ea0020cd283e71a2a8133a6ff2aeffaf373cff";
const EXTRA_KEYS: [&str; 2] = [
    "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d",
    "0x5de4111afa1a4b94908f83103eb1f1706367c2e68ca870fc3fb9a804cdab365a",
];
const NONCE: u64 = 1_700_000_000_000;
const AGENT_ACTION_HASH: &str =
    "0x27015072154fc147842efc672ab345311190856b5143f4b2def65830657fb15d";
const CHECKSUMMED_ADDRESS: &str = "0x563C175E6f11582f65D6d9E360A618699DEe14a9";
const SUB_USER: &str = "0x1111111111111111111111111111111111111111";
const MULTI_SIG_USER: &str = "0x1234567890123456789012345678901234567890";

fn num2(v: f64) -> String {
    format!("{v:.2}")
}

fn num4(v: f64) -> String {
    format!("{v:.4}")
}

fn num5(v: f64) -> String {
    format!("{v:.5}")
}

fn num6(v: f64) -> String {
    format!("{v:.6}")
}

fn num8(v: f64) -> String {
    format!("{v:.8}")
}

fn perp_name(i: usize) -> String {
    match i {
        0 => "BTC".to_owned(),
        1 => "ETH".to_owned(),
        _ => format!("PERP{i}"),
    }
}

fn spot_token_name(i: usize) -> String {
    match i {
        0 => "USDC".to_owned(),
        1 => "PURR".to_owned(),
        _ => format!("TOK{i}"),
    }
}

fn meta_fixture() -> Value {
    let universe: Vec<Value> = (0..PERP_COUNT)
        .map(|i| {
            let mut m = Map::new();
            m.insert("szDecimals".to_owned(), json!(i % 6));
            m.insert("name".to_owned(), json!(perp_name(i)));
            m.insert("maxLeverage".to_owned(), json!(3 + (i % 8) * 5));
            m.insert("marginTableId".to_owned(), json!(if i % 2 == 0 { 50 } else { 51 }));
            if i % 25 == 24 {
                m.insert("isDelisted".to_owned(), json!(true));
            }
            Value::Object(m)
        })
        .collect();

    json!({
        "universe": universe,
        "marginTables": [
            [
                50,
                {
                    "description": "tiered margin, 40x",
                    "marginTiers": [
                        { "lowerBound": "0.0", "maxLeverage": 40 },
                        { "lowerBound": "3000000.0", "maxLeverage": 20 }
                    ]
                }
            ],
            [
                51,
                {
                    "description": "tiered margin, 20x",
                    "marginTiers": [
                        { "lowerBound": "0.0", "maxLeverage": 20 },
                        { "lowerBound": "1000000.0", "maxLeverage": 10 }
                    ]
                }
            ]
        ],
        "collateralToken": 0
    })
}

fn spot_meta_fixture() -> Value {
    let universe: Vec<Value> = (0..(SPOT_COUNT - 1))
        .map(|i| {
            let name = if i == 0 {
                "PURR/USDC".to_owned()
            } else {
                format!("@{i}")
            };
            json!({
                "tokens": [i + 1, 0],
                "name": name,
                "index": i,
                "isCanonical": i < 2
            })
        })
        .collect();

    let tokens: Vec<Value> = (0..SPOT_COUNT)
        .map(|i| {
            let name = spot_token_name(i);
            let evm_contract = if i % 10 == 0 {
                json!({
                    "address": format!("0x{i:040x}"),
                    "evm_extra_wei_decimals": 2
                })
            } else {
                Value::Null
            };
            let full_name = if i % 3 == 0 {
                json!(format!("{name} Token"))
            } else {
                Value::Null
            };
            json!({
                "name": name,
                "szDecimals": i % 4,
                "weiDecimals": 6 + (i % 3),
                "index": i,
                "tokenId": format!("0x{i:032x}"),
                "isCanonical": i < 2,
                "evmContract": evm_contract,
                "fullName": full_name,
                "deployerTradingFeeShare": "0.5"
            })
        })
        .collect();

    json!({
        "universe": universe,
        "tokens": tokens
    })
}

fn outcome_meta_fixture() -> Value {
    json!({
        "outcomes": [
            {
                "outcome": 220,
                "name": "BTC above 61720",
                "description": "class:priceBinary|underlying:BTC|expiry:20260608-0600|targetPrice:61720",
                "sideSpecs": [
                    { "name": "Yes", "token": 400 },
                    { "name": "No", "token": 401 }
                ],
                "quoteToken": "USDC"
            },
            {
                "outcome": 221,
                "name": "San Antonio",
                "description": "NBA finals game 3 winner",
                "sideSpecs": [
                    { "name": "Yes", "token": 402 },
                    { "name": "No", "token": 403 }
                ],
                "quoteToken": "USDC"
            },
            {
                "outcome": 222,
                "name": "Neither",
                "description": "fallback",
                "sideSpecs": [{ "name": "Yes", "token": 404 }],
                "quoteToken": "USDC"
            }
        ],
        "questions": [
            {
                "question": 30,
                "name": "BTC price",
                "description": "class:priceBucket|underlying:BTC|expiry:20260608-0600|priceThresholds:60000,70000",
                "fallbackOutcome": 222,
                "namedOutcomes": [220],
                "settledNamedOutcomes": []
            },
            {
                "question": 31,
                "name": "NBA finals game 3",
                "description": "Winner of game 3",
                "fallbackOutcome": 222,
                "namedOutcomes": [221],
                "settledNamedOutcomes": []
            }
        ]
    })
}

fn l2_book_fixture(coin: &str) -> Value {
    let side = |sign: f64| -> Vec<Value> {
        (0..BOOK_LEVELS_PER_SIDE)
            .map(|i| {
                json!({
                    "px": num2(97000.0 + sign * ((i + 1) as f64) * 0.5),
                    "sz": num5(0.05 + (i as f64) * 0.013),
                    "n": 1 + (i % 7)
                })
            })
            .collect()
    };
    json!({
        "coin": coin,
        "time": NONCE,
        "levels": [side(-1.0), side(1.0)]
    })
}

fn all_mids_fixture() -> Value {
    let mut map = Map::with_capacity(MIDS_COUNT);
    for i in 0..MIDS_COUNT {
        let coin = if i < PERP_COUNT {
            perp_name(i)
        } else {
            format!("@{}", i - PERP_COUNT)
        };
        map.insert(coin, Value::String(num4(10.0 + (i as f64) * 1.37)));
    }
    Value::Object(map)
}

fn clearinghouse_state_fixture() -> Value {
    let summary = json!({
        "accountValue": "1250000.5",
        "totalNtlPos": "3400000.25",
        "totalRawUsd": "-2150000.75",
        "totalMarginUsed": "170000.125"
    });
    let positions: Vec<Value> = (0..POSITION_COUNT)
        .map(|i| {
            let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
            let leverage = if i % 3 == 0 {
                json!({
                    "type": "isolated",
                    "value": 10,
                    "rawUsd": num2(-12500.0 - (i as f64) * 100.0)
                })
            } else {
                json!({ "type": "cross", "value": 20 })
            };
            let liq = if i % 5 == 0 {
                Value::Null
            } else {
                Value::String(num2(72000.0 + (i as f64) * 11.0))
            };
            json!({
                "type": "oneWay",
                "position": {
                    "coin": perp_name(i),
                    "szi": num4(sign * (0.5 + (i as f64) * 0.25)),
                    "leverage": leverage,
                    "entryPx": num2(96000.0 + (i as f64) * 13.5),
                    "positionValue": num2(48000.0 + (i as f64) * 250.0),
                    "unrealizedPnl": num2(sign * (125.0 + (i as f64) * 7.5)),
                    "returnOnEquity": num6(sign * 0.0125),
                    "liquidationPx": liq,
                    "marginUsed": num2(2400.0 + (i as f64) * 12.5),
                    "maxLeverage": 3 + (i % 8) * 5,
                    "cumFunding": {
                        "allTime": num4(-1250.5 + (i as f64)),
                        "sinceOpen": num4(-42.25 + (i as f64)),
                        "sinceChange": num4(-12.125 + (i as f64))
                    }
                }
            })
        })
        .collect();

    json!({
        "marginSummary": summary,
        "crossMarginSummary": summary,
        "crossMaintenanceMarginUsed": "42500.5",
        "withdrawable": "1080000.375",
        "assetPositions": positions,
        "time": NONCE
    })
}

fn meta_and_asset_ctxs_fixture() -> Value {
    let meta = meta_fixture();
    let ctxs: Vec<Value> = (0..PERP_COUNT)
        .map(|i| {
            let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
            let mid_px = if i % 17 == 16 {
                Value::Null
            } else {
                Value::String(num2(97000.5 + (i as f64) * 3.5))
            };
            let premium = if i % 19 == 18 {
                Value::Null
            } else {
                Value::String(num6(sign * 0.00025))
            };
            let impact_pxs = if i % 23 == 22 {
                Value::Null
            } else {
                json!([
                    num2(96998.0 + (i as f64) * 3.5),
                    num2(97002.0 + (i as f64) * 3.5)
                ])
            };
            json!({
                "prevDayPx": num2(96000.0 + (i as f64) * 3.5),
                "dayNtlVlm": num4(125_000_000.0 + (i as f64) * 1000.0),
                "markPx": num2(97000.0 + (i as f64) * 3.5),
                "midPx": mid_px,
                "funding": num8(sign * 0.0000125),
                "openInterest": num4(4200.0 + (i as f64)),
                "premium": premium,
                "oraclePx": num2(96999.0 + (i as f64) * 3.5),
                "impactPxs": impact_pxs,
                "dayBaseVlm": num4(1287.5 + (i as f64))
            })
        })
        .collect();
    Value::Array(vec![meta, Value::Array(ctxs)])
}

fn order_success_value() -> Value {
    json!({
        "status": "ok",
        "response": {
            "type": "order",
            "data": {
                "statuses": [{ "resting": { "oid": 1 } }]
            }
        }
    })
}

fn order_json(i: usize) -> Value {
    json!({
        "a": i % 200,
        "b": i.is_multiple_of(2),
        "p": "30000",
        "s": "0.001",
        "r": false,
        "t": { "limit": { "tif": "Gtc" } }
    })
}

fn order_action_json(count: usize) -> Value {
    let orders: Vec<Value> = (0..count).map(order_json).collect();
    json!({
        "type": "order",
        "orders": orders,
        "grouping": "na"
    })
}

fn order_param(i: usize) -> OrderParams {
    OrderParams {
        a: (i % 200) as u64,
        coin: None,
        b: i.is_multiple_of(2),
        p: "30000".to_owned(),
        s: "0.001".to_owned(),
        r: false,
        t: OrderType::Limit { tif: Tif::Gtc },
        c: None,
    }
}

fn order_request_params(count: usize) -> OrderRequestParams {
    OrderRequestParams {
        orders: (0..count).map(order_param).collect(),
        grouping: Some(OrderGrouping::Na),
        builder: None,
    }
}

fn approve_agent_action_json() -> Value {
    json!({
        "type": "approveAgent",
        "signatureChainId": "0x66eee",
        "hyperliquidChain": "Testnet",
        "agentAddress": FIXTURE_USER,
        "agentName": "Agent",
        "nonce": NONCE
    })
}

fn build_fast_asset_ctxs_frame(coin_count: usize) -> String {
    let mut ctxs = Map::with_capacity(coin_count);
    for i in 0..coin_count {
        ctxs.insert(
            format!("COIN{i}"),
            json!({
                "markPx": num4(1000.0 + (i as f64) * 1.37),
                "midPx": num4(1000.0 + (i as f64) * 1.36)
            }),
        );
    }
    let raw = serde_json::to_string(&Value::Object(ctxs)).expect("serialize fastAssetCtxs");
    let compressed = compress_json_for_test(&raw);
    serde_json::to_string(&json!({
        "channel": "fastAssetCtxs",
        "data": compressed
    }))
    .expect("serialize fastAssetCtxs envelope")
}

fn deterministic_shuffle<T>(items: &mut [T], seed: u32) {
    let mut state = seed;
    for i in (1..items.len()).rev() {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let j = (state as usize) % (i + 1);
        items.swap(i, j);
    }
}

/// Polls a pinned future once with a no-op waker so async state machines advance to their
/// first suspension point (e.g. registering into a FIFO waiter queue) without spawning a task.
fn poll_once<F: Future>(fut: &mut Pin<Box<F>>) -> Poll<F::Output> {
    let waker = noop_waker_ref();
    let mut cx = Context::from_waker(waker);
    fut.as_mut().poll(&mut cx)
}

// =============================================================================
// Shared Mocks (`_helpers.ts` parity)
// =============================================================================

/// Fixed-signature wallet that skips secp256k1 ECDSA so SDK orchestration overhead is isolated.
struct StubWallet {
    address: String,
    sig: Signature,
}

impl StubWallet {
    fn new(address: &str) -> Self {
        let hex64 = format!("0x{}", "11".repeat(32));
        Self {
            address: address.to_owned(),
            sig: Signature {
                r: hex64.clone(),
                s: hex64,
                v: 27,
            },
        }
    }
}

impl Wallet for StubWallet {
    #[inline]
    fn address(&self) -> &str {
        &self.address
    }

    #[inline]
    fn sign_digest(&self, _digest: &[u8; 32]) -> Result<Signature> {
        Ok(self.sig.clone())
    }

    #[inline]
    fn is_in_process(&self) -> bool {
        true
    }
}

/// In-memory `RequestTransport` with concurrency high-water mark and optional fixed latency.
struct MockExchangeTransport {
    delay_ms: u64,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    calls: AtomicUsize,
    response: Value,
}

impl MockExchangeTransport {
    fn new(delay_ms: u64) -> Self {
        Self {
            delay_ms,
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
            response: order_success_value(),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }

    fn max_in_flight(&self) -> usize {
        self.max_in_flight.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl RequestTransport for MockExchangeTransport {
    #[inline]
    fn is_testnet(&self) -> bool {
        true
    }

    async fn request(
        &self,
        _endpoint: Endpoint,
        _payload: &Value,
        _cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let current = self.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
        self.max_in_flight.fetch_max(current, Ordering::AcqRel);
        if self.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
        Ok(self.response.clone())
    }
}

/// Instant mock transport for `OrderBatcher` returning one resting status per order in each batch.
struct BatchOrderTransport {
    batches: AtomicUsize,
}

impl BatchOrderTransport {
    fn new() -> Self {
        Self {
            batches: AtomicUsize::new(0),
        }
    }

    fn batches(&self) -> usize {
        self.batches.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl RequestTransport for BatchOrderTransport {
    #[inline]
    fn is_testnet(&self) -> bool {
        true
    }

    async fn request(
        &self,
        _endpoint: Endpoint,
        payload: &Value,
        _cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        self.batches.fetch_add(1, Ordering::Relaxed);
        let count = payload
            .get("action")
            .and_then(|a| a.get("orders"))
            .and_then(Value::as_array)
            .map_or(1, Vec::len);
        let statuses: Vec<Value> = (0..count)
            .map(|i| json!({ "resting": { "oid": i + 1 } }))
            .collect();
        Ok(json!({
            "status": "ok",
            "response": { "type": "order", "data": { "statuses": statuses } }
        }))
    }
}

/// In-memory `RequestTransport` storing pre-serialized JSON bodies and returning raw bytes so
/// `InfoClient` deserializes directly into typed Rust structs in a single pass, mirroring TS
/// `MockInfoTransport` (`JSON.parse` per call).
struct MockInfoTransport {
    bodies: HashMap<String, bytes::Bytes>,
}

impl MockInfoTransport {
    fn new(entries: Vec<(&str, Value)>) -> Self {
        let mut bodies = HashMap::with_capacity(entries.len());
        for (kind, payload) in entries {
            let raw = serde_json::to_vec(&payload).expect("serialize info fixture");
            bodies.insert(kind.to_owned(), bytes::Bytes::from(raw));
        }
        Self { bodies }
    }
}

#[async_trait]
impl RequestTransport for MockInfoTransport {
    #[inline]
    fn is_testnet(&self) -> bool {
        false
    }

    async fn request(
        &self,
        _endpoint: Endpoint,
        payload: &Value,
        _cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        let kind = payload.get("type").and_then(Value::as_str);
        let Some(body) = kind.and_then(|k| self.bodies.get(k)) else {
            return Err(HyperliquidError::transport(format!(
                "MockInfoTransport has no payload for request type {kind:?}"
            )));
        };
        Ok(serde_json::from_slice(body)?)
    }

    async fn request_response(
        &self,
        _endpoint: Endpoint,
        payload: &Value,
        _cancel: Option<CancellationToken>,
    ) -> Result<hyperliquid::transport::base::TransportResponse> {
        let kind = payload.get("type").and_then(Value::as_str);
        let Some(body) = kind.and_then(|k| self.bodies.get(k)) else {
            return Err(HyperliquidError::transport(format!(
                "MockInfoTransport has no payload for request type {kind:?}"
            )));
        };
        Ok(hyperliquid::transport::base::TransportResponse::Bytes(
            body.clone(),
        ))
    }
}

/// In-memory HTTP-equivalent transport measuring real SDK weight billing, `TokenBucketRateLimiter`,
/// wire JSON serialization (or `request_raw_json` zero-reencode bypass), response JSON parse, and
/// post-response surcharge without OS loopback TCP latency.
struct RateLimitedMockTransport {
    is_testnet: bool,
    limiter: Option<Arc<TokenBucketRateLimiter>>,
    response_body: String,
    served: AtomicUsize,
}

impl RateLimitedMockTransport {
    fn new(
        is_testnet: bool,
        limiter: Option<Arc<TokenBucketRateLimiter>>,
        response_body: String,
    ) -> Self {
        Self {
            is_testnet,
            limiter,
            response_body,
            served: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl RequestTransport for RateLimitedMockTransport {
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
        if let Some(ref limiter) = self.limiter {
            let weight = request_weight(endpoint, payload);
            limiter.acquire(weight, cancel).await?;
        }
        let wire = serde_json::to_string(payload)?;
        black_box(wire);
        self.served.fetch_add(1, Ordering::Relaxed);
        let parsed: Value = serde_json::from_str(&self.response_body)?;
        if let Some(ref limiter) = self.limiter {
            let req_type = payload.get("type").and_then(Value::as_str);
            let surcharge = response_surcharge(endpoint, req_type, &parsed);
            if surcharge > 0.0 {
                limiter.charge(surcharge);
            }
        }
        Ok(parsed)
    }

    async fn request_raw_json(
        &self,
        endpoint: Endpoint,
        raw_json: String,
        payload_for_billing: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        if let Some(ref limiter) = self.limiter {
            let weight = request_weight(endpoint, payload_for_billing);
            limiter.acquire(weight, cancel).await?;
        }
        black_box(raw_json);
        self.served.fetch_add(1, Ordering::Relaxed);
        let parsed: Value = serde_json::from_str(&self.response_body)?;
        if let Some(ref limiter) = self.limiter {
            let req_type = payload_for_billing.get("type").and_then(Value::as_str);
            let surcharge = response_surcharge(endpoint, req_type, &parsed);
            if surcharge > 0.0 {
                limiter.charge(surcharge);
            }
        }
        Ok(parsed)
    }
}

/// In-memory `SubscriptionTransport` wired directly to `EventDispatcher`, driving the full
/// `SubscriptionClient` decode, routing, and callback pipeline without network I/O.
struct MockSubTransport {
    dispatcher: Arc<EventDispatcher>,
    transport_hits: Arc<AtomicUsize>,
    count_transport_hits: bool,
}

impl MockSubTransport {
    fn new(count_transport_hits: bool) -> (Arc<Self>, Arc<EventDispatcher>, Arc<AtomicUsize>) {
        let dispatcher = Arc::new(EventDispatcher::new());
        let transport_hits = Arc::new(AtomicUsize::new(0));
        let transport = Arc::new(Self {
            dispatcher: dispatcher.clone(),
            transport_hits: transport_hits.clone(),
            count_transport_hits,
        });
        (transport, dispatcher, transport_hits)
    }
}

#[async_trait]
impl SubscriptionTransport for MockSubTransport {
    #[inline]
    fn is_testnet(&self) -> bool {
        false
    }

    async fn subscribe(
        &self,
        channel: &str,
        payload: Value,
        listener: SubscriptionListener,
        _options: SubscribeOptions,
    ) -> Result<Subscription> {
        let event_type = payload_event_type(channel, &payload);
        let wrapped: SubscriptionListener = if self.count_transport_hits {
            let hits = self.transport_hits.clone();
            Arc::new(move |val| {
                hits.fetch_add(1, Ordering::Relaxed);
                listener(val);
            })
        } else {
            listener
        };
        let id = self.dispatcher.add_listener(&event_type, wrapped);
        let disp = self.dispatcher.clone();
        Ok(Subscription::from_sync(move || {
            disp.remove_listener(&event_type, id);
        }))
    }

    async fn subscribe_raw(
        &self,
        channel: &str,
        payload: Value,
        listener: RawSubscriptionListener,
        _options: SubscribeOptions,
    ) -> Result<Subscription> {
        let event_type = payload_event_type(channel, &payload);
        let wrapped: RawSubscriptionListener = if self.count_transport_hits {
            let hits = self.transport_hits.clone();
            Arc::new(move |raw| {
                hits.fetch_add(1, Ordering::Relaxed);
                listener(raw);
            })
        } else {
            listener
        };
        let id = self.dispatcher.add_raw_listener(&event_type, wrapped);
        let disp = self.dispatcher.clone();
        Ok(Subscription::from_sync(move || {
            disp.remove_listener(&event_type, id);
        }))
    }
}

// =============================================================================
// Group 1: signing (22 scenarios)
// =============================================================================

fn register_signing_scenarios(out: &mut Vec<RegisteredScenario>) {
    // 1 & 2: l1_action_hash_order_1 / l1_action_hash_order_100
    for count in [1usize, 100usize] {
        let name = if count == 1 {
            "signing/l1_action_hash_order_1"
        } else {
            "signing/l1_action_hash_order_100"
        };
        out.push(sync_scenario(
            ScenarioMeta::new(
                name,
                "signing",
                format!("create_l1_action_hash_bytes() over an order action with {count} order(s)"),
                "order",
            )
            .units(count)
            .iterations(if count == 1 { 2000 } else { 100 }),
            move || order_action_json(count),
            |action| {
                let hash =
                    create_l1_action_hash_bytes(black_box(action), NONCE, None, None).unwrap();
                black_box(hash);
                None
            },
        ));
    }

    // 3 & 4: l1_action_hash_order_1_wasm / l1_action_hash_order_100_wasm (native Rust vs TS WASM)
    for count in [1usize, 100usize] {
        let name = if count == 1 {
            "signing/l1_action_hash_order_1_wasm"
        } else {
            "signing/l1_action_hash_order_100_wasm"
        };
        out.push(sync_scenario(
            ScenarioMeta::new(
                name,
                "signing",
                format!(
                    "create_l1_action_hash_bytes() over an order action with {count} order(s) (native Rust vs TS WASM keccak)"
                ),
                "order",
            )
            .units(count)
            .iterations(if count == 1 { 2000 } else { 100 }),
            move || order_action_json(count),
            |action| {
                let hash =
                    create_l1_action_hash_bytes(black_box(action), NONCE, None, None).unwrap();
                black_box(hash);
                None
            },
        ));
    }

    // 5: l1_action_hash_order_100_cached (CachedL1Action with Keccak prefix checkpoint)
    out.push(sync_scenario(
        ScenarioMeta::new(
            "signing/l1_action_hash_order_100_cached",
            "signing",
            "CachedL1Action::hash_bytes() with resumable Keccak prefix checkpoint over 100 orders",
            "order",
        )
        .units(100)
        .iterations(2000),
        || {
            let action = order_action_json(100);
            let cached = CachedL1Action::new(&action).unwrap();
            assert!(
                cached.has_prefix_checkpoint(),
                "100-order action must activate Keccak prefix checkpoint"
            );
            (cached, NONCE)
        },
        |(cached, nonce)| {
            *nonce += 1;
            let hash = cached.hash_bytes(black_box(*nonce), None, None).unwrap();
            black_box(hash);
            None
        },
    ));

    // 6: l1_action_hash_with_vault_and_expiry
    out.push(sync_scenario(
        ScenarioMeta::new(
            "signing/l1_action_hash_with_vault_and_expiry",
            "signing",
            "create_l1_action_hash_bytes() with vaultAddress and expiresAfter set (longest hash preimage)",
            "hash",
        )
        .iterations(2000),
        || order_action_json(1),
        |action| {
            let hash = create_l1_action_hash_bytes(
                black_box(action),
                NONCE,
                Some(MULTI_SIG_USER),
                Some(NONCE + 60_000),
            )
            .unwrap();
            black_box(hash);
            None
        },
    ));

    // 7, 8, 9, 10: sign_l1_action_order_1, _private_key, _wasm, _100
    for (name, desc, count) in [
        (
            "signing/sign_l1_action_order_1",
            "sign_l1_action() end to end (hash + EIP-712 libsecp256k1 ECDSA) with 1 order(s)",
            1usize,
        ),
        (
            "signing/sign_l1_action_order_1_private_key",
            "sign_l1_action() with native PrivateKeyWallet (libsecp256k1); counterpart of sign_l1_action_order_1",
            1usize,
        ),
        (
            "signing/sign_l1_action_order_1_wasm",
            "sign_l1_action() with native libsecp256k1 PrivateKeyWallet (compares vs TS WASM tiny-secp256k1)",
            1usize,
        ),
        (
            "signing/sign_l1_action_order_100",
            "sign_l1_action() end to end (hash + EIP-712 libsecp256k1 ECDSA) with 100 order(s)",
            100usize,
        ),
    ] {
        out.push(sync_scenario(
            ScenarioMeta::new(name, "signing", desc, "order")
                .units(count)
                .iterations(if count == 1 { 50 } else { 10 })
                .samples(10),
            move || {
                let wallet = PrivateKeyWallet::from_hex(TEST_PRIVATE_KEY).unwrap();
                let action = order_action_json(count);
                (wallet, action)
            },
            |(wallet, action)| {
                let sig =
                    sign_l1_action(wallet, black_box(action), NONCE, None, None, true).unwrap();
                black_box(sig);
                None
            },
        ));
    }

    // 11: multisig_l1_3_signers
    out.push(sync_scenario(
        ScenarioMeta::new(
            "signing/multisig_l1_3_signers",
            "signing",
            "sign_multi_sig_l1() with 3 signers over a 1-order action (inner hashes + outer wrapper)",
            "request",
        )
        .iterations(10)
        .samples(10),
        || {
            let signers: Vec<Arc<dyn Wallet>> = vec![
                Arc::new(PrivateKeyWallet::from_hex(TEST_PRIVATE_KEY).unwrap()),
                Arc::new(PrivateKeyWallet::from_hex(EXTRA_KEYS[0]).unwrap()),
                Arc::new(PrivateKeyWallet::from_hex(EXTRA_KEYS[1]).unwrap()),
            ];
            let action = order_action_json(1);
            (signers, action)
        },
        |(signers, action)| {
            let res = sign_multi_sig_l1(
                signers,
                MULTI_SIG_USER,
                black_box(action),
                NONCE,
                None,
                None,
                "0x66eee",
                true,
            )
            .unwrap();
            black_box(res);
            None
        },
    ));

    // 12: multisig_user_signed_3_signers
    out.push(sync_scenario(
        ScenarioMeta::new(
            "signing/multisig_user_signed_3_signers",
            "signing",
            "sign_multi_sig_user_signed() with 3 signers over an approveAgent action (type injection + inner ECDSA)",
            "request",
        )
        .iterations(10)
        .samples(10),
        || {
            let signers: Vec<Arc<dyn Wallet>> = vec![
                Arc::new(PrivateKeyWallet::from_hex(TEST_PRIVATE_KEY).unwrap()),
                Arc::new(PrivateKeyWallet::from_hex(EXTRA_KEYS[0]).unwrap()),
                Arc::new(PrivateKeyWallet::from_hex(EXTRA_KEYS[1]).unwrap()),
            ];
            let action = approve_agent_action_json();
            (signers, action)
        },
        |(signers, action)| {
            let res = sign_multi_sig_user_signed(
                signers,
                MULTI_SIG_USER,
                black_box(action),
                None,
                &eip712_specs::APPROVE_AGENT,
                true,
            )
            .unwrap();
            black_box(res);
            None
        },
    ));

    // 13: multisig_user_signed_3_signers_no_ecdsa
    out.push(sync_scenario(
        ScenarioMeta::new(
            "signing/multisig_user_signed_3_signers_no_ecdsa",
            "signing",
            "sign_multi_sig_user_signed() with 3 stub signers: SDK-side multi-sig overhead without secp256k1",
            "request",
        )
        .iterations(200)
        .samples(15),
        || {
            let signers: Vec<Arc<dyn Wallet>> = vec![
                Arc::new(StubWallet::new("0x1111111111111111111111111111111111111111")),
                Arc::new(StubWallet::new("0x2222222222222222222222222222222222222222")),
                Arc::new(StubWallet::new("0x3333333333333333333333333333333333333333")),
            ];
            let action = approve_agent_action_json();
            (signers, action)
        },
        |(signers, action)| {
            let res = sign_multi_sig_user_signed(
                signers,
                MULTI_SIG_USER,
                black_box(action),
                None,
                &eip712_specs::APPROVE_AGENT,
                true,
            )
            .unwrap();
            black_box(res);
            None
        },
    ));

    // 14: multisig_l1_3_signers_no_ecdsa
    out.push(sync_scenario(
        ScenarioMeta::new(
            "signing/multisig_l1_3_signers_no_ecdsa",
            "signing",
            "sign_multi_sig_l1() with 3 stub signers over a 20-order action: SDK-side overhead without secp256k1",
            "request",
        )
        .iterations(200)
        .samples(15),
        || {
            let signers: Vec<Arc<dyn Wallet>> = vec![
                Arc::new(StubWallet::new("0x1111111111111111111111111111111111111111")),
                Arc::new(StubWallet::new("0x2222222222222222222222222222222222222222")),
                Arc::new(StubWallet::new("0x3333333333333333333333333333333333333333")),
            ];
            let action = order_action_json(20);
            (signers, action)
        },
        |(signers, action)| {
            let res = sign_multi_sig_l1(
                signers,
                MULTI_SIG_USER,
                black_box(action),
                NONCE,
                None,
                None,
                "0x66eee",
                true,
            )
            .unwrap();
            black_box(res);
            None
        },
    ));

    // 15 & 16: eip712_agent_digest / eip712_agent_digest_wasm
    for (name, desc) in [
        (
            "signing/eip712_agent_digest",
            "create_l1_agent_digest_bytes(): hand-rolled EIP-712 digest of the fixed L1 Agent message",
        ),
        (
            "signing/eip712_agent_digest_wasm",
            "create_l1_agent_digest_bytes() native Rust Keccak (compares vs TS WASM hash-wasm)",
        ),
    ] {
        out.push(sync_scenario(
            ScenarioMeta::new(name, "signing", desc, "digest").iterations(5000),
            || decode_hex_fixed::<32>(AGENT_ACTION_HASH).unwrap(),
            |hash| {
                let d = create_l1_agent_digest_bytes(black_box(hash), black_box(true));
                black_box(d);
                None
            },
        ));
    }

    // 17 & 18: eip712_multisig_digest / eip712_multisig_digest_wasm
    for (name, desc) in [
        (
            "signing/eip712_multisig_digest",
            "create_multi_sig_digest_bytes(): hand-rolled EIP-712 digest of the fixed SendMultiSig outer message",
        ),
        (
            "signing/eip712_multisig_digest_wasm",
            "create_multi_sig_digest_bytes() native Rust Keccak (compares vs TS WASM hash-wasm)",
        ),
    ] {
        out.push(sync_scenario(
            ScenarioMeta::new(name, "signing", desc, "digest").iterations(5000),
            || decode_hex_fixed::<32>(AGENT_ACTION_HASH).unwrap(),
            |hash| {
                let d = create_multi_sig_digest_bytes(
                    black_box(hash),
                    black_box(NONCE),
                    black_box("0x66eee"),
                    black_box(true),
                )
                .unwrap();
                black_box(d);
                None
            },
        ));
    }

    // 19: eip712_user_signed_digest
    out.push(sync_scenario(
        ScenarioMeta::new(
            "signing/eip712_user_signed_digest",
            "signing",
            "create_user_signed_digest_bytes(): hand-rolled EIP-712 digest of an approveAgent action",
            "digest",
        )
        .iterations(5000),
        approve_agent_action_json,
        |action| {
            let d = create_user_signed_digest_bytes(
                black_box(action),
                &eip712_specs::APPROVE_AGENT,
                black_box("0x66eee"),
            )
            .unwrap();
            black_box(d);
            None
        },
    ));

    // 20: order_e2e_no_ecdsa
    out.push(async_scenario(
        ScenarioMeta::new(
            "signing/order_e2e_no_ecdsa",
            "signing",
            "ExchangeClient::order() with a stub wallet (fixed signature): SDK shell overhead without secp256k1",
            "order",
        )
        .iterations(200)
        .samples(15),
        |meta| async move {
            measure_async(
                &meta,
                || async {
                    let transport: Arc<dyn RequestTransport> =
                        Arc::new(MockExchangeTransport::new(0));
                    let config = ExchangeConfig::new(
                        transport,
                        ExchangeSigner::single(StubWallet::new(SUB_USER)),
                    )
                    .with_nonce_manager(Arc::new(NonceManager::new()));
                    ExchangeClient::new(config).unwrap()
                },
                |client| {
                    let client = client.clone();
                    async move {
                        let resp = client.order(order_request_params(1)).await.unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));

    // 21: order_e2e_no_ecdsa_unchecked
    out.push(async_scenario(
        ScenarioMeta::new(
            "signing/order_e2e_no_ecdsa_unchecked",
            "signing",
            "ExchangeClient::order() with a stub wallet and skip_validation: true: SDK shell overhead without secp256k1 or validation",
            "order",
        )
        .iterations(200)
        .samples(15),
        |meta| async move {
            measure_async(
                &meta,
                || async {
                    let transport: Arc<dyn RequestTransport> =
                        Arc::new(MockExchangeTransport::new(0));
                    let config = ExchangeConfig::new(
                        transport,
                        ExchangeSigner::single(StubWallet::new(SUB_USER)),
                    )
                    .with_nonce_manager(Arc::new(NonceManager::new()));
                    ExchangeClient::new(config).unwrap()
                },
                |client| {
                    let client = client.clone();
                    async move {
                        let resp = client
                            .order_with_options(
                                order_request_params(1),
                                ExchangeRequestOptions::default().with_skip_validation(true),
                            )
                            .await
                            .unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));

    // 22: approve_agent_e2e_no_ecdsa
    out.push(async_scenario(
        ScenarioMeta::new(
            "signing/approve_agent_e2e_no_ecdsa",
            "signing",
            "ExchangeClient::approve_agent() with a stub wallet (fixed signature): SDK shell overhead without secp256k1",
            "request",
        )
        .iterations(200)
        .samples(15),
        |meta| async move {
            measure_async(
                &meta,
                || async {
                    let transport: Arc<dyn RequestTransport> =
                        Arc::new(MockExchangeTransport::new(0));
                    let config = ExchangeConfig::new(
                        transport,
                        ExchangeSigner::single(StubWallet::new(SUB_USER)),
                    )
                    .with_nonce_manager(Arc::new(NonceManager::new()));
                    ExchangeClient::new(config).unwrap()
                },
                |client| {
                    let client = client.clone();
                    async move {
                        let resp = client
                            .approve_agent(ApproveAgentParams {
                                agent_address: FIXTURE_USER.to_owned(),
                                agent_name: Some("Agent".to_owned()),
                            })
                            .await
                            .unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));
}

// =============================================================================
// Group 2: utils (ALL 6 exact TS names)
// =============================================================================

async fn build_symbol_lookup_context() -> (SymbolConverter, Vec<String>, Vec<String>) {
    let transport: Arc<dyn RequestTransport> = Arc::new(MockInfoTransport::new(vec![
        ("meta", meta_fixture()),
        ("spotMeta", spot_meta_fixture()),
        ("outcomeMeta", outcome_meta_fixture()),
    ]));
    let converter = SymbolConverter::create(transport, DexSelection::None)
        .await
        .expect("create SymbolConverter");

    let spot_symbols: Vec<String> = (0..100.min(SPOT_COUNT - 1))
        .map(|i| format!("{}/USDC", spot_token_name(i + 1)))
        .collect();
    let outcome_slugs = [
        "btc-above-61720-yes-jun-08-0600".to_owned(),
        "nba-finals-game-3-san-antonio-yes".to_owned(),
    ];
    let mut all_symbols: Vec<String> = (0..100.min(PERP_COUNT)).map(perp_name).collect();
    all_symbols.extend(spot_symbols.iter().cloned());
    all_symbols.extend(outcome_slugs);

    for sym in &all_symbols {
        assert!(
            converter.get_asset_id(sym).is_some(),
            "Fixture drift: SymbolConverter has no asset id for {sym:?}"
        );
    }
    for sym in &spot_symbols {
        assert!(
            converter.get_spot_pair_id(sym).is_some(),
            "Fixture drift: SymbolConverter has no spot pair id for {sym:?}"
        );
    }

    (converter, all_symbols, spot_symbols)
}

fn register_utils_scenarios(out: &mut Vec<RegisteredScenario>) {
    // 23: utils/symbol_get_asset_id
    out.push(async_scenario(
        ScenarioMeta::new(
            "utils/symbol_get_asset_id",
            "utils",
            "SymbolConverter::get_asset_id() over 202 perp, spot and outcome symbols",
            "lookup",
        )
        .units(202)
        .iterations(500),
        |meta| async move {
            let (converter, all_symbols, _) = build_symbol_lookup_context().await;
            measure_sync(
                &meta,
                || (converter, all_symbols),
                |(converter, symbols)| {
                    let mut sum: u64 = 0;
                    for sym in symbols.iter() {
                        sum = sum.wrapping_add(converter.get_asset_id(black_box(sym)).unwrap_or(0));
                    }
                    black_box(sum);
                    None
                },
            )
        },
    ));

    // 24: utils/symbol_get_sz_decimals
    out.push(async_scenario(
        ScenarioMeta::new(
            "utils/symbol_get_sz_decimals",
            "utils",
            "SymbolConverter::get_sz_decimals() over 202 perp, spot and outcome symbols",
            "lookup",
        )
        .units(202)
        .iterations(500),
        |meta| async move {
            let (converter, all_symbols, _) = build_symbol_lookup_context().await;
            measure_sync(
                &meta,
                || (converter, all_symbols),
                |(converter, symbols)| {
                    let mut sum: u32 = 0;
                    for sym in symbols.iter() {
                        sum = sum
                            .wrapping_add(converter.get_sz_decimals(black_box(sym)).unwrap_or(0));
                    }
                    black_box(sum);
                    None
                },
            )
        },
    ));

    // 25: utils/symbol_get_spot_pair_id
    out.push(async_scenario(
        ScenarioMeta::new(
            "utils/symbol_get_spot_pair_id",
            "utils",
            "SymbolConverter::get_spot_pair_id() over 100 spot symbols",
            "lookup",
        )
        .units(100)
        .iterations(500),
        |meta| async move {
            let (converter, _, spot_symbols) = build_symbol_lookup_context().await;
            measure_sync(
                &meta,
                || (converter, spot_symbols),
                |(converter, symbols)| {
                    let mut sum: usize = 0;
                    for sym in symbols.iter() {
                        sum = sum.wrapping_add(
                            converter
                                .get_spot_pair_id(black_box(sym))
                                .map_or(0, |s| s.len()),
                        );
                    }
                    black_box(sum);
                    None
                },
            )
        },
    ));

    // 26: utils/format_price
    out.push(sync_scenario(
        ScenarioMeta::new(
            "utils/format_price",
            "utils",
            "format_price() over 100 values spanning szDecimals 0-5",
            "value",
        )
        .units(100)
        .iterations(5000)
        .samples(15),
        || -> Vec<(String, u32)> {
            (0..100)
                .map(|i| {
                    (
                        format!("{}.{}", 97000 + i, (123_456_789 + i) % 1_000_000_000),
                        (i % 6) as u32,
                    )
                })
                .collect()
        },
        |inputs| {
            let mut total: usize = 0;
            for (price, sz_decimals) in inputs.iter() {
                total = total.wrapping_add(
                    format_price(black_box(price), black_box(*sz_decimals), MarketType::Perp)
                        .unwrap()
                        .len(),
                );
            }
            black_box(total);
            None
        },
    ));

    // 27: utils/format_size
    out.push(sync_scenario(
        ScenarioMeta::new(
            "utils/format_size",
            "utils",
            "format_size() over 100 values spanning szDecimals 0-5",
            "value",
        )
        .units(100)
        .iterations(5000)
        .samples(15),
        || -> Vec<(String, u32)> {
            (0..100)
                .map(|i| {
                    (
                        format!("{}.{}", 1 + i, (23_456_789 + i) % 100_000_000),
                        (i % 6) as u32,
                    )
                })
                .collect()
        },
        |inputs| {
            let mut total: usize = 0;
            for (size, sz_decimals) in inputs.iter() {
                total = total.wrapping_add(
                    format_size(black_box(size), black_box(*sz_decimals))
                        .unwrap()
                        .len(),
                );
            }
            black_box(total);
            None
        },
    ));

    // 28: utils/float_to_wire
    out.push(sync_scenario(
        ScenarioMeta::new(
            "utils/float_to_wire",
            "utils",
            "float_to_wire() over 100 wire-clean values spanning 1e-8..1e6",
            "value",
        )
        .units(100)
        .iterations(5000)
        .samples(15),
        || -> Vec<f64> {
            (0..100i32)
                .map(|i| {
                    let exp = (i % 15) - 8;
                    let magnitude = 10f64.powi(exp);
                    let raw = (1.0 + ((i % 97) as f64) / 97.0) * magnitude;
                    format!("{raw:.8}").parse::<f64>().unwrap()
                })
                .collect()
        },
        |inputs| {
            let mut total: usize = 0;
            for &val in inputs.iter() {
                total = total.wrapping_add(float_to_wire(black_box(val)).unwrap().len());
            }
            black_box(total);
            None
        },
    ));
}

// =============================================================================
// Group 3: data (ALL 7 exact TS names)
// =============================================================================

fn register_data_scenarios(out: &mut Vec<RegisteredScenario>) {
    // 29: data/parse_l2_book
    out.push(async_scenario(
        ScenarioMeta::new(
            "data/parse_l2_book",
            "data",
            format!(
                "InfoClient::l2_book() over a {BOOK_LEVELS_PER_SIDE}-level-per-side snapshot, per book level"
            ),
            "level",
        )
        .units(BOOK_LEVELS_PER_SIDE * 2)
        .iterations(200),
        |meta| async move {
            measure_async(
                &meta,
                || async {
                    let transport: Arc<dyn RequestTransport> = Arc::new(MockInfoTransport::new(
                        vec![("l2Book", l2_book_fixture("BTC"))],
                    ));
                    InfoClient::new(transport)
                },
                |client| {
                    let client = client.clone();
                    async move {
                        let resp = client
                            .l2_book(L2BookParams {
                                coin: "BTC".to_owned(),
                                n_sig_figs: None,
                                mantissa: None,
                            })
                            .await
                            .unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));

    // 30: data/parse_all_mids
    out.push(async_scenario(
        ScenarioMeta::new(
            "data/parse_all_mids",
            "data",
            format!("InfoClient::all_mids() over {MIDS_COUNT} coins, per mid"),
            "mid",
        )
        .units(MIDS_COUNT)
        .iterations(100),
        |meta| async move {
            measure_async(
                &meta,
                || async {
                    let transport: Arc<dyn RequestTransport> =
                        Arc::new(MockInfoTransport::new(vec![("allMids", all_mids_fixture())]));
                    InfoClient::new(transport)
                },
                |client| {
                    let client = client.clone();
                    async move {
                        let resp = client.all_mids(None).await.unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));

    // 31: data/parse_clearinghouse_state
    out.push(async_scenario(
        ScenarioMeta::new(
            "data/parse_clearinghouse_state",
            "data",
            format!("InfoClient::clearinghouse_state() over {POSITION_COUNT} open positions, per position"),
            "position",
        )
        .units(POSITION_COUNT)
        .iterations(100),
        |meta| async move {
            measure_async(
                &meta,
                || async {
                    let transport: Arc<dyn RequestTransport> = Arc::new(MockInfoTransport::new(
                        vec![("clearinghouseState", clearinghouse_state_fixture())],
                    ));
                    InfoClient::new(transport)
                },
                |client| {
                    let client = client.clone();
                    async move {
                        let resp = client
                            .clearinghouse_state(ClearinghouseStateParams {
                                user: FIXTURE_USER.to_owned(),
                                dex: None,
                            })
                            .await
                            .unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));

    // 32: data/info_request_validated
    out.push(async_scenario(
        ScenarioMeta::new(
            "data/info_request_validated",
            "data",
            "InfoClient::clearinghouse_state() with default validation (address check), per call",
            "request",
        )
        .iterations(5_000)
        .samples(25)
        .warmup(5),
        |meta| async move {
            measure_async(
                &meta,
                || async {
                    let transport: Arc<dyn RequestTransport> = Arc::new(MockInfoTransport::new(
                        vec![("clearinghouseState", json!({}))],
                    ));
                    InfoClient::new(transport)
                },
                |client| {
                    let client = client.clone();
                    async move {
                        let resp = client
                            .clearinghouse_state(ClearinghouseStateParams {
                                user: FIXTURE_USER.to_owned(),
                                dex: None,
                            })
                            .await
                            .unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));

    // 33: data/info_request_skip_validation
    out.push(async_scenario(
        ScenarioMeta::new(
            "data/info_request_skip_validation",
            "data",
            "InfoClient::clearinghouse_state() with skip_validation: true, per call",
            "request",
        )
        .iterations(5_000)
        .samples(25)
        .warmup(5),
        |meta| async move {
            measure_async(
                &meta,
                || async {
                    let transport: Arc<dyn RequestTransport> = Arc::new(MockInfoTransport::new(
                        vec![("clearinghouseState", json!({}))],
                    ));
                    InfoClient::new(transport)
                },
                |client| {
                    let client = client.clone();
                    async move {
                        let resp = client
                            .clearinghouse_state_with_options(
                                ClearinghouseStateParams {
                                    user: FIXTURE_USER.to_owned(),
                                    dex: None,
                                },
                                InfoRequestOptions::skip_validation(),
                            )
                            .await
                            .unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));

    // 34: data/parse_meta_and_asset_ctxs
    out.push(async_scenario(
        ScenarioMeta::new(
            "data/parse_meta_and_asset_ctxs",
            "data",
            format!("InfoClient::meta_and_asset_ctxs() over {PERP_COUNT} assets (meta + context), per asset"),
            "asset",
        )
        .units(PERP_COUNT)
        .iterations(50),
        |meta| async move {
            measure_async(
                &meta,
                || async {
                    let transport: Arc<dyn RequestTransport> = Arc::new(MockInfoTransport::new(
                        vec![("metaAndAssetCtxs", meta_and_asset_ctxs_fixture())],
                    ));
                    InfoClient::new(transport)
                },
                |client| {
                    let client = client.clone();
                    async move {
                        let resp = client.meta_and_asset_ctxs(None).await.unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));

    // 35: data/info_request_checksummed_address
    out.push(async_scenario(
        ScenarioMeta::new(
            "data/info_request_checksummed_address",
            "data",
            "InfoClient::clearinghouse_state() with a checksummed mixed-case address (lowercased by validation), per call",
            "request",
        )
        .iterations(5_000)
        .samples(25)
        .warmup(5),
        |meta| async move {
            measure_async(
                &meta,
                || async {
                    let transport: Arc<dyn RequestTransport> = Arc::new(MockInfoTransport::new(
                        vec![("clearinghouseState", json!({}))],
                    ));
                    InfoClient::new(transport)
                },
                |client| {
                    let client = client.clone();
                    async move {
                        let resp = client
                            .clearinghouse_state(ClearinghouseStateParams {
                                user: CHECKSUMMED_ADDRESS.to_owned(),
                                dex: None,
                            })
                            .await
                            .unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));
}

// =============================================================================
// Group 4: subscription (9 exact TS names)
// =============================================================================

fn user_account_frame_clearinghouse() -> String {
    const POSITIONS: usize = 10;
    let positions: Vec<Value> = (0..POSITIONS)
        .map(|i| {
            json!({
                "type": "oneWay",
                "position": {
                    "coin": format!("PERF{i}"),
                    "szi": if i % 2 == 0 { "1.5" } else { "-0.75" },
                    "leverage": { "type": "cross", "value": 20 },
                    "entryPx": format!("{}", 30_000 + i),
                    "positionValue": format!("{}", 45_000 + i * 100),
                    "unrealizedPnl": format!("{}", ((i as f64) - (POSITIONS as f64) / 2.0) * 12.5),
                    "returnOnEquity": "0.0313",
                    "liquidationPx": Value::Null,
                    "marginUsed": format!("{}", 2_250 + i * 5),
                    "maxLeverage": 25,
                    "cumFunding": { "allTime": "18.44", "sinceOpen": "-2.11", "sinceChange": "0.03" }
                }
            })
        })
        .collect();
    serde_json::to_string(&json!({
        "channel": "clearinghouseState",
        "data": {
            "dex": "",
            "user": SUB_USER,
            "clearinghouseState": {
                "marginSummary": {
                    "accountValue": "152340.77",
                    "totalNtlPos": "98450.12",
                    "totalRawUsd": "121100.55",
                    "totalMarginUsed": "4922.51"
                },
                "crossMarginSummary": {
                    "accountValue": "152340.77",
                    "totalNtlPos": "98450.12",
                    "totalRawUsd": "121100.55",
                    "totalMarginUsed": "4922.51"
                },
                "crossMaintenanceMarginUsed": "1230.63",
                "withdrawable": "147418.26",
                "assetPositions": positions,
                "time": NONCE
            }
        }
    }))
    .unwrap()
}

fn user_account_frame_spot_state() -> String {
    let balances: Vec<Value> = (0..20)
        .map(|i| {
            json!({
                "coin": if i == 0 { "USDC".to_owned() } else { format!("TOKEN{i}") },
                "token": i,
                "total": format!("{}", 1_000.0 + (i as f64) * 7.25),
                "hold": format!("{}", i % 3),
                "entryNtl": format!("{}", 900.0 + (i as f64) * 6.5)
            })
        })
        .collect();
    serde_json::to_string(&json!({
        "channel": "spotState",
        "data": {
            "user": SUB_USER,
            "spotState": { "balances": balances }
        }
    }))
    .unwrap()
}

fn user_account_frame_web_data3() -> String {
    serde_json::to_string(&json!({
        "channel": "webData3",
        "data": {
            "userState": {
                "agentAddress": Value::Null,
                "agentValidUntil": Value::Null,
                "cumLedger": "152340.77",
                "serverTime": NONCE,
                "isVault": false,
                "user": SUB_USER,
                "abstraction": "disabled"
            },
            "perpDexStates": [{ "totalVaultEquity": "0.0" }]
        }
    }))
    .unwrap()
}

fn l2_book_e2e_frame_text() -> String {
    let level = |i: usize| json!({ "px": format!("{}", 30_000 + i), "sz": "1.5", "n": i % 7 });
    let bids: Vec<Value> = (0..20).map(level).collect();
    let asks: Vec<Value> = (0..20).map(|i| level(i + 20)).collect();
    serde_json::to_string(&json!({
        "channel": "l2Book",
        "data": {
            "coin": "BTC",
            "time": NONCE,
            "levels": [bids, asks]
        }
    }))
    .unwrap()
}

fn register_subscription_scenarios(out: &mut Vec<RegisteredScenario>) {
    // 36: fast_asset_ctxs_snapshot_decompress
    out.push(async_scenario(
        ScenarioMeta::new(
            "fast_asset_ctxs_snapshot_decompress",
            "subscription",
            "End-to-end fastAssetCtxs delivery of a full 320-coin snapshot frame: base64 decode, raw inflate and JSON parse",
            "frame",
        )
        .units(100)
        .iterations(1),
        |meta| async move {
            let (transport, dispatcher, _) = MockSubTransport::new(false);
            let client = SubscriptionClient::new(transport);
            let delivered = Arc::new(AtomicUsize::new(0));
            let d = delivered.clone();
            let _sub = client
                .fast_asset_ctxs(
                    move |ev| {
                        black_box(&ev);
                        d.fetch_add(1, Ordering::Relaxed);
                    },
                    SubscribeOptions::default(),
                )
                .await
                .unwrap();
            let frame_text = build_fast_asset_ctxs_frame(320);
            // Prime thread-local `DecompressScratch` buffer once in setup (first >16 KiB frame
            // triggers a buffer-growth BufError in `SubscriptionClient::with_decompressed_bytes`
            // before capacity expands to 32 KiB).
            dispatcher.dispatch_raw_text(&frame_text);

            measure_sync(
                &meta,
                move || (_sub, dispatcher, delivered, frame_text),
                |(_sub, dispatcher, delivered, frame_text)| {
                    delivered.store(0, Ordering::Relaxed);
                    for _ in 0..100 {
                        dispatcher.dispatch_raw_text(black_box(frame_text));
                    }
                    let count = delivered.load(Ordering::Relaxed);
                    assert_eq!(count, 100);
                    let mut extra = ExtraMetrics::new();
                    extra.insert("deliveredPerTick".to_owned(), (count as f64) / 100.0);
                    Some(extra)
                },
            )
        },
    ));

    // 37: fast_asset_ctxs_delta_decompress
    out.push(async_scenario(
        ScenarioMeta::new(
            "fast_asset_ctxs_delta_decompress",
            "subscription",
            "End-to-end fastAssetCtxs delivery of a 6-coin delta frame: dominated by fixed per-frame decode overhead",
            "frame",
        )
        .units(2000)
        .iterations(1),
        |meta| async move {
            let (transport, dispatcher, _) = MockSubTransport::new(false);
            let client = SubscriptionClient::new(transport);
            let delivered = Arc::new(AtomicUsize::new(0));
            let d = delivered.clone();
            let _sub = client
                .fast_asset_ctxs(
                    move |ev| {
                        black_box(&ev);
                        d.fetch_add(1, Ordering::Relaxed);
                    },
                    SubscribeOptions::default(),
                )
                .await
                .unwrap();
            let frame_text = build_fast_asset_ctxs_frame(6);

            measure_sync(
                &meta,
                move || (_sub, dispatcher, delivered, frame_text),
                |(_sub, dispatcher, delivered, frame_text)| {
                    delivered.store(0, Ordering::Relaxed);
                    for _ in 0..2000 {
                        dispatcher.dispatch_raw_text(black_box(frame_text));
                    }
                    let count = delivered.load(Ordering::Relaxed);
                    assert_eq!(count, 2000);
                    let mut extra = ExtraMetrics::new();
                    extra.insert("deliveredPerTick".to_owned(), (count as f64) / 2000.0);
                    Some(extra)
                },
            )
        },
    ));

    // 38: subscription/l2book_dispatch_50_coins
    out.push(async_scenario(
        ScenarioMeta::new(
            "subscription/l2book_dispatch_50_coins",
            "subscription",
            "l2Book frame dispatch with 50 coin subscriptions on one channel; reports listener invocations per frame",
            "frame",
        )
        .units(500)
        .iterations(1)
        .samples(10),
        |meta| async move {
            let (transport, dispatcher, transport_hits) = MockSubTransport::new(true);
            let client = SubscriptionClient::new(transport);
            let delivered = Arc::new(AtomicUsize::new(0));
            let mut subs = Vec::with_capacity(50);
            for i in 0..50 {
                let d = delivered.clone();
                let sub = client
                    .l2_book(
                        SubL2BookParams {
                            coin: format!("PERF{i}"),
                            n_sig_figs: None,
                            mantissa: None,
                            fast: None,
                        },
                        move |ev| {
                            black_box(&ev);
                            d.fetch_add(1, Ordering::Relaxed);
                        },
                        SubscribeOptions::default(),
                    )
                    .await
                    .unwrap();
                subs.push(sub);
            }
            let frames: Vec<String> = (0..500)
                .map(|i| {
                    serde_json::to_string(&json!({
                        "channel": "l2Book",
                        "data": {
                            "coin": "PERF0",
                            "time": i,
                            "levels": [
                                [{ "px": "100", "sz": "1", "n": 1 }],
                                [{ "px": "101", "sz": "1", "n": 1 }]
                            ]
                        }
                    }))
                    .unwrap()
                })
                .collect();

            measure_sync(
                &meta,
                move || (subs, dispatcher, transport_hits, delivered, frames),
                |(_subs, dispatcher, transport_hits, delivered, frames)| {
                    transport_hits.store(0, Ordering::Relaxed);
                    delivered.store(0, Ordering::Relaxed);
                    for frame in frames.iter() {
                        dispatcher.dispatch_raw_text(black_box(frame));
                    }
                    let inv = transport_hits.load(Ordering::Relaxed);
                    let del = delivered.load(Ordering::Relaxed);
                    assert_eq!(inv, 500);
                    assert_eq!(del, 500);
                    let mut extra = ExtraMetrics::new();
                    extra.insert("invocationsPerTick".to_owned(), (inv as f64) / 500.0);
                    extra.insert("deliveredPerTick".to_owned(), (del as f64) / 500.0);
                    Some(extra)
                },
            )
        },
    ));

    // 39: subscription/l2book_frame_dispatch_e2e
    out.push(async_scenario(
        ScenarioMeta::new(
            "subscription/l2book_frame_dispatch_e2e",
            "subscription",
            "End-to-end dispatch of a raw 20-level l2Book frame: JSON text through EventDispatcher parse and routing to the subscribed listener",
            "frame",
        )
        .units(500)
        .iterations(1)
        .samples(10),
        |meta| async move {
            let (transport, dispatcher, _) = MockSubTransport::new(false);
            let client = SubscriptionClient::new(transport);
            let delivered = Arc::new(AtomicUsize::new(0));
            let d = delivered.clone();
            let _sub = client
                .l2_book(
                    SubL2BookParams {
                        coin: "BTC".to_owned(),
                        n_sig_figs: None,
                        mantissa: None,
                        fast: None,
                    },
                    move |ev| {
                        black_box(&ev);
                        d.fetch_add(1, Ordering::Relaxed);
                    },
                    SubscribeOptions::default(),
                )
                .await
                .unwrap();
            let frame_text = l2_book_e2e_frame_text();

            measure_sync(
                &meta,
                move || (_sub, dispatcher, delivered, frame_text),
                |(_sub, dispatcher, delivered, frame_text)| {
                    delivered.store(0, Ordering::Relaxed);
                    for _ in 0..500 {
                        dispatcher.dispatch_raw_text(black_box(frame_text));
                    }
                    let count = delivered.load(Ordering::Relaxed);
                    assert_eq!(count, 500);
                    let mut extra = ExtraMetrics::new();
                    extra.insert("deliveredPerTick".to_owned(), (count as f64) / 500.0);
                    Some(extra)
                },
            )
        },
    ));

    // 40: subscription/unlistened_channel_frame_dispatch_e2e
    out.push(async_scenario(
        ScenarioMeta::new(
            "subscription/unlistened_channel_frame_dispatch_e2e",
            "subscription",
            "A raw 20-level l2Book frame on a channel with no listener (only trades subscribed): zero-parse prefix skip",
            "frame",
        )
        .units(500)
        .iterations(20)
        .samples(10),
        |meta| async move {
            let (transport, dispatcher, _) = MockSubTransport::new(false);
            let client = SubscriptionClient::new(transport);
            let delivered = Arc::new(AtomicUsize::new(0));
            let d = delivered.clone();
            let _sub = client
                .trades(
                    TradesParams {
                        coin: "BTC".to_owned(),
                    },
                    move |ev| {
                        black_box(&ev);
                        d.fetch_add(1, Ordering::Relaxed);
                    },
                    SubscribeOptions::default(),
                )
                .await
                .unwrap();
            let frame_text = l2_book_e2e_frame_text();

            measure_sync(
                &meta,
                move || (_sub, dispatcher, delivered, frame_text),
                |(_sub, dispatcher, delivered, frame_text)| {
                    delivered.store(0, Ordering::Relaxed);
                    let mut sum = 0usize;
                    for _ in 0..500 {
                        sum += dispatcher.dispatch_raw_text(black_box(frame_text));
                    }
                    black_box(sum);
                    let count = delivered.load(Ordering::Relaxed);
                    assert_eq!(count, 0);
                    let mut extra = ExtraMetrics::new();
                    extra.insert("deliveredPerTick".to_owned(), 0.0);
                    Some(extra)
                },
            )
        },
    ));

    // 41: subscription/clearinghouseState_frame_dispatch_e2e
    out.push(async_scenario(
        ScenarioMeta::new(
            "subscription/clearinghouseState_frame_dispatch_e2e",
            "subscription",
            "End-to-end dispatch of a raw clearinghouseState frame (10 positions) from JSON text to the subscribed listener",
            "frame",
        )
        .units(500)
        .iterations(1)
        .samples(10),
        |meta| async move {
            let (transport, dispatcher, _) = MockSubTransport::new(false);
            let client = SubscriptionClient::new(transport);
            let delivered = Arc::new(AtomicUsize::new(0));
            let d = delivered.clone();
            let _sub = client
                .clearinghouse_state(
                    SubClearinghouseStateParams {
                        user: SUB_USER.to_owned(),
                        dex: None,
                    },
                    move |ev| {
                        black_box(&ev);
                        d.fetch_add(1, Ordering::Relaxed);
                    },
                    SubscribeOptions::default(),
                )
                .await
                .unwrap();
            let frame_text = user_account_frame_clearinghouse();

            measure_sync(
                &meta,
                move || (_sub, dispatcher, delivered, frame_text),
                |(_sub, dispatcher, delivered, frame_text)| {
                    delivered.store(0, Ordering::Relaxed);
                    for _ in 0..500 {
                        dispatcher.dispatch_raw_text(black_box(frame_text));
                    }
                    let count = delivered.load(Ordering::Relaxed);
                    assert_eq!(count, 500);
                    let mut extra = ExtraMetrics::new();
                    extra.insert("deliveredPerTick".to_owned(), (count as f64) / 500.0);
                    Some(extra)
                },
            )
        },
    ));

    // 42: subscription/spotState_frame_dispatch_e2e
    out.push(async_scenario(
        ScenarioMeta::new(
            "subscription/spotState_frame_dispatch_e2e",
            "subscription",
            "End-to-end dispatch of a raw spotState frame (20 balances) from JSON text to the subscribed listener",
            "frame",
        )
        .units(500)
        .iterations(1)
        .samples(10),
        |meta| async move {
            let (transport, dispatcher, _) = MockSubTransport::new(false);
            let client = SubscriptionClient::new(transport);
            let delivered = Arc::new(AtomicUsize::new(0));
            let d = delivered.clone();
            let _sub = client
                .spot_state(
                    SpotStateParams {
                        user: SUB_USER.to_owned(),
                        ignore_portfolio_margin: None,
                    },
                    move |ev| {
                        black_box(&ev);
                        d.fetch_add(1, Ordering::Relaxed);
                    },
                    SubscribeOptions::default(),
                )
                .await
                .unwrap();
            let frame_text = user_account_frame_spot_state();

            measure_sync(
                &meta,
                move || (_sub, dispatcher, delivered, frame_text),
                |(_sub, dispatcher, delivered, frame_text)| {
                    delivered.store(0, Ordering::Relaxed);
                    for _ in 0..500 {
                        dispatcher.dispatch_raw_text(black_box(frame_text));
                    }
                    let count = delivered.load(Ordering::Relaxed);
                    assert_eq!(count, 500);
                    let mut extra = ExtraMetrics::new();
                    extra.insert("deliveredPerTick".to_owned(), (count as f64) / 500.0);
                    Some(extra)
                },
            )
        },
    ));

    // 43: subscription/webData3_frame_dispatch_e2e
    out.push(async_scenario(
        ScenarioMeta::new(
            "subscription/webData3_frame_dispatch_e2e",
            "subscription",
            "End-to-end dispatch of a raw webData3 frame from JSON text to the subscribed listener",
            "frame",
        )
        .units(500)
        .iterations(1)
        .samples(10),
        |meta| async move {
            let (transport, dispatcher, _) = MockSubTransport::new(false);
            let client = SubscriptionClient::new(transport);
            let delivered = Arc::new(AtomicUsize::new(0));
            let d = delivered.clone();
            let _sub = client
                .web_data3(
                    WebData3Params {
                        user: SUB_USER.to_owned(),
                    },
                    move |ev| {
                        black_box(&ev);
                        d.fetch_add(1, Ordering::Relaxed);
                    },
                    SubscribeOptions::default(),
                )
                .await
                .unwrap();
            let frame_text = user_account_frame_web_data3();

            measure_sync(
                &meta,
                move || (_sub, dispatcher, delivered, frame_text),
                |(_sub, dispatcher, delivered, frame_text)| {
                    delivered.store(0, Ordering::Relaxed);
                    for _ in 0..500 {
                        dispatcher.dispatch_raw_text(black_box(frame_text));
                    }
                    let count = delivered.load(Ordering::Relaxed);
                    assert_eq!(count, 500);
                    let mut extra = ExtraMetrics::new();
                    extra.insert("deliveredPerTick".to_owned(), (count as f64) / 500.0);
                    Some(extra)
                },
            )
        },
    ));

    // 44: subscription/user_dispatch_15_users
    out.push(async_scenario(
        ScenarioMeta::new(
            "subscription/user_dispatch_15_users",
            "subscription",
            "clearinghouseState dispatch with 14 unique users on one channel (the per-IP cap); a frame for one user must run exactly one listener",
            "frame",
        )
        .units(500)
        .iterations(1)
        .samples(10),
        |meta| async move {
            let (transport, dispatcher, _) = MockSubTransport::new(false);
            let client = SubscriptionClient::new(transport);
            let delivered = Arc::new(AtomicUsize::new(0));
            let mut subs = Vec::with_capacity(14);
            for i in 0..13usize {
                let d = delivered.clone();
                let user = format!("0x{:0>40}", i + 2);
                let sub = client
                    .clearinghouse_state(
                        SubClearinghouseStateParams { user, dex: None },
                        move |ev| {
                            black_box(&ev);
                            d.fetch_add(1, Ordering::Relaxed);
                        },
                        SubscribeOptions::default(),
                    )
                    .await
                    .unwrap();
                subs.push(sub);
            }
            let d = delivered.clone();
            let target_sub = client
                .clearinghouse_state(
                    SubClearinghouseStateParams {
                        user: SUB_USER.to_owned(),
                        dex: None,
                    },
                    move |ev| {
                        black_box(&ev);
                        d.fetch_add(1, Ordering::Relaxed);
                    },
                    SubscribeOptions::default(),
                )
                .await
                .unwrap();
            subs.push(target_sub);
            let frame_text = user_account_frame_clearinghouse();

            measure_sync(
                &meta,
                move || (subs, dispatcher, delivered, frame_text),
                |(_subs, dispatcher, delivered, frame_text)| {
                    delivered.store(0, Ordering::Relaxed);
                    for _ in 0..500 {
                        dispatcher.dispatch_raw_text(black_box(frame_text));
                    }
                    let count = delivered.load(Ordering::Relaxed);
                    assert_eq!(count, 500);
                    let mut extra = ExtraMetrics::new();
                    extra.insert("deliveredPerTick".to_owned(), (count as f64) / 500.0);
                    Some(extra)
                },
            )
        },
    ));
}

// =============================================================================
// Group 5: transaction (8 exact TS names)
// =============================================================================

fn instant_exchange_client() -> ExchangeClient {
    let transport: Arc<dyn RequestTransport> = Arc::new(MockExchangeTransport::new(0));
    let config = ExchangeConfig::new(
        transport,
        ExchangeSigner::from_private_key(TEST_PRIVATE_KEY).unwrap(),
    )
    .with_nonce_manager(Arc::new(NonceManager::new()));
    ExchangeClient::new(config).unwrap()
}

fn register_transaction_scenarios(out: &mut Vec<RegisteredScenario>) {
    // 45: transaction/order_sequential
    out.push(async_scenario(
        ScenarioMeta::new(
            "transaction/order_sequential",
            "transaction",
            "ExchangeClient::order() one order at a time, 0 ms transport latency (pure SDK CPU per order)",
            "order",
        )
        .iterations(50)
        .samples(10),
        |meta| async move {
            measure_async(
                &meta,
                || async { instant_exchange_client() },
                |client| {
                    let client = client.clone();
                    async move {
                        let resp = client.order(order_request_params(1)).await.unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));

    // 46: transaction/order_sequential_private_key
    out.push(async_scenario(
        ScenarioMeta::new(
            "transaction/order_sequential_private_key",
            "transaction",
            "ExchangeClient::order() with warmed PrivateKeyWallet, one order at a time, 0 ms transport latency",
            "order",
        )
        .iterations(50)
        .samples(10),
        |meta| async move {
            measure_async(
                &meta,
                || async {
                    let client = instant_exchange_client();
                    client.warmup().await.unwrap();
                    client
                },
                |client| {
                    let client = client.clone();
                    async move {
                        let resp = client.order(order_request_params(1)).await.unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));

    // 47: transaction/order_sequential_unchecked
    out.push(async_scenario(
        ScenarioMeta::new(
            "transaction/order_sequential_unchecked",
            "transaction",
            "ExchangeClient::order() with skip_validation: true, one order at a time, 0 ms transport latency (opt-in fast path)",
            "order",
        )
        .iterations(50)
        .samples(10),
        |meta| async move {
            measure_async(
                &meta,
                || async { instant_exchange_client() },
                |client| {
                    let client = client.clone();
                    async move {
                        let resp = client
                            .order_with_options(
                                order_request_params(1),
                                ExchangeRequestOptions::default().with_skip_validation(true),
                            )
                            .await
                            .unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));

    // 48: transaction/order_batch_100
    out.push(async_scenario(
        ScenarioMeta::new(
            "transaction/order_batch_100",
            "transaction",
            "ExchangeClient::order() with 100 orders in one action, normalized per order",
            "order",
        )
        .units(100)
        .iterations(10)
        .samples(10),
        |meta| async move {
            measure_async(
                &meta,
                || async { instant_exchange_client() },
                |client| {
                    let client = client.clone();
                    async move {
                        let resp = client.order(order_request_params(100)).await.unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));

    // 49: transaction/order_100_concurrent
    out.push(async_scenario(
        ScenarioMeta::new(
            "transaction/order_100_concurrent",
            "transaction",
            "100 concurrent ExchangeClient::order() calls at 20 ms transport latency; reports peak in-flight requests",
            "order",
        )
        .units(100)
        .iterations(1)
        .samples(5)
        .warmup(1),
        |meta| async move {
            measure_async(
                &meta,
                || async {},
                |()| async {
                    const LATENCY_MS: u64 = 20;
                    const CONCURRENT_ORDERS: usize = 100;
                    let transport = Arc::new(MockExchangeTransport::new(LATENCY_MS));
                    let config = ExchangeConfig::new(
                        transport.clone(),
                        ExchangeSigner::from_private_key(TEST_PRIVATE_KEY).unwrap(),
                    )
                    .with_nonce_manager(Arc::new(NonceManager::new()));
                    let client = ExchangeClient::new(config).unwrap();

                    let futs = (0..CONCURRENT_ORDERS).map(|i| {
                        let client = client.clone();
                        async move {
                            client
                                .order(OrderRequestParams {
                                    orders: vec![order_param(i)],
                                    grouping: Some(OrderGrouping::Na),
                                    builder: None,
                                })
                                .await
                                .unwrap()
                        }
                    });
                    let results = join_all(futs).await;
                    black_box(results);

                    let max_in_flight = transport.max_in_flight();
                    let calls = transport.calls();
                    assert_eq!(
                        max_in_flight, CONCURRENT_ORDERS,
                        "Expected all {CONCURRENT_ORDERS} requests in flight concurrently, got {max_in_flight}"
                    );
                    assert_eq!(calls, CONCURRENT_ORDERS);

                    let mut extra = ExtraMetrics::new();
                    extra.insert("maxInFlight".to_owned(), max_in_flight as f64);
                    extra.insert("calls".to_owned(), calls as f64);
                    extra.insert("latencyMs".to_owned(), LATENCY_MS as f64);
                    extra.insert(
                        "rttPerOrderUs".to_owned(),
                        ((LATENCY_MS * 1000) / (CONCURRENT_ORDERS as u64)) as f64,
                    );
                    Some(extra)
                },
            )
            .await
        },
    ));

    // 50: transaction/order_100_concurrent_instant
    out.push(async_scenario(
        ScenarioMeta::new(
            "transaction/order_100_concurrent_instant",
            "transaction",
            "100 concurrent ExchangeClient::order() calls at 0 ms transport latency (SDK CPU per order under concurrency)",
            "order",
        )
        .units(100)
        .iterations(1)
        .samples(5)
        .warmup(1),
        |meta| async move {
            measure_async(
                &meta,
                || async {},
                |()| async {
                    const CONCURRENT_ORDERS: usize = 100;
                    let transport = Arc::new(MockExchangeTransport::new(0));
                    let config = ExchangeConfig::new(
                        transport.clone(),
                        ExchangeSigner::from_private_key(TEST_PRIVATE_KEY).unwrap(),
                    )
                    .with_nonce_manager(Arc::new(NonceManager::new()));
                    let client = ExchangeClient::new(config).unwrap();

                    let futs = (0..CONCURRENT_ORDERS).map(|i| {
                        let client = client.clone();
                        async move {
                            client
                                .order(OrderRequestParams {
                                    orders: vec![order_param(i)],
                                    grouping: Some(OrderGrouping::Na),
                                    builder: None,
                                })
                                .await
                                .unwrap()
                        }
                    });
                    let results = join_all(futs).await;
                    black_box(results);

                    let mut extra = ExtraMetrics::new();
                    extra.insert("maxInFlight".to_owned(), transport.max_in_flight() as f64);
                    extra.insert("calls".to_owned(), transport.calls() as f64);
                    Some(extra)
                },
            )
            .await
        },
    ));

    // 51: transaction/nonce_manager_over_capacity
    out.push(sync_scenario(
        ScenarioMeta::new(
            "transaction/nonce_manager_over_capacity",
            "transaction",
            "NonceManager::get_nonce() over 12000 distinct wallet keys (above 10k prune threshold) with frozen clock",
            "nonce",
        )
        .iterations(2000)
        .samples(20)
        .warmup(5),
        || {
            const OVER_CAPACITY_KEYS: usize = 12_000;
            let runtime: Arc<dyn Runtime> = Arc::new(FakeRuntime::new(NONCE as i64));
            let manager = NonceManager::with_config(10_000, runtime);
            let keys: Vec<String> = (0..OVER_CAPACITY_KEYS)
                .map(|i| format!("0x{i:040x}"))
                .collect();
            for key in &keys {
                let _ = manager.get_nonce(key);
            }
            assert_eq!(manager.len(), OVER_CAPACITY_KEYS);
            (manager, keys, 0usize)
        },
        |(manager, keys, next)| {
            let idx = *next % keys.len();
            *next = next.wrapping_add(1);
            let n = manager.get_nonce(black_box(&keys[idx]));
            black_box(n);
            None
        },
    ));

    // 52: transaction/prepare_request
    out.push(async_scenario(
        ScenarioMeta::new(
            "transaction/prepare_request",
            "transaction",
            "ExchangeClient::prepare_request() of a 1-order action with a stub wallet (capture path, nothing posted)",
            "prepare",
        )
        .iterations(200)
        .samples(15),
        |meta| async move {
            measure_async(
                &meta,
                || async {
                    let transport: Arc<dyn RequestTransport> =
                        Arc::new(MockExchangeTransport::new(0));
                    let config = ExchangeConfig::new(
                        transport,
                        ExchangeSigner::single(StubWallet::new(SUB_USER)),
                    )
                    .with_nonce_manager(Arc::new(NonceManager::new()));
                    ExchangeClient::new(config).unwrap()
                },
                |client| {
                    let client = client.clone();
                    async move {
                        let prepared = client
                            .prepare_request(|c| async move { c.order(order_request_params(1)).await })
                            .await
                            .unwrap();
                        black_box(prepared);
                        None
                    }
                },
            )
            .await
        },
    ));
}

// =============================================================================
// Group 6: heavy_load (4 exact TS names)
// =============================================================================

fn register_heavy_load_scenarios(out: &mut Vec<RegisteredScenario>) {
    // 53: heavy_load/ws_mixed_firehose_200_subs
    out.push(async_scenario(
        ScenarioMeta::new(
            "heavy_load/ws_mixed_firehose_200_subs",
            "heavy_load",
            "Interleaved 1000-frame mixed-channel firehose across 200 subscriptions (850 matched, 150 noise)",
            "frame",
        )
        .units(1000)
        .iterations(1)
        .samples(25)
        .warmup(6),
        |meta| async move {
            let (transport, dispatcher, _) = MockSubTransport::new(false);
            let client = SubscriptionClient::new(transport);
            let delivered = Arc::new(AtomicUsize::new(0));
            let mut subs = Vec::with_capacity(200);

            for i in 0..80usize {
                let d = delivered.clone();
                subs.push(
                    client
                        .l2_book(
                            SubL2BookParams {
                                coin: format!("COIN{i}"),
                                n_sig_figs: None,
                                mantissa: None,
                                fast: None,
                            },
                            move |ev| {
                                black_box(&ev);
                                d.fetch_add(1, Ordering::Relaxed);
                            },
                            SubscribeOptions::default(),
                        )
                        .await
                        .unwrap(),
                );
            }
            for i in 0..40usize {
                let d = delivered.clone();
                subs.push(
                    client
                        .trades(
                            TradesParams {
                                coin: format!("COIN{i}"),
                            },
                            move |ev| {
                                black_box(&ev);
                                d.fetch_add(1, Ordering::Relaxed);
                            },
                            SubscribeOptions::default(),
                        )
                        .await
                        .unwrap(),
                );
            }
            for i in 0..40usize {
                let d = delivered.clone();
                subs.push(
                    client
                        .bbo(
                            BboParams {
                                coin: format!("COIN{i}"),
                            },
                            move |ev| {
                                black_box(&ev);
                                d.fetch_add(1, Ordering::Relaxed);
                            },
                            SubscribeOptions::default(),
                        )
                        .await
                        .unwrap(),
                );
            }
            for i in 0..10usize {
                for interval in ["1m", "5m"] {
                    let d = delivered.clone();
                    subs.push(
                        client
                            .candle(
                                CandleParams {
                                    coin: format!("COIN{i}"),
                                    interval: interval.to_owned(),
                                },
                                move |ev| {
                                    black_box(&ev);
                                    d.fetch_add(1, Ordering::Relaxed);
                                },
                                SubscribeOptions::default(),
                            )
                            .await
                            .unwrap(),
                    );
                }
            }
            for i in 0..10usize {
                let d = delivered.clone();
                subs.push(
                    client
                        .active_asset_ctx(
                            ActiveAssetCtxParams {
                                coin: format!("COIN{i}"),
                            },
                            move |ev| {
                                black_box(&ev);
                                d.fetch_add(1, Ordering::Relaxed);
                            },
                            SubscribeOptions::default(),
                        )
                        .await
                        .unwrap(),
                );
            }
            let users: Vec<String> = (0..5usize).map(|i| format!("0x{:040x}", i + 1)).collect();
            for user in &users {
                let d = delivered.clone();
                subs.push(
                    client
                        .clearinghouse_state(
                            SubClearinghouseStateParams {
                                user: user.clone(),
                                dex: None,
                            },
                            move |ev| {
                                black_box(&ev);
                                d.fetch_add(1, Ordering::Relaxed);
                            },
                            SubscribeOptions::default(),
                        )
                        .await
                        .unwrap(),
                );
            }
            for user in &users[0..3] {
                let d = delivered.clone();
                subs.push(
                    client
                        .spot_state(
                            SpotStateParams {
                                user: user.clone(),
                                ignore_portfolio_margin: None,
                            },
                            move |ev| {
                                black_box(&ev);
                                d.fetch_add(1, Ordering::Relaxed);
                            },
                            SubscribeOptions::default(),
                        )
                        .await
                        .unwrap(),
                );
            }
            {
                let d = delivered.clone();
                subs.push(
                    client
                        .web_data3(
                            WebData3Params {
                                user: users[0].clone(),
                            },
                            move |ev| {
                                black_box(&ev);
                                d.fetch_add(1, Ordering::Relaxed);
                            },
                            SubscribeOptions::default(),
                        )
                        .await
                        .unwrap(),
                );
            }
            {
                let d = delivered.clone();
                subs.push(
                    client
                        .all_mids(
                            SubAllMidsParams { dex: None },
                            move |ev| {
                                black_box(&ev);
                                d.fetch_add(1, Ordering::Relaxed);
                            },
                            SubscribeOptions::default(),
                        )
                        .await
                        .unwrap(),
                );
            }
            assert_eq!(subs.len(), 200);

            let levels = json!([
                (0..10).map(|k| json!({ "px": format!("{}", 30_000 + k), "sz": "1.2", "n": 2 })).collect::<Vec<_>>(),
                (0..10).map(|k| json!({ "px": format!("{}", 30_010 + k), "sz": "1.1", "n": 2 })).collect::<Vec<_>>()
            ]);

            let mut frames = Vec::with_capacity(1000);
            let mut expected_deliveries = 0usize;
            for i in 0..1000usize {
                let slot = i % 20;
                let frame = match slot {
                    0 | 5 | 10 | 15 => {
                        expected_deliveries += 1;
                        json!({
                            "channel": "l2Book",
                            "data": { "coin": format!("COIN{}", i % 80), "time": NONCE + i as u64, "levels": levels }
                        })
                    }
                    1 | 6 | 11 => {
                        expected_deliveries += 1;
                        json!({
                            "channel": "trades",
                            "data": [{
                                "coin": format!("COIN{}", i % 40),
                                "side": "B",
                                "px": "97000",
                                "sz": "0.05",
                                "time": NONCE + i as u64,
                                "hash": "0x0",
                                "tid": i
                            }]
                        })
                    }
                    2 | 7 | 12 => {
                        expected_deliveries += 1;
                        json!({
                            "channel": "bbo",
                            "data": {
                                "coin": format!("COIN{}", i % 40),
                                "time": NONCE + i as u64,
                                "bbo": [
                                    { "px": "97000", "sz": "1", "n": 1 },
                                    { "px": "97001", "sz": "1", "n": 1 }
                                ]
                            }
                        })
                    }
                    3 | 13 => {
                        expected_deliveries += 1;
                        json!({
                            "channel": "candle",
                            "data": {
                                "t": NONCE,
                                "T": NONCE + 59_999,
                                "s": format!("COIN{}", i % 10),
                                "i": if i % 2 == 0 { "1m" } else { "5m" },
                                "o": "97000",
                                "c": "97010",
                                "h": "97020",
                                "l": "96990",
                                "v": "12.5",
                                "n": 42
                            }
                        })
                    }
                    4 => {
                        expected_deliveries += 1;
                        json!({
                            "channel": "activeAssetCtx",
                            "data": {
                                "coin": format!("COIN{}", i % 10),
                                "ctx": { "markPx": "97005", "midPx": "97004", "oraclePx": "97003" }
                            }
                        })
                    }
                    8 => {
                        expected_deliveries += 1;
                        json!({
                            "channel": "clearinghouseState",
                            "data": {
                                "dex": "",
                                "user": users[i % 5],
                                "clearinghouseState": {
                                    "assetPositions": [],
                                    "withdrawable": "1000",
                                    "time": NONCE + i as u64
                                }
                            }
                        })
                    }
                    14 => {
                        expected_deliveries += 1;
                        json!({
                            "channel": "spotState",
                            "data": {
                                "user": users[i % 3],
                                "spotState": {
                                    "balances": [{
                                        "coin": "USDC",
                                        "token": 0,
                                        "total": "1000",
                                        "hold": "0",
                                        "entryNtl": "0"
                                    }]
                                }
                            }
                        })
                    }
                    16 => {
                        expected_deliveries += 1;
                        json!({
                            "channel": "webData3",
                            "data": {
                                "userState": { "user": users[0], "serverTime": NONCE + i as u64 },
                                "perpDexStates": []
                            }
                        })
                    }
                    17 => {
                        expected_deliveries += 1;
                        json!({
                            "channel": "allMids",
                            "data": { "mids": { "BTC": "97000", "ETH": "3400", "SOL": "180" } }
                        })
                    }
                    9 => json!({
                        "channel": "orderUpdates",
                        "data": [{ "order": { "coin": "BTC", "side": "B", "limitPx": "97000", "sz": "1", "oid": i }, "status": "open" }]
                    }),
                    18 => json!({
                        "channel": "l2Book",
                        "data": { "coin": "UNSUB_COIN", "time": NONCE + i as u64, "levels": levels }
                    }),
                    _ => json!({
                        "channel": "clearinghouseState",
                        "data": {
                            "dex": "",
                            "user": "0x9999999999999999999999999999999999999999",
                            "clearinghouseState": { "assetPositions": [], "withdrawable": "0", "time": NONCE + i as u64 }
                        }
                    }),
                };
                frames.push(serde_json::to_string(&frame).unwrap());
            }
            assert_eq!(expected_deliveries, 850);

            measure_sync(
                &meta,
                move || (subs, dispatcher, delivered, frames, expected_deliveries),
                |(_subs, dispatcher, delivered, frames, expected)| {
                    delivered.store(0, Ordering::Relaxed);
                    for frame in frames.iter() {
                        dispatcher.dispatch_raw_text(black_box(frame));
                    }
                    let got = delivered.load(Ordering::Relaxed);
                    assert_eq!(got, *expected, "Expected {expected} deliveries, got {got}");
                    let mut extra = ExtraMetrics::new();
                    extra.insert("delivered".to_owned(), got as f64);
                    extra.insert("skipped".to_owned(), (frames.len() - got) as f64);
                    Some(extra)
                },
            )
        },
    ));

    // 54: heavy_load/fast_asset_ctxs_fanout_10_listeners
    out.push(async_scenario(
        ScenarioMeta::new(
            "heavy_load/fast_asset_ctxs_fanout_10_listeners",
            "heavy_load",
            "fastAssetCtxs delivery to 10 concurrent listeners across 200 mixed frames (10% 320-coin snapshots, 90% 10-coin deltas)",
            "frame",
        )
        .units(200)
        .iterations(1)
        .samples(15)
        .warmup(3),
        |meta| async move {
            const LISTENERS: usize = 10;
            const FRAMES: usize = 200;
            let (transport, dispatcher, _) = MockSubTransport::new(false);
            let client = SubscriptionClient::new(transport);
            let deliveries = Arc::new(AtomicUsize::new(0));
            let mut subs = Vec::with_capacity(LISTENERS);
            for _ in 0..LISTENERS {
                let d = deliveries.clone();
                subs.push(
                    client
                        .fast_asset_ctxs(
                            move |ev| {
                                black_box(&ev);
                                d.fetch_add(1, Ordering::Relaxed);
                            },
                            SubscribeOptions::default(),
                        )
                        .await
                        .unwrap(),
                );
            }
            let snap = build_fast_asset_ctxs_frame(320);
            let delta = build_fast_asset_ctxs_frame(10);
            // Prime thread-local `DecompressScratch` buffer once in setup before measurement.
            dispatcher.dispatch_raw_text(&snap);
            let frames: Vec<String> = (0..FRAMES)
                .map(|i| if i % 10 == 0 { snap.clone() } else { delta.clone() })
                .collect();

            measure_sync(
                &meta,
                move || (subs, dispatcher, deliveries, frames),
                |(_subs, dispatcher, deliveries, frames)| {
                    deliveries.store(0, Ordering::Relaxed);
                    for frame in frames.iter() {
                        dispatcher.dispatch_raw_text(black_box(frame));
                    }
                    let got = deliveries.load(Ordering::Relaxed);
                    assert_eq!(got, FRAMES * LISTENERS);
                    let mut extra = ExtraMetrics::new();
                    extra.insert("deliveries".to_owned(), got as f64);
                    Some(extra)
                },
            )
        },
    ));

    // 55: heavy_load/rate_limiter_contended_1000_with_aborts
    out.push(async_scenario(
        ScenarioMeta::new(
            "heavy_load/rate_limiter_contended_1000_with_aborts",
            "heavy_load",
            "TokenBucketRateLimiter with 1000 queued waiters, 300 mid-queue CancellationToken aborts (O(1) doubly-linked unlink), and full drain of 700",
            "waiter",
        )
        .units(1000)
        .iterations(3)
        .samples(25)
        .warmup(6),
        |meta| async move {
            measure_async(
                &meta,
                || async {},
                |()| async {
                    const WAITERS: usize = 1000;
                    const ABORTS: usize = 300;
                    const SERVED: usize = WAITERS - ABORTS;

                    let fake = Arc::new(FakeRuntime::default());
                    // Capacity = 700, 60_000/min = 1 token/ms; drain immediately so all 1000
                    // waiters enqueue into the doubly-linked FIFO.
                    let limiter = Arc::new(
                        TokenBucketRateLimiter::new(SERVED as f64, 60_000.0, fake.clone()).unwrap(),
                    );
                    assert!(limiter.try_acquire(SERVED as f64));

                    let mut tokens: Vec<Option<CancellationToken>> = Vec::with_capacity(WAITERS);
                    let mut futs = Vec::with_capacity(WAITERS);

                    for i in 0..WAITERS {
                        let cancel = if i % 10 < 3 {
                            Some(CancellationToken::new())
                        } else {
                            None
                        };
                        let lim = limiter.clone();
                        let cancel_clone = cancel.clone();
                        let mut fut = Box::pin(async move { lim.acquire(1.0, cancel_clone).await });
                        assert!(
                            poll_once(&mut fut).is_pending(),
                            "Waiter {i} should enqueue into WaiterQueue"
                        );
                        tokens.push(cancel);
                        futs.push(Some(fut));
                    }

                    // Abort the 299 non-head cancellable waiters in reverse order (O(1) unlink
                    // across a 700-1000-node queue).
                    let mut aborted = 0usize;
                    for i in (1..WAITERS).rev() {
                        if let Some(ref tok) = tokens[i] {
                            tok.cancel();
                            let fut = futs[i].take().unwrap();
                            assert!(fut.await.is_err());
                            aborted += 1;
                        }
                    }

                    // Advance virtual clock by 700 ms, then cancel head waiter (i=0) whose
                    // WaiterGuard::drop triggers synchronous `state.drain(700.0)` for all 700
                    // surviving waiters with zero real-time timer sleep!
                    fake.advance_ms(SERVED as f64);
                    tokens[0].as_ref().unwrap().cancel();
                    assert!(futs[0].take().unwrap().await.is_err());
                    aborted += 1;

                    let mut served = 0usize;
                    for fut in futs.into_iter().flatten() {
                        fut.await.unwrap();
                        served += 1;
                    }

                    assert_eq!(served, SERVED);
                    assert_eq!(aborted, ABORTS);
                    tokio::task::yield_now().await;

                    let mut extra = ExtraMetrics::new();
                    extra.insert("served".to_owned(), served as f64);
                    extra.insert("aborted".to_owned(), aborted as f64);
                    Some(extra)
                },
            )
            .await
        },
    ));

    // 56: heavy_load/order_batcher_burst_1000_with_aborts
    out.push(async_scenario(
        ScenarioMeta::new(
            "heavy_load/order_batcher_burst_1000_with_aborts",
            "heavy_load",
            "OrderBatcher enqueueing 1000 orders across 4 partition keys (GTC/ALO x default/vault), aborting 100 pre-dispatch, then flushing",
            "order",
        )
        .units(1000)
        .iterations(3)
        .samples(25)
        .warmup(6),
        |meta| async move {
            measure_async(
                &meta,
                || async {},
                |()| async {
                    const ORDERS: usize = 1000;
                    const ABORTS: usize = 100;
                    const VAULT_A: &str = "0x1111111111111111111111111111111111111111";

                    let runtime: Arc<dyn Runtime> = Arc::new(FakeRuntime::default());
                    let transport = Arc::new(BatchOrderTransport::new());
                    let config = ExchangeConfig::new(
                        transport.clone(),
                        ExchangeSigner::single(StubWallet::new(
                            "0x2222222222222222222222222222222222222222",
                        )),
                    )
                    .with_nonce_manager(Arc::new(NonceManager::new()));
                    let batcher = create_order_batcher(
                        config,
                        OrderBatcherOptions {
                            max_queue_size: ORDERS,
                            max_batch_size: 250,
                            flush_interval_ms: 10,
                            runtime,
                        },
                    )
                    .unwrap();

                    let mut live_futs = Vec::with_capacity(ORDERS - ABORTS);
                    let mut cancelled_futs = Vec::with_capacity(ABORTS);
                    let mut cancel_tokens = Vec::with_capacity(ABORTS);

                    // Enqueue 800 orders first (200 per partition key, below max_batch_size=250).
                    for i in 0..800usize {
                        let tif = if i % 2 == 0 { Tif::Gtc } else { Tif::Alo };
                        let vault_address = if (i >> 1) % 2 == 0 {
                            None
                        } else {
                            Some(VAULT_A.to_owned())
                        };
                        let should_abort = i % 8 == 0;
                        let cancel = if should_abort {
                            let tok = CancellationToken::new();
                            cancel_tokens.push(tok.clone());
                            Some(tok)
                        } else {
                            None
                        };
                        let fut = batcher.enqueue(
                            OrderWire {
                                a: (i % 50) as u64,
                                b: i % 2 == 0,
                                p: "30000".to_owned(),
                                s: "0.01".to_owned(),
                                r: false,
                                t: OrderType::Limit { tif },
                                c: None,
                            },
                            EnqueueOrderOptions {
                                vault_address,
                                cancel,
                                ..Default::default()
                            },
                        );
                        if should_abort {
                            cancelled_futs.push(fut);
                        } else {
                            live_futs.push(fut);
                        }
                    }

                    // Abort all 100 queued callers while queue depth is 700-800 and wait for
                    // their pre-dispatch removal tasks to complete.
                    for tok in &cancel_tokens {
                        tok.cancel();
                    }
                    let mut aborted = 0usize;
                    for fut in cancelled_futs {
                        assert!(fut.await.is_err());
                        aborted += 1;
                    }

                    // Enqueue the remaining 200 orders, then flush and await settlement.
                    for i in 800..ORDERS {
                        let tif = if i % 2 == 0 { Tif::Gtc } else { Tif::Alo };
                        let vault_address = if (i >> 1) % 2 == 0 {
                            None
                        } else {
                            Some(VAULT_A.to_owned())
                        };
                        live_futs.push(batcher.enqueue(
                            OrderWire {
                                a: (i % 50) as u64,
                                b: i % 2 == 0,
                                p: "30000".to_owned(),
                                s: "0.01".to_owned(),
                                r: false,
                                t: OrderType::Limit { tif },
                                c: None,
                            },
                            EnqueueOrderOptions {
                                vault_address,
                                ..Default::default()
                            },
                        ));
                    }

                    batcher.flush().await;
                    let mut resolved = 0usize;
                    for fut in live_futs {
                        let status = fut.await.unwrap();
                        black_box(status);
                        resolved += 1;
                    }
                    batcher.close(true).await;

                    assert_eq!(resolved, ORDERS - ABORTS);
                    assert_eq!(aborted, ABORTS);
                    assert_eq!(batcher.pending(), 0);

                    let mut extra = ExtraMetrics::new();
                    extra.insert("resolved".to_owned(), resolved as f64);
                    extra.insert("aborted".to_owned(), aborted as f64);
                    extra.insert("batches".to_owned(), transport.batches() as f64);
                    Some(extra)
                },
            )
            .await
        },
    ));
}

// =============================================================================
// Group 7: transport (7 scenarios: 5 TS exact names + 2 bonus Rust metrics)
// =============================================================================

fn register_transport_scenarios(out: &mut Vec<RegisteredScenario>) {
    let small_body = serde_json::to_string(&json!({ "BTC": "97000.0", "ETH": "3400.5" })).unwrap();
    let order_ok_body = serde_json::to_string(&order_success_value()).unwrap();

    // 57: transport/http_request
    {
        let body = small_body.clone();
        out.push(async_scenario(
            ScenarioMeta::new(
                "transport/http_request",
                "transport",
                "In-memory HTTP transport request overhead (encode + decode, no rate limiter)",
                "request",
            )
            .iterations(200)
            .samples(25),
            move |meta| async move {
                measure_async(
                    &meta,
                    move || async move {
                        let transport = Arc::new(RateLimitedMockTransport::new(false, None, body));
                        let payload = Arc::new(json!({ "type": "allMids" }));
                        (transport, payload)
                    },
                    |(transport, payload)| {
                        let transport = transport.clone();
                        let payload = payload.clone();
                        async move {
                            let resp = transport
                                .request(Endpoint::Info, &payload, None)
                                .await
                                .unwrap();
                            black_box(resp);
                            None
                        }
                    },
                )
                .await
            },
        ));
    }

    // 58: transport/http_request_rate_limited
    {
        let body = small_body.clone();
        out.push(async_scenario(
            ScenarioMeta::new(
                "transport/http_request_rate_limited",
                "transport",
                "HTTP request with TokenBucketRateLimiter enabled (weight billing + encode + decode; bucket never waits)",
                "request",
            )
            .iterations(200)
            .samples(25),
            move |meta| async move {
                measure_async(
                    &meta,
                    move || async move {
                        let limiter = Arc::new(
                            TokenBucketRateLimiter::new(
                                1_000_000_000.0,
                                1_000_000_000.0,
                                SystemRuntime::shared(),
                            )
                            .unwrap(),
                        );
                        let transport =
                            Arc::new(RateLimitedMockTransport::new(false, Some(limiter), body));
                        let payload = Arc::new(json!({ "type": "allMids" }));
                        (transport, payload)
                    },
                    |(transport, payload)| {
                        let transport = transport.clone();
                        let payload = payload.clone();
                        async move {
                            let resp = transport
                                .request(Endpoint::Info, &payload, None)
                                .await
                                .unwrap();
                            black_box(resp);
                            None
                        }
                    },
                )
                .await
            },
        ));
    }

    // 59: transport/http_request_rate_limited_large_info
    {
        let body = small_body;
        out.push(async_scenario(
            ScenarioMeta::new(
                "transport/http_request_rate_limited_large_info",
                "transport",
                "HTTP request rate-limited with a ~5 KB info body (weight billing + encode + decode)",
                "request",
            )
            .iterations(200)
            .samples(25),
            move |meta| async move {
                measure_async(
                    &meta,
                    move || async move {
                        let limiter = Arc::new(
                            TokenBucketRateLimiter::new(
                                1_000_000_000.0,
                                1_000_000_000.0,
                                SystemRuntime::shared(),
                            )
                            .unwrap(),
                        );
                        let transport =
                            Arc::new(RateLimitedMockTransport::new(false, Some(limiter), body));
                        let filter: Vec<Value> = (0..100usize)
                            .map(|i| json!({ "coin": format!("COIN{i}"), "tid": i * 1_000_003 }))
                            .collect();
                        let payload = Arc::new(json!({
                            "type": "userFillsByTime",
                            "user": FIXTURE_USER,
                            "startTime": NONCE,
                            "aggregateByTime": false,
                            "filter": filter
                        }));
                        (transport, payload)
                    },
                    |(transport, payload)| {
                        let transport = transport.clone();
                        let payload = payload.clone();
                        async move {
                            let resp = transport
                                .request(Endpoint::Info, &payload, None)
                                .await
                                .unwrap();
                            black_box(resp);
                            None
                        }
                    },
                )
                .await
            },
        ));
    }

    // 60: transport/http_order_batch_100_rate_limited
    {
        let body = order_ok_body.clone();
        out.push(async_scenario(
            ScenarioMeta::new(
                "transport/http_order_batch_100_rate_limited",
                "transport",
                "ExchangeClient::order() with 100 orders over a rate-limited transport, per order",
                "order",
            )
            .units(100)
            .iterations(10)
            .samples(10),
            move |meta| async move {
                measure_async(
                    &meta,
                    move || async move {
                        let limiter = Arc::new(
                            TokenBucketRateLimiter::new(
                                1_000_000_000.0,
                                1_000_000_000.0,
                                SystemRuntime::shared(),
                            )
                            .unwrap(),
                        );
                        let transport: Arc<dyn RequestTransport> =
                            Arc::new(RateLimitedMockTransport::new(true, Some(limiter), body));
                        let config = ExchangeConfig::new(
                            transport,
                            ExchangeSigner::from_private_key(TEST_PRIVATE_KEY).unwrap(),
                        )
                        .with_nonce_manager(Arc::new(NonceManager::new()));
                        ExchangeClient::new(config).unwrap()
                    },
                    |client| {
                        let client = client.clone();
                        async move {
                            let resp = client.order(order_request_params(100)).await.unwrap();
                            black_box(resp);
                            None
                        }
                    },
                )
                .await
            },
        ));
    }

    // 61: transport/http_execute_order_batch_100_rate_limited
    {
        let body = order_ok_body;
        out.push(async_scenario(
            ScenarioMeta::new(
                "transport/http_execute_order_batch_100_rate_limited",
                "transport",
                "execute_action(build_order()) with 100 orders over a rate-limited transport (pre-serialized raw_json fast path), per order",
                "order",
            )
            .units(100)
            .iterations(10)
            .samples(10),
            move |meta| async move {
                measure_async(
                    &meta,
                    move || async move {
                        let limiter = Arc::new(
                            TokenBucketRateLimiter::new(
                                1_000_000_000.0,
                                1_000_000_000.0,
                                SystemRuntime::shared(),
                            )
                            .unwrap(),
                        );
                        let transport: Arc<dyn RequestTransport> =
                            Arc::new(RateLimitedMockTransport::new(true, Some(limiter), body));
                        ExchangeConfig::new(
                            transport,
                            ExchangeSigner::from_private_key(TEST_PRIVATE_KEY).unwrap(),
                        )
                        .with_nonce_manager(Arc::new(NonceManager::new()))
                    },
                    |config| {
                        let config = config.clone();
                        async move {
                            let canonical = build_order(order_request_params(100)).unwrap();
                            let resp = execute_action(&config, &canonical, None).await.unwrap();
                            black_box(resp);
                            None
                        }
                    },
                )
                .await
            },
        ));
    }

    // 62: transport/info_cache_hit (bonus Rust metric)
    out.push(async_scenario(
        ScenarioMeta::new(
            "transport/info_cache_hit",
            "transport",
            "InfoCacheTransport warm TTL cache hit for `meta` (stable key + lookup + clone)",
            "hit",
        )
        .iterations(500)
        .samples(15),
        |meta| async move {
            measure_async(
                &meta,
                || async {
                    let inner: Arc<dyn RequestTransport> =
                        Arc::new(MockInfoTransport::new(vec![("meta", meta_fixture())]));
                    let cache =
                        Arc::new(InfoCacheTransport::new(inner, InfoCacheOptions::default()).unwrap());
                    let payload = Arc::new(json!({ "type": "meta" }));
                    // Warm the cache entry once before measurement.
                    let _ = cache.request(Endpoint::Info, &payload, None).await.unwrap();
                    (cache, payload)
                },
                |(cache, payload)| {
                    let cache = cache.clone();
                    let payload = payload.clone();
                    async move {
                        let resp = cache.request(Endpoint::Info, &payload, None).await.unwrap();
                        black_box(resp);
                        None
                    }
                },
            )
            .await
        },
    ));

    // 63: transport/redact_signature (bonus Rust metric)
    out.push(sync_scenario(
        ScenarioMeta::new(
            "transport/redact_signature",
            "transport",
            "redact_signature() iterative deep copy + redaction over a signed multi-sig exchange envelope",
            "envelope",
        )
        .iterations(2000)
        .samples(15),
        || {
            json!({
                "action": {
                    "type": "multiSig",
                    "signatureChainId": "0x66eee",
                    "signatures": [
                        { "r": format!("0x{}", "11".repeat(32)), "s": format!("0x{}", "22".repeat(32)), "v": 27 },
                        { "r": format!("0x{}", "33".repeat(32)), "s": format!("0x{}", "44".repeat(32)), "v": 28 },
                        { "r": format!("0x{}", "55".repeat(32)), "s": format!("0x{}", "66".repeat(32)), "v": 27 }
                    ],
                    "payload": {
                        "multiSigUser": MULTI_SIG_USER,
                        "outerSigner": SUB_USER,
                        "action": order_action_json(1)
                    }
                },
                "nonce": NONCE,
                "signature": {
                    "r": format!("0x{}", "aa".repeat(32)),
                    "s": format!("0x{}", "bb".repeat(32)),
                    "v": 27
                }
            })
        },
        |envelope| {
            let redacted = redact_signature(black_box(envelope));
            black_box(redacted);
            None
        },
    ));
}

// =============================================================================
// Group 8: connection (exact TS names)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct EchoDiscKey {
    method: String,
    sub_type: String,
    disc: String,
}

fn echo_disc_key(req: &Value) -> EchoDiscKey {
    let method = req
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let sub = req.get("subscription");
    let sub_type = sub
        .and_then(|s| s.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let disc = sub
        .and_then(|s| {
            s.get("coin")
                .or_else(|| s.get("user"))
                .and_then(Value::as_str)
        })
        .unwrap_or("")
        .to_ascii_lowercase();
    EchoDiscKey {
        method,
        sub_type,
        disc,
    }
}

fn to_rewritten_echo_value(frame: &Value) -> Value {
    let method = frame["method"].as_str().unwrap_or("subscribe");
    let sub_obj = frame["subscription"].as_object().unwrap();
    let sub_type = sub_obj["type"].as_str().unwrap_or("");
    let mut rewritten = Map::with_capacity(sub_obj.len() + 2);
    // Server key order puts `type` first and appends default null fields for `l2Book`.
    rewritten.insert("type".to_owned(), Value::String(sub_type.to_owned()));
    for (k, v) in sub_obj {
        if k != "type" {
            rewritten.insert(k.clone(), v.clone());
        }
    }
    if sub_type == "l2Book" {
        rewritten.insert("nSigFigs".to_owned(), Value::Null);
        rewritten.insert("mantissa".to_owned(), Value::Null);
    }
    json!({
        "method": method,
        "subscription": Value::Object(rewritten)
    })
}

fn register_connection_scenarios(out: &mut Vec<RegisteredScenario>) {
    // 64: connection/ws_quota_admission_churn
    out.push(async_scenario(
        ScenarioMeta::new(
            "connection/ws_quota_admission_churn",
            "connection",
            "WebSocketQuota::acquire_connection() over 300 admissions across 10 rolling 60 s windows (maxConnections=10, maxAttempts/min=30, with queued abort churn)",
            "admission",
        )
        .units(300)
        .iterations(1)
        .samples(20)
        .warmup(4),
        |meta| async move {
            measure_async(
                &meta,
                || async {},
                |()| async {
                    const WINDOWS: usize = 10;
                    const ATTEMPTS_PER_WINDOW: usize = 30;
                    const TOTAL_ADMISSIONS: usize = WINDOWS * ATTEMPTS_PER_WINDOW;

                    let fake = Arc::new(FakeRuntime::default());
                    let quota = Arc::new(
                        WebSocketQuota::new(WebSocketQuotaOptions {
                            max_connections: Some(10),
                            max_connection_attempts_per_minute: Some(ATTEMPTS_PER_WINDOW),
                            runtime: Some(fake.clone()),
                            ..Default::default()
                        })
                        .unwrap(),
                    );
                    let mut admitted = 0usize;
                    let mut aborted = 0usize;

                    for _window in 0..WINDOWS {
                        for _batch in 0..3 {
                            let mut leases = Vec::with_capacity(10);
                            for _ in 0..10 {
                                leases.push(quota.acquire_connection(None).await.unwrap());
                                admitted += 1;
                            }

                            // While all 10 slots are held, enqueue 1 waiter and abort mid-wait.
                            let cancel = CancellationToken::new();
                            let q = quota.clone();
                            let c = cancel.clone();
                            let mut waiter = Box::pin(async move { q.acquire_connection(Some(c)).await });
                            assert!(poll_once(&mut waiter).is_pending());
                            cancel.cancel();
                            assert!(waiter.await.is_err());
                            aborted += 1;

                            drop(leases);
                        }
                        fake.advance_ms(60_001.0);
                        quota.poll_connections();
                    }

                    assert_eq!(quota.connections(), 0);
                    assert_eq!(admitted, TOTAL_ADMISSIONS);
                    assert_eq!(aborted, 30);

                    let mut extra = ExtraMetrics::new();
                    extra.insert("admitted".to_owned(), admitted as f64);
                    extra.insert("aborted".to_owned(), aborted as f64);
                    Some(extra)
                },
            )
            .await
        },
    ));

    // 65: connection/ws_echo_matching_1000_rewritten
    out.push(sync_scenario(
        ScenarioMeta::new(
            "connection/ws_echo_matching_1000_rewritten",
            "connection",
            "1000 rewritten & shuffled server subscriptionResponse echoes matched via normalized_equals/is_subset/specificity",
            "echo",
        )
        .units(1000)
        .iterations(1)
        .samples(20)
        .warmup(4),
        || {
            let mut requests: Vec<Value> = Vec::with_capacity(1000);
            for i in 0..600usize {
                requests.push(normalize_value(&json!({
                    "method": "subscribe",
                    "subscription": { "type": "l2Book", "coin": format!("L2_{i}") }
                })));
            }
            let intervals = ["1m", "3m", "5m", "15m", "30m", "1h", "2h", "4h", "8h", "1d"];
            for c in 0..20usize {
                for interval in intervals {
                    requests.push(normalize_value(&json!({
                        "method": "subscribe",
                        "subscription": { "type": "candle", "coin": format!("CND_{c}"), "interval": interval }
                    })));
                }
            }
            for i in 0..150usize {
                requests.push(normalize_value(&json!({
                    "method": "subscribe",
                    "subscription": { "type": "trades", "coin": format!("TRD_{i}") }
                })));
            }
            for i in 0..50usize {
                requests.push(normalize_value(&json!({
                    "method": "subscribe",
                    "subscription": { "type": "clearinghouseState", "user": format!("0x{:040x}", i + 1) }
                })));
            }
            assert_eq!(requests.len(), 1000);

            let mut echoes: Vec<Value> = requests.iter().map(to_rewritten_echo_value).collect();
            deterministic_shuffle(&mut echoes, 0x51a7_c0de);
            (requests, echoes)
        },
        |(requests, echoes)| {
            // Build pending table: exact normalized ID index + discriminator buckets (matching WebSocketTransport).
            let mut by_id: FxHashMap<String, Vec<usize>> = FxHashMap::default();
            let mut by_disc: FxHashMap<EchoDiscKey, Vec<usize>> = FxHashMap::default();
            let mut active = vec![true; requests.len()];
            let mut specs = Vec::with_capacity(requests.len());

            for (seq, req) in requests.iter().enumerate() {
                by_id.entry(request_to_id(req)).or_default().push(seq);
                by_disc.entry(echo_disc_key(req)).or_default().push(seq);
                specs.push(specificity(req));
            }

            let mut fifo_head = 0usize;
            let mut matched = 0usize;
            for echo in echoes.iter() {
                while fifo_head < active.len() && !active[fifo_head] {
                    fifo_head += 1;
                }

                // Tier 1: FIFO head zero-alloc `normalized_equals`
                let mut found: Option<usize> = None;
                if fifo_head < requests.len() && normalized_equals(&requests[fifo_head], echo) {
                    found = Some(fifo_head);
                }

                // Tier 2: Normalized ID O(1) lookup + `is_subset`
                if found.is_none() {
                    let norm_id = request_to_id(echo);
                    if let Some(bucket) = by_id.get(&norm_id) {
                        for &seq in bucket {
                            if active[seq] && is_subset(&requests[seq], echo) {
                                found = Some(seq);
                                break;
                            }
                        }
                    }
                }

                // Tier 3: Discriminator-bucketed subset scan selecting highest specificity, earliest seq
                if found.is_none() {
                    let key = echo_disc_key(echo);
                    if let Some(bucket) = by_disc.get(&key) {
                        let mut best: Option<(usize, usize)> = None;
                        for &seq in bucket {
                            if !active[seq] || !is_subset(&requests[seq], echo) {
                                continue;
                            }
                            let score = specs[seq];
                            let better = match best {
                                None => true,
                                Some((b_seq, b_score)) => {
                                    score > b_score || (score == b_score && seq < b_seq)
                                }
                            };
                            if better {
                                best = Some((seq, score));
                            }
                        }
                        found = best.map(|(seq, _)| seq);
                    }
                }

                if let Some(seq) = found {
                    active[seq] = false;
                    matched += 1;
                }
            }

            assert_eq!(matched, 1000, "Expected 1000 matched echoes, got {matched}");
            black_box(matched);
            let mut extra = ExtraMetrics::new();
            extra.insert("matched".to_owned(), matched as f64);
            Some(extra)
        },
    ));
}

// =============================================================================
// Group 9: core (HyperCore engine Rust benchmarks)
// =============================================================================

fn make_core_book(coin: &str, time: u64, shift: f64) -> CoreBook {
    let bids: Vec<CoreLevel> = (0..BOOK_LEVELS_PER_SIDE)
        .map(|i| {
            CoreLevel::new(
                num2(97000.0 + shift - ((i + 1) as f64) * 0.5),
                num5(0.05 + (i as f64) * 0.013),
                Some((1 + (i % 7)) as u32),
            )
        })
        .collect();
    let asks: Vec<CoreLevel> = (0..BOOK_LEVELS_PER_SIDE)
        .map(|i| {
            CoreLevel::new(
                num2(97000.0 + shift + ((i + 1) as f64) * 0.5),
                num5(0.05 + (i as f64) * 0.013),
                Some((1 + (i % 7)) as u32),
            )
        })
        .collect();
    snapshot(CoreBook {
        coin: coin.to_owned(),
        time,
        levels: [bids, asks],
    })
    .unwrap()
}

fn register_core_scenarios(out: &mut Vec<RegisteredScenario>) {
    // 66: core/book_apply_l2_diff
    out.push(sync_scenario(
        ScenarioMeta::new(
            "core/book_apply_l2_diff",
            "core",
            "apply_l2_diff() applying incremental removals/updates + invariant validation to a 20-level CoreBook",
            "diff",
        )
        .iterations(1000)
        .samples(15),
        || {
            let base = make_core_book("BTC", NONCE, 0.0);
            let diff = L2Diff {
                c: "BTC".to_owned(),
                t: NONCE + 50,
                l: [
                    vec![
                        L2LevelUpdate {
                            p: "96999.50".to_owned(),
                            s: "2.34500".to_owned(),
                        },
                        L2LevelUpdate {
                            p: "96989.50".to_owned(),
                            s: "1.10000".to_owned(),
                        },
                    ],
                    vec![
                        L2LevelUpdate {
                            p: "97000.50".to_owned(),
                            s: "3.21000".to_owned(),
                        },
                        L2LevelUpdate {
                            p: "97010.50".to_owned(),
                            s: "0.95000".to_owned(),
                        },
                    ],
                ],
                r: [vec![19], vec![19]],
                s: None,
            };
            (base, diff)
        },
        |(base, diff)| {
            let next = apply_l2_diff(black_box(base), black_box(diff)).unwrap();
            black_box(next);
            None
        },
    ));

    // 67: core/relay_encode_decode_frame
    out.push(sync_scenario(
        ScenarioMeta::new(
            "core/relay_encode_decode_frame",
            "core",
            "encode_relay_frame() + decode_relay_frame() binary v1 roundtrip (full 20-level snapshot + 4-level delta)",
            "frame",
        )
        .units(2)
        .iterations(500)
        .samples(15),
        || {
            let base = make_core_book("BTC", NONCE, 0.0);
            let mut next = base.clone();
            next.time = NONCE + 50;
            next.levels[0][0].sz = "1.25000".to_owned();
            next.levels[0][1].sz = "0.87500".to_owned();
            next.levels[1][0].sz = "2.50000".to_owned();
            next.levels[1][1].sz = "1.12500".to_owned();
            let next = snapshot(next).unwrap();
            (base, next)
        },
        |(base, next)| {
            // 1. Full 20-level/side snapshot frame roundtrip
            let snap_frame = encode_relay_frame(black_box(base), None);
            let snap_decoded =
                decode_relay_frame("BTC", black_box(&snap_frame[2..]), None).unwrap();
            // 2. Incremental 4-level delta frame roundtrip
            let delta_frame = encode_relay_frame(black_box(next), Some(&snap_decoded));
            let delta_decoded =
                decode_relay_frame("BTC", black_box(&delta_frame[2..]), Some(&snap_decoded))
                    .unwrap();
            black_box(delta_decoded);
            None
        },
    ));
}

// =============================================================================
// Entrypoint
// =============================================================================

fn build_all_scenarios() -> Vec<RegisteredScenario> {
    let mut scenarios = Vec::with_capacity(68);
    register_signing_scenarios(&mut scenarios);
    register_utils_scenarios(&mut scenarios);
    register_data_scenarios(&mut scenarios);
    register_subscription_scenarios(&mut scenarios);
    register_transaction_scenarios(&mut scenarios);
    register_heavy_load_scenarios(&mut scenarios);
    register_transport_scenarios(&mut scenarios);
    register_connection_scenarios(&mut scenarios);
    register_core_scenarios(&mut scenarios);
    scenarios
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let all = build_all_scenarios();

    let mut groups: Vec<&str> = Vec::new();
    for s in &all {
        if !groups.contains(&s.meta.group) {
            groups.push(s.meta.group);
        }
    }

    let selected: Vec<RegisteredScenario> = match cli.filter.as_deref() {
        Some(filter) => all
            .into_iter()
            .filter(|s| s.meta.name.contains(filter) || s.meta.group.contains(filter))
            .collect(),
        None => all,
    };

    if selected.is_empty() {
        eprintln!(
            "No scenarios matched --filter {}. Registered groups: {}",
            cli.filter.as_deref().unwrap_or(""),
            groups.join(", ")
        );
        std::process::exit(1);
    }

    eprintln!("Running {} scenario(s)...", selected.len());
    let mut results = Vec::with_capacity(selected.len());
    for entry in selected {
        eprintln!("  {}", entry.meta.name);
        let res = (entry.runner)().await;
        results.push(res);
    }

    let meta = collect_meta(&cli.label);
    let report = PerfReport {
        schema: 1,
        meta,
        scenarios: results,
    };

    let commit_short = &report.meta.commit[..report.meta.commit.len().min(8)];
    let dirty_tag = if report.meta.dirty { " (dirty)" } else { "" };
    println!("\n# Performance report");
    println!("\ncommit {commit_short}{dirty_tag}");
    println!("{} on {}", report.meta.runtime, report.meta.cpu);
    println!("{}", render_table(&report.scenarios));

    if let Some(out_path) = cli.out {
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(err) = fs::create_dir_all(parent) {
                    eprintln!("Failed to create parent directory {}: {err}", parent.display());
                    std::process::exit(1);
                }
            }
        }
        let mut json_text =
            serde_json::to_string_pretty(&report).expect("serialize PerfReport JSON");
        json_text.push('\n');
        if let Err(err) = fs::write(&out_path, json_text) {
            eprintln!("Failed to write {}: {err}", out_path.display());
            std::process::exit(1);
        }
        println!("\nWrote {}", out_path.display());
    }
}
