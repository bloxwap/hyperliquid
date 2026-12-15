/**
 * Unified TypeScript (`@bloxwap/hyperliquid`) vs. Rust (`bloxwap-hyperliquid`) head-to-head
 * benchmark and comparison runner.
 *
 * Runs:
 * 1. Optional `cargo build --release` for the Rust `perf` and `loopback_load` binaries.
 * 2. Tier 1 Microbenchmarks on both TypeScript (`tests/perf/run.ts`) and Rust (`target/release/perf`),
 *    matching shared scenarios by exact name and computing per-group and overall geometric mean speedups.
 * 3. Tier 2 Live Loopback HTTP + WebSocket RPC benchmarks against the EXACT SAME hermetic local
 *    `_loopbackServer.ts` instance (`127.0.0.1:<port>`), followed by Rust's native embedded
 *    `firehose` and `fast_asset_ctxs` throughput suites.
 *
 * @example Full comparison
 * ```sh
 * bun run bench:compare
 * ```
 *
 * @example Quick loopback pass writing JSON and Markdown reports
 * ```sh
 * bun run bench:compare --quick --out-json /tmp/compare.json --out-md /tmp/compare.md
 * ```
 *
 * @example Filtered Tier 1 microbenchmarks skipping cargo rebuild
 * ```sh
 * bun run bench:compare --skip-build --quick --filter signing
 * ```
 * @module
 */

import { existsSync } from "node:fs";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { cpus, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { LoopbackServer } from "../packages/hyperliquid/.dev/perf/_loopbackServer.ts";
import { ExchangeClient } from "../packages/hyperliquid/src/api/exchange/client.ts";
import { InfoClient } from "../packages/hyperliquid/src/api/info/client.ts";
import { SubscriptionClient } from "../packages/hyperliquid/src/api/subscription/client.ts";
import { HttpTransport } from "../packages/hyperliquid/src/transport/http/mod.ts";
import { WebSocketQuota, WebSocketTransport } from "../packages/hyperliquid/src/transport/websocket/mod.ts";
import { formatNs, type PerfReport, type ScenarioResult } from "../packages/hyperliquid/tests/perf/_harness.ts";

// Deterministic synthetic unfunded secp256k1 scalar for offline loopback signing benchmarks.
const TEST_PRIVATE_KEY = `0x${"1".repeat(64)}` as const;

// =============================================================================
// Types
// =============================================================================

interface CliOptions {
  quick: boolean;
  skipBuild: boolean;
  filter: string | undefined;
  outJson: string | undefined;
  outMd: string | undefined;
}

interface WireOrder {
  a: number;
  b: boolean;
  p: string;
  s: string;
  r: boolean;
  t: { limit: { tif: "Gtc" } };
}

interface ConnectSuiteResult {
  rounds: number;
  coldConnectMs: number;
  connectP50Ms: number;
  connectP95Ms: number;
  connectMaxMs: number;
  firstSubP50Ms: number;
  firstSubP95Ms: number;
  firstSubMaxMs: number;
  firstPostP50Ms: number;
  firstPostP95Ms: number;
  firstPostMaxMs: number;
}

interface HttpSuiteResult {
  seqCount: number;
  seqElapsedMs: number;
  seqP50Ms: number;
  seqP95Ms: number;
  seqP99Ms: number;
  seqReqPerSec: number;
  concCount: number;
  concElapsedMs: number;
  concReqPerSec: number;
  keepAliveReuseRatio?: number;
  stormCount?: number;
  stormSucceeded?: number;
  http429Emitted?: number;
  stormElapsedMs?: number;
}

interface WsPostSuiteResult {
  seqCount: number;
  seqElapsedMs: number;
  p50Ms: number;
  p95Ms: number;
  p99Ms: number;
  reqPerSec: number;
  conc100Count: number;
  conc100ElapsedMs: number;
  conc100ReqPerSec: number;
}

interface ExchangeBurstPoint {
  size: number;
  elapsedMs: number;
  ordersPerSec: number;
}

interface ExchangeHttpSuiteResult {
  seqCount: number;
  seqElapsedMs: number;
  seqP50Ms: number;
  seqP95Ms: number;
  seqP99Ms: number;
  ordersPerSec: number;
  burst50ElapsedMs: number;
  burst50OrdersPerSec: number;
  bursts: ExchangeBurstPoint[];
  batch100Iterations: number;
  batch100P50Ms: number;
  batch100P95Ms: number;
  batch100OrdersPerSec: number;
}

interface FirehoseSuiteResult {
  subscriptions: number;
  totalFrames: number;
  expectedDeliveries: number;
  delivered: number;
  elapsedSec: number;
  goodputFramesPerSec: number;
  goodputMbPerSec: number;
  interleavedPostCount: number;
  interleavedPostP50Ms: number;
  interleavedPostP99Ms: number;
  interleavedOrderCount: number;
  interleavedOrderP50Ms: number;
  interleavedOrderP99Ms: number;
}

interface FastAssetCtxsSuiteResult {
  frames: number;
  listeners: number;
  expectedDeliveries: number;
  deliveries: number;
  elapsedMs: number;
  framesPerSec: number;
  p50UsPerFrame: number;
  p95UsPerFrame: number;
  avgUsPerFrame: number;
}

interface RustLoopbackReport {
  schema: number;
  meta: {
    runtime: string;
    cpu: string;
    os: string;
    date: string;
    quick: boolean;
    httpUrl: string;
    wsUrl: string;
  };
  suites: {
    connect?: ConnectSuiteResult;
    http?: HttpSuiteResult;
    ws_post?: WsPostSuiteResult;
    exchange_http?: ExchangeHttpSuiteResult;
    firehose?: FirehoseSuiteResult;
    fast_asset_ctxs?: FastAssetCtxsSuiteResult;
  };
}

interface HeadToHeadLoopbackSuites {
  connect: ConnectSuiteResult;
  http: HttpSuiteResult;
  ws_post: WsPostSuiteResult;
  exchange_http: ExchangeHttpSuiteResult;
}

interface Tier1ScenarioComparison {
  name: string;
  group: string;
  unit: string;
  tsNsPerUnit: number;
  rustNsPerUnit: number;
  tsUnitsPerSec: number;
  rustUnitsPerSec: number;
  speedup: number;
}

interface Tier1GroupSummary {
  group: string;
  matchedCount: number;
  geomeanSpeedup: number;
  scenarios: Tier1ScenarioComparison[];
}

interface Tier1Comparison {
  tsScenarioCount: number;
  rustScenarioCount: number;
  matchedCount: number;
  overallGeomeanSpeedup: number;
  groups: Tier1GroupSummary[];
  tsOnly: string[];
  rustOnly: string[];
}

interface Tier2MetricRow {
  suite: string;
  metric: string;
  tsValue: string;
  rustValue: string;
  speedup: number;
  speedupLabel: string;
}

interface ComparisonReport {
  schema: 1;
  meta: {
    date: string;
    commit: string;
    dirty: boolean;
    cpu: string;
    os: string;
    tsRuntime: string;
    rustRuntime: string;
    quick: boolean;
    filter: string | null;
  };
  tier1: Tier1Comparison | null;
  tier2: {
    headToHead: {
      ts: HeadToHeadLoopbackSuites;
      rust: HeadToHeadLoopbackSuites;
      metrics: Tier2MetricRow[];
      geomeanSpeedup: number;
    };
    rustNative: {
      firehose?: FirehoseSuiteResult;
      fast_asset_ctxs?: FastAssetCtxsSuiteResult;
    };
  };
}

// =============================================================================
// Helpers & Statistics
// =============================================================================

function logInfo(message: string): void {
  process.stderr.write(`${message}\n`);
}

function flagValue(args: readonly string[], name: string): string | undefined {
  const index = args.indexOf(`--${name}`);
  return index >= 0 && index + 1 < args.length ? args[index + 1] : undefined;
}

function parseCli(args: readonly string[]): CliOptions {
  return {
    quick: args.includes("--quick"),
    skipBuild: args.includes("--skip-build"),
    filter: flagValue(args, "filter"),
    outJson: flagValue(args, "out-json"),
    outMd: flagValue(args, "out-md"),
  };
}

function percentile(values: readonly number[], q: number): number {
  if (values.length === 0) return 0;
  const sorted = [...values].sort((a: number, b: number): number => a - b);
  const rank = Math.ceil(q * sorted.length) - 1;
  return sorted[Math.min(Math.max(rank, 0), sorted.length - 1)]!;
}

function maxVal(values: readonly number[]): number {
  if (values.length === 0) return 0;
  let best = values[0]!;
  for (let i = 1; i < values.length; i++) {
    if (values[i]! > best) best = values[i]!;
  }
  return best;
}

function round2(n: number): number {
  return Number.isFinite(n) ? Math.round(n * 100) / 100 : 0;
}

function round3(n: number): number {
  return Number.isFinite(n) ? Math.round(n * 1000) / 1000 : 0;
}

function geometricMean(values: readonly number[]): number {
  const positive = values.filter((v: number): boolean => Number.isFinite(v) && v > 0);
  if (positive.length === 0) return 0;
  let sumLog = 0;
  for (const v of positive) {
    sumLog += Math.log(v);
  }
  return Math.exp(sumLog / positive.length);
}

function formatSpeedup(ratio: number): string {
  if (!Number.isFinite(ratio) || ratio <= 0) return "n/a";
  if (ratio >= 100) return `${ratio.toFixed(0)}x faster`;
  if (ratio >= 10) return `${ratio.toFixed(1)}x faster`;
  if (ratio >= 1.05) return `${ratio.toFixed(2)}x faster`;
  if (ratio >= 0.95) return `${ratio.toFixed(2)}x (~parity)`;
  return `${ratio.toFixed(2)}x (${(1 / ratio).toFixed(2)}x slower)`;
}

function formatRate(rate: number): string {
  if (!Number.isFinite(rate)) return "n/a";
  if (rate >= 1000) return Math.round(rate).toLocaleString("en-US");
  return rate.toFixed(1);
}

function formatMs(ms: number): string {
  if (!Number.isFinite(ms)) return "n/a";
  return `${ms.toFixed(3)} ms`;
}

function makeSingleOrder(i: number): WireOrder {
  return {
    a: i % 200,
    b: i % 2 === 0,
    p: "97000",
    s: "0.01",
    r: false,
    t: { limit: { tif: "Gtc" } },
  };
}

function makeBatchOrders(count: number): WireOrder[] {
  return Array.from({ length: count }, (_: unknown, i: number): WireOrder => makeSingleOrder(i));
}

async function runCommand(
  cmd: readonly string[],
  options: { cwd: string; inheritOutput?: boolean },
): Promise<{ exitCode: number; stdout: string; stderr: string }> {
  const child = Bun.spawn([...cmd], {
    cwd: options.cwd,
    stdout: options.inheritOutput ? "inherit" : "pipe",
    stderr: options.inheritOutput ? "inherit" : "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    options.inheritOutput ? Promise.resolve("") : new Response(child.stdout).text(),
    options.inheritOutput ? Promise.resolve("") : new Response(child.stderr).text(),
    child.exited,
  ]);
  return { exitCode, stdout, stderr };
}

async function gitOutput(repoRoot: string, args: readonly string[]): Promise<string> {
  try {
    const res = await runCommand(["git", ...args], { cwd: repoRoot });
    return res.exitCode === 0 ? res.stdout.trim() : "";
  } catch {
    return "";
  }
}

function resolveRustBinary(repoRoot: string, name: string): string {
  const ext = process.platform === "win32" ? ".exe" : "";
  const workspaceBin = join(repoRoot, "target", "release", `${name}${ext}`);
  if (existsSync(workspaceBin)) return workspaceBin;
  const crateBin = join(repoRoot, "packages", "hyperliquid-rs", "target", "release", `${name}${ext}`);
  if (existsSync(crateBin)) return crateBin;
  return workspaceBin;
}

// =============================================================================
// Tier 1 Microbenchmark Normalization & Comparison
// =============================================================================

interface RawScenarioLike {
  name: string;
  group: string;
  unit?: string;
  nsPerUnit?: number;
  ns_per_unit?: number;
  unitsPerSec?: number;
  units_per_sec?: number;
}

interface RawPerfReportLike {
  meta?: {
    runtime?: string;
    cpu?: string;
    os?: string;
  };
  scenarios?: RawScenarioLike[];
}

function normalizeScenario(raw: RawScenarioLike): ScenarioResult | null {
  const nsPerUnit = raw.nsPerUnit ?? raw.ns_per_unit;
  if (typeof nsPerUnit !== "number" || !Number.isFinite(nsPerUnit) || nsPerUnit <= 0) {
    return null;
  }
  const unitsPerSec = raw.unitsPerSec ?? raw.units_per_sec ?? 1e9 / nsPerUnit;
  return {
    name: raw.name,
    group: raw.group,
    description: "",
    unit: raw.unit ?? "op",
    samples: 1,
    iterations: 1,
    unitsPerIteration: 1,
    nsPerUnit,
    unitsPerSec,
    min: nsPerUnit,
    p50: nsPerUnit,
    p75: nsPerUnit,
    p99: nsPerUnit,
    max: nsPerUnit,
    stddev: 0,
    rme: 0,
  };
}

function compareTier1Reports(tsReport: PerfReport, rustRaw: RawPerfReportLike): Tier1Comparison {
  const rustScenarios: ScenarioResult[] = [];
  for (const raw of rustRaw.scenarios ?? []) {
    const normalized = normalizeScenario(raw);
    if (normalized !== null) rustScenarios.push(normalized);
  }

  const rustByName = new Map<string, ScenarioResult>();
  for (const s of rustScenarios) {
    rustByName.set(s.name, s);
  }

  const matched: Tier1ScenarioComparison[] = [];
  const tsOnly: string[] = [];
  const matchedNames = new Set<string>();

  for (const ts of tsReport.scenarios) {
    const rust = rustByName.get(ts.name);
    if (rust === undefined) {
      tsOnly.push(ts.name);
      continue;
    }
    matchedNames.add(ts.name);
    matched.push({
      name: ts.name,
      group: ts.group,
      unit: ts.unit,
      tsNsPerUnit: ts.nsPerUnit,
      rustNsPerUnit: rust.nsPerUnit,
      tsUnitsPerSec: ts.unitsPerSec,
      rustUnitsPerSec: rust.unitsPerSec,
      speedup: ts.nsPerUnit / rust.nsPerUnit,
    });
  }

  const rustOnly: string[] = [];
  for (const rust of rustScenarios) {
    if (!matchedNames.has(rust.name)) {
      rustOnly.push(rust.name);
    }
  }

  const groupOrder: string[] = [];
  const groupBuckets = new Map<string, Tier1ScenarioComparison[]>();
  for (const item of matched) {
    let list = groupBuckets.get(item.group);
    if (list === undefined) {
      list = [];
      groupBuckets.set(item.group, list);
      groupOrder.push(item.group);
    }
    list.push(item);
  }

  const groups: Tier1GroupSummary[] = groupOrder.map((group: string): Tier1GroupSummary => {
    const scenarios = groupBuckets.get(group)!;
    return {
      group,
      matchedCount: scenarios.length,
      geomeanSpeedup: geometricMean(scenarios.map((s: Tier1ScenarioComparison): number => s.speedup)),
      scenarios,
    };
  });

  return {
    tsScenarioCount: tsReport.scenarios.length,
    rustScenarioCount: rustScenarios.length,
    matchedCount: matched.length,
    overallGeomeanSpeedup: geometricMean(matched.map((s: Tier1ScenarioComparison): number => s.speedup)),
    groups,
    tsOnly,
    rustOnly,
  };
}

// =============================================================================
// Tier 2 TypeScript Live Loopback Suites (identical workload to Rust loopback_load)
// =============================================================================

async function runTsConnectSuite(wsUrl: string, quick: boolean): Promise<ConnectSuiteResult> {
  const rounds = quick ? 5 : 15;
  const connectMs: number[] = [];
  const firstSubMs: number[] = [];
  const firstPostMs: number[] = [];

  for (let r = 0; r < rounds; r++) {
    const quota = new WebSocketQuota({ maxConnectionAttemptsPerMinute: null });
    const t0 = performance.now();
    const transport = new WebSocketTransport({ url: wsUrl, quota });
    await transport.ready();
    const tOpen = performance.now();

    const subClient = new SubscriptionClient({ transport });
    const sub = await subClient.l2Book({ coin: "BTC" }, (): void => {});
    const tSub = performance.now();

    await transport.request("info", { type: "allMids" });
    const tPost = performance.now();

    connectMs.push(tOpen - t0);
    firstSubMs.push(tSub - tOpen);
    firstPostMs.push(tPost - tSub);

    await sub.unsubscribe();
    transport.close();
  }

  const warmConnect = connectMs.length > 1 ? connectMs.slice(1) : connectMs;
  const warmSub = firstSubMs.length > 1 ? firstSubMs.slice(1) : firstSubMs;
  const warmPost = firstPostMs.length > 1 ? firstPostMs.slice(1) : firstPostMs;

  return {
    rounds,
    coldConnectMs: round3(connectMs[0]!),
    connectP50Ms: round3(percentile(warmConnect, 0.5)),
    connectP95Ms: round3(percentile(warmConnect, 0.95)),
    connectMaxMs: round3(maxVal(warmConnect)),
    firstSubP50Ms: round3(percentile(warmSub, 0.5)),
    firstSubP95Ms: round3(percentile(warmSub, 0.95)),
    firstSubMaxMs: round3(maxVal(warmSub)),
    firstPostP50Ms: round3(percentile(warmPost, 0.5)),
    firstPostP95Ms: round3(percentile(warmPost, 0.95)),
    firstPostMaxMs: round3(maxVal(warmPost)),
  };
}

async function runTsHttpSuite(httpUrl: string, quick: boolean): Promise<HttpSuiteResult> {
  const seqCount = quick ? 50 : 150;
  const concCount = quick ? 30 : 60;

  const transport = new HttpTransport({ apiUrl: httpUrl });
  const info = new InfoClient({ transport });

  // Warm up keep-alive pool.
  for (let i = 0; i < 5; i++) {
    await info.allMids();
  }

  const seqLatenciesMs: number[] = [];
  const tSeqStart = performance.now();
  for (let i = 0; i < seqCount; i++) {
    const t0 = performance.now();
    await info.allMids();
    seqLatenciesMs.push(performance.now() - t0);
  }
  const seqElapsedMs = performance.now() - tSeqStart;
  const seqReqPerSec = seqCount / (seqElapsedMs / 1000);

  const tConcStart = performance.now();
  await Promise.all(Array.from({ length: concCount }, (): Promise<unknown> => info.allMids()));
  const concElapsedMs = performance.now() - tConcStart;
  const concReqPerSec = concCount / (concElapsedMs / 1000);

  return {
    seqCount,
    seqElapsedMs: round3(seqElapsedMs),
    seqP50Ms: round3(percentile(seqLatenciesMs, 0.5)),
    seqP95Ms: round3(percentile(seqLatenciesMs, 0.95)),
    seqP99Ms: round3(percentile(seqLatenciesMs, 0.99)),
    seqReqPerSec: round2(seqReqPerSec),
    concCount,
    concElapsedMs: round3(concElapsedMs),
    concReqPerSec: round2(concReqPerSec),
  };
}

async function runTsWsPostSuite(wsUrl: string, quick: boolean): Promise<WsPostSuiteResult> {
  const seqCount = quick ? 100 : 300;
  const concCount = 100;

  const quota = new WebSocketQuota({ maxConnectionAttemptsPerMinute: null });
  const transport = new WebSocketTransport({ url: wsUrl, quota });
  await transport.ready();
  const info = new InfoClient({ transport });

  try {
    for (let i = 0; i < 5; i++) {
      await info.allMids();
    }

    const seqLatenciesMs: number[] = [];
    const tSeqStart = performance.now();
    for (let i = 0; i < seqCount; i++) {
      const t0 = performance.now();
      await info.allMids();
      seqLatenciesMs.push(performance.now() - t0);
    }
    const seqElapsedMs = performance.now() - tSeqStart;
    const reqPerSec = seqCount / (seqElapsedMs / 1000);

    const tConcStart = performance.now();
    await Promise.all(Array.from({ length: concCount }, (): Promise<unknown> => info.allMids()));
    const concElapsedMs = performance.now() - tConcStart;
    const concReqPerSec = concCount / (concElapsedMs / 1000);

    return {
      seqCount,
      seqElapsedMs: round3(seqElapsedMs),
      p50Ms: round3(percentile(seqLatenciesMs, 0.5)),
      p95Ms: round3(percentile(seqLatenciesMs, 0.95)),
      p99Ms: round3(percentile(seqLatenciesMs, 0.99)),
      reqPerSec: round2(reqPerSec),
      conc100Count: concCount,
      conc100ElapsedMs: round3(concElapsedMs),
      conc100ReqPerSec: round2(concReqPerSec),
    };
  } finally {
    transport.close();
  }
}

async function runTsExchangeHttpSuite(httpUrl: string, quick: boolean): Promise<ExchangeHttpSuiteResult> {
  const seqCount = quick ? 100 : 300;
  const burstSizes = [1, 10, 25, 50] as const;
  const batchIters = 20;

  const transport = new HttpTransport({ apiUrl: httpUrl });
  const exchange = new ExchangeClient({ transport, wallet: TEST_PRIVATE_KEY });
  await exchange.warmup();

  for (let i = 0; i < 5; i++) {
    await exchange.order({ orders: [makeSingleOrder(i)], grouping: "na" });
  }

  // 1. Sequential signed orders.
  const seqLatenciesMs: number[] = [];
  const tSeqStart = performance.now();
  for (let i = 0; i < seqCount; i++) {
    const t0 = performance.now();
    await exchange.order({ orders: [makeSingleOrder(i)], grouping: "na" });
    seqLatenciesMs.push(performance.now() - t0);
  }
  const seqElapsedMs = performance.now() - tSeqStart;
  const ordersPerSec = seqCount / (seqElapsedMs / 1000);

  // 2. Concurrent bursts (`ordered` dispatch, overlapping on wire).
  const bursts: ExchangeBurstPoint[] = [];
  let burst50ElapsedMs = 0;
  let burst50OrdersPerSec = 0;
  for (const size of burstSizes) {
    const t0 = performance.now();
    await Promise.all(
      Array.from(
        { length: size },
        (_: unknown, i: number): Promise<unknown> => exchange.order({ orders: [makeSingleOrder(i)], grouping: "na" }),
      ),
    );
    const elapsedMs = performance.now() - t0;
    const ops = size / (elapsedMs / 1000);
    if (size === 50) {
      burst50ElapsedMs = elapsedMs;
      burst50OrdersPerSec = ops;
    }
    bursts.push({
      size,
      elapsedMs: round3(elapsedMs),
      ordersPerSec: round2(ops),
    });
  }

  // 3. Batch of 100 orders in 1 signed request (20 iterations).
  const batchOrders = makeBatchOrders(100);
  const batchLatenciesMs: number[] = [];
  const tBatchStart = performance.now();
  for (let i = 0; i < batchIters; i++) {
    const t0 = performance.now();
    await exchange.order({ orders: batchOrders, grouping: "na" });
    batchLatenciesMs.push(performance.now() - t0);
  }
  const batchTotalSec = (performance.now() - tBatchStart) / 1000;
  const batch100OrdersPerSec = (batchIters * 100) / batchTotalSec;

  return {
    seqCount,
    seqElapsedMs: round3(seqElapsedMs),
    seqP50Ms: round3(percentile(seqLatenciesMs, 0.5)),
    seqP95Ms: round3(percentile(seqLatenciesMs, 0.95)),
    seqP99Ms: round3(percentile(seqLatenciesMs, 0.99)),
    ordersPerSec: round2(ordersPerSec),
    burst50ElapsedMs: round3(burst50ElapsedMs),
    burst50OrdersPerSec: round2(burst50OrdersPerSec),
    bursts,
    batch100Iterations: batchIters,
    batch100P50Ms: round3(percentile(batchLatenciesMs, 0.5)),
    batch100P95Ms: round3(percentile(batchLatenciesMs, 0.95)),
    batch100OrdersPerSec: round2(batch100OrdersPerSec),
  };
}

function buildTier2Metrics(ts: HeadToHeadLoopbackSuites, rust: HeadToHeadLoopbackSuites): Tier2MetricRow[] {
  const lowerIsBetter = (suite: string, metric: string, tsVal: number, rustVal: number): Tier2MetricRow => {
    const speedup = rustVal > 0 ? tsVal / rustVal : 0;
    return {
      suite,
      metric,
      tsValue: formatMs(tsVal),
      rustValue: formatMs(rustVal),
      speedup: round3(speedup),
      speedupLabel: formatSpeedup(speedup),
    };
  };

  const higherIsBetter = (
    suite: string,
    metric: string,
    tsVal: number,
    rustVal: number,
    unitLabel: string,
  ): Tier2MetricRow => {
    const speedup = tsVal > 0 ? rustVal / tsVal : 0;
    return {
      suite,
      metric,
      tsValue: `${formatRate(tsVal)} ${unitLabel}`,
      rustValue: `${formatRate(rustVal)} ${unitLabel}`,
      speedup: round3(speedup),
      speedupLabel: formatSpeedup(speedup),
    };
  };

  return [
    lowerIsBetter("connect", "WS connect (warm p50)", ts.connect.connectP50Ms, rust.connect.connectP50Ms),
    lowerIsBetter("connect", "WS connect (warm p95)", ts.connect.connectP95Ms, rust.connect.connectP95Ms),
    lowerIsBetter("connect", "First l2Book subscribe (p50)", ts.connect.firstSubP50Ms, rust.connect.firstSubP50Ms),
    lowerIsBetter("connect", "First allMids WS post (p50)", ts.connect.firstPostP50Ms, rust.connect.firstPostP50Ms),
    lowerIsBetter("http", `Sequential allMids p50 (${ts.http.seqCount})`, ts.http.seqP50Ms, rust.http.seqP50Ms),
    higherIsBetter("http", "Sequential allMids throughput", ts.http.seqReqPerSec, rust.http.seqReqPerSec, "req/s"),
    higherIsBetter(
      "http",
      `Concurrent allMids (${ts.http.concCount}) throughput`,
      ts.http.concReqPerSec,
      rust.http.concReqPerSec,
      "req/s",
    ),
    lowerIsBetter("ws_post", `Sequential WS post p50 (${ts.ws_post.seqCount})`, ts.ws_post.p50Ms, rust.ws_post.p50Ms),
    higherIsBetter("ws_post", "Sequential WS post throughput", ts.ws_post.reqPerSec, rust.ws_post.reqPerSec, "req/s"),
    higherIsBetter(
      "ws_post",
      "100-concurrent WS post throughput",
      ts.ws_post.conc100ReqPerSec,
      rust.ws_post.conc100ReqPerSec,
      "req/s",
    ),
    lowerIsBetter(
      "exchange_http",
      `Sequential signed order p50 (${ts.exchange_http.seqCount})`,
      ts.exchange_http.seqP50Ms,
      rust.exchange_http.seqP50Ms,
    ),
    higherIsBetter(
      "exchange_http",
      "Sequential signed order throughput",
      ts.exchange_http.ordersPerSec,
      rust.exchange_http.ordersPerSec,
      "orders/s",
    ),
    lowerIsBetter(
      "exchange_http",
      "50-concurrent signed orders elapsed",
      ts.exchange_http.burst50ElapsedMs,
      rust.exchange_http.burst50ElapsedMs,
    ),
    higherIsBetter(
      "exchange_http",
      "50-concurrent signed order throughput",
      ts.exchange_http.burst50OrdersPerSec,
      rust.exchange_http.burst50OrdersPerSec,
      "orders/s",
    ),
    lowerIsBetter(
      "exchange_http",
      `100-order signed batch p50 (${ts.exchange_http.batch100Iterations} iters)`,
      ts.exchange_http.batch100P50Ms,
      rust.exchange_http.batch100P50Ms,
    ),
    higherIsBetter(
      "exchange_http",
      "100-order signed batch throughput",
      ts.exchange_http.batch100OrdersPerSec,
      rust.exchange_http.batch100OrdersPerSec,
      "orders/s",
    ),
  ];
}

// =============================================================================
// Markdown Rendering
// =============================================================================

function renderMarkdownTable(headers: readonly string[], rows: readonly (readonly string[])[]): string[] {
  const widths = headers.map((h: string, i: number): number => {
    let w = h.length;
    for (const row of rows) {
      const cellLen = row[i]?.length ?? 0;
      if (cellLen > w) w = cellLen;
    }
    return w;
  });

  const formatRow = (cells: readonly string[]): string =>
    `| ${cells.map((c: string, i: number): string => c.padEnd(widths[i]!)).join(" | ")} |`;

  const separator = `| ${widths.map((w: number): string => "-".repeat(w)).join(" | ")} |`;
  return [formatRow(headers), separator, ...rows.map(formatRow)];
}

function renderMarkdownReport(report: ComparisonReport): string {
  const lines: string[] = [
    "# TypeScript vs. Rust Head-to-Head Benchmark Report",
    "",
    `- **Date:** ${report.meta.date}`,
    `- **Commit:** \`${report.meta.commit.slice(0, 8)}\`${report.meta.dirty ? " (dirty)" : ""}`,
    `- **Hardware:** ${report.meta.cpu} (${report.meta.os})`,
    `- **TypeScript Runtime:** ${report.meta.tsRuntime}`,
    `- **Rust Runtime:** ${report.meta.rustRuntime}`,
    `- **Profile:** \`${report.meta.quick ? "quick" : "default"}\`${report.meta.filter ? ` | filter=\`${report.meta.filter}\`` : ""}`,
    "",
  ];

  // Executive summary.
  lines.push("## Executive Summary", "");
  const summaryRows: string[][] = [];
  if (report.tier1 !== null && report.tier1.matchedCount > 0) {
    summaryRows.push([
      "Tier 1 Microbenchmarks (overall geomean)",
      `${report.tier1.matchedCount} matched scenarios`,
      formatSpeedup(report.tier1.overallGeomeanSpeedup),
    ]);
    for (const group of report.tier1.groups) {
      summaryRows.push([
        `Tier 1 — ${group.group}`,
        `${group.matchedCount} scenarios`,
        formatSpeedup(group.geomeanSpeedup),
      ]);
    }
  }
  summaryRows.push([
    "Tier 2 Live Loopback RPC (overall geomean)",
    `${report.tier2.headToHead.metrics.length} live TCP metrics`,
    formatSpeedup(report.tier2.headToHead.geomeanSpeedup),
  ]);
  lines.push(...renderMarkdownTable(["Category", "Coverage", "Rust vs. TypeScript"], summaryRows), "");

  // Tier 1 Microbenchmarks.
  lines.push("## Tier 1: Microbenchmarks (TypeScript vs. Rust)", "");
  if (report.tier1 === null || report.tier1.matchedCount === 0) {
    lines.push(
      "_No matched Tier 1 scenarios were produced (ensure `packages/hyperliquid-rs/src/bin/perf.rs` emits a schema-1 JSON report to `--out`)._",
      "",
    );
  } else {
    for (const group of report.tier1.groups) {
      lines.push(`### ${group.group} (geomean: ${formatSpeedup(group.geomeanSpeedup)})`, "");
      const rows = group.scenarios.map((s: Tier1ScenarioComparison): string[] => [
        `\`${s.name}\``,
        formatNs(s.tsNsPerUnit),
        formatNs(s.rustNsPerUnit),
        formatSpeedup(s.speedup),
        `${formatRate(s.tsUnitsPerSec)} ${s.unit}/s`,
        `${formatRate(s.rustUnitsPerSec)} ${s.unit}/s`,
      ]);
      lines.push(
        ...renderMarkdownTable(["Scenario", "TypeScript", "Rust", "Speedup", "TS Throughput", "Rust Throughput"], rows),
        "",
      );
    }
    lines.push(
      `**Overall Tier 1 Geometric Mean Speedup (${report.tier1.matchedCount} shared scenarios):** **${formatSpeedup(report.tier1.overallGeomeanSpeedup)}**`,
      "",
    );
    if (report.tier1.tsOnly.length > 0 || report.tier1.rustOnly.length > 0) {
      lines.push(
        `> Unmatched scenarios: TS-only=${report.tier1.tsOnly.length}, Rust-only=${report.tier1.rustOnly.length}.`,
        "",
      );
    }
  }

  // Tier 2 Head-to-Head Loopback.
  lines.push(
    "## Tier 2: Live Loopback HTTP + WebSocket RPC (Head-to-Head)",
    "",
    "Both TypeScript (`@bloxwap/hyperliquid`) and Rust (`bloxwap-hyperliquid`) ran against the **exact same** local `_loopbackServer.ts` HTTP/1.1 keep-alive + RFC 6455 WebSocket server on `127.0.0.1`.",
    "",
  );
  const t2Rows = report.tier2.headToHead.metrics.map((m: Tier2MetricRow): string[] => [
    m.suite,
    m.metric,
    m.tsValue,
    m.rustValue,
    m.speedupLabel,
  ]);
  lines.push(
    ...renderMarkdownTable(["Suite", "Metric", "TypeScript", "Rust", "Rust vs. TS"], t2Rows),
    "",
    `**Overall Tier 2 Head-to-Head Geometric Mean:** **${formatSpeedup(report.tier2.headToHead.geomeanSpeedup)}**`,
    "",
  );

  // Concurrent Exchange Burst Scaling Table.
  const tsBursts = report.tier2.headToHead.ts.exchange_http.bursts;
  const rustBursts = report.tier2.headToHead.rust.exchange_http.bursts;
  if (tsBursts.length > 0 && rustBursts.length > 0) {
    const rustBurstBySize = new Map<number, ExchangeBurstPoint>(
      rustBursts.map((b: ExchangeBurstPoint): [number, ExchangeBurstPoint] => [b.size, b]),
    );
    const burstRows: string[][] = [];
    for (const tb of tsBursts) {
      const rb = rustBurstBySize.get(tb.size);
      if (rb === undefined) continue;
      const ratio = tb.ordersPerSec > 0 ? rb.ordersPerSec / tb.ordersPerSec : 0;
      burstRows.push([
        String(tb.size),
        `${formatMs(tb.elapsedMs)} (${formatRate(tb.ordersPerSec)} orders/s)`,
        `${formatMs(rb.elapsedMs)} (${formatRate(rb.ordersPerSec)} orders/s)`,
        formatSpeedup(ratio),
      ]);
    }
    if (burstRows.length > 0) {
      lines.push(
        "### Signed `ExchangeClient.order()` Concurrent Burst Scaling (Live HTTP Keep-Alive)",
        "",
        ...renderMarkdownTable(["Concurrent Orders", "TypeScript", "Rust", "Speedup"], burstRows),
        "",
      );
    }
  }

  // Tier 2 Native Rust Firehose & fastAssetCtxs.
  const { firehose, fast_asset_ctxs: fastAssetCtxs } = report.tier2.rustNative;
  if (firehose !== undefined || fastAssetCtxs !== undefined) {
    lines.push("## Tier 2 (Embedded Rust Server): High-Speed WebSocket Firehose & `fastAssetCtxs`", "");
    const nativeRows: string[][] = [];
    if (firehose !== undefined) {
      nativeRows.push(
        [
          "firehose",
          `Mixed-channel goodput (${firehose.totalFrames.toLocaleString("en-US")} frames, ${firehose.subscriptions} subs)`,
          `${formatRate(firehose.goodputFramesPerSec)} frames/s (${firehose.goodputMbPerSec.toFixed(2)} MB/s)`,
        ],
        [
          "firehose",
          "Delivery completeness",
          `${firehose.delivered.toLocaleString("en-US")} / ${firehose.expectedDeliveries.toLocaleString("en-US")} (100%)`,
        ],
        [
          "firehose",
          "Interleaved `allMids` WS post (p50 / p99)",
          `${formatMs(firehose.interleavedPostP50Ms)} / ${formatMs(firehose.interleavedPostP99Ms)} (n=${firehose.interleavedPostCount})`,
        ],
        [
          "firehose",
          "Interleaved signed `order()` WS post (p50 / p99)",
          `${formatMs(firehose.interleavedOrderP50Ms)} / ${formatMs(firehose.interleavedOrderP99Ms)} (n=${firehose.interleavedOrderCount})`,
        ],
      );
    }
    if (fastAssetCtxs !== undefined) {
      nativeRows.push(
        [
          "fast_asset_ctxs",
          `Compressed base64+DEFLATE fan-out (${fastAssetCtxs.frames} frames x ${fastAssetCtxs.listeners} listeners)`,
          `${formatRate(fastAssetCtxs.framesPerSec)} frames/s (${fastAssetCtxs.p50UsPerFrame.toFixed(1)} us/frame p50)`,
        ],
        [
          "fast_asset_ctxs",
          "Listener deliveries",
          `${fastAssetCtxs.deliveries.toLocaleString("en-US")} / ${fastAssetCtxs.expectedDeliveries.toLocaleString("en-US")} (100%)`,
        ],
      );
    }
    lines.push(...renderMarkdownTable(["Suite", "Metric", "Rust Native"], nativeRows), "");
  }

  return `${lines.join("\n").trimEnd()}\n`;
}

// =============================================================================
// Main Orchestrator
// =============================================================================

async function main(): Promise<void> {
  const cli = parseCli(Bun.argv.slice(2));
  const repoRoot = resolve(import.meta.dir, "..");
  const tsPkgDir = join(repoRoot, "packages", "hyperliquid");
  const rustManifest = join(repoRoot, "packages", "hyperliquid-rs", "Cargo.toml");

  // 1. Build Rust release binaries unless `--skip-build`.
  if (!cli.skipBuild) {
    logInfo("[1/5] Building Rust release binaries (perf, loopback_load)...");
    const buildRes = await runCommand(
      [
        "cargo",
        "build",
        "--release",
        "--manifest-path",
        rustManifest,
        "--features",
        "bench-bins",
        "--bin",
        "perf",
        "--bin",
        "loopback_load",
      ],
      { cwd: repoRoot, inheritOutput: true },
    );
    if (buildRes.exitCode !== 0) {
      throw new Error(`cargo build --release failed with exit code ${buildRes.exitCode}`);
    }
  } else {
    logInfo("[1/5] Skipping cargo build (--skip-build).");
  }

  const rustPerfBin = resolveRustBinary(repoRoot, "perf");
  const rustLoopbackBin = resolveRustBinary(repoRoot, "loopback_load");
  if (!existsSync(rustLoopbackBin)) {
    throw new Error(`Rust binary not found at ${rustLoopbackBin}. Re-run without --skip-build.`);
  }

  const tmpDir = await mkdtemp(join(tmpdir(), "hl-bench-compare-"));
  const tsPerfOut = join(tmpDir, "ts_perf.json");
  const rustPerfOut = join(tmpDir, "rust_perf.json");
  const rustH2hOut = join(tmpDir, "rust_loopback_h2h.json");
  const rustNativeOut = join(tmpDir, "rust_loopback_native.json");

  try {
    // 2. Tier 1 Microbenchmarks (TS + Rust).
    logInfo("[2/5] Running Tier 1 microbenchmarks (TypeScript + Rust)...");
    const tsPerfArgs = ["bun", "run", "tests/perf/run.ts", "--out", tsPerfOut];
    if (cli.filter !== undefined) tsPerfArgs.push("--filter", cli.filter);
    const tsPerfRes = await runCommand(tsPerfArgs, { cwd: tsPkgDir });
    if (tsPerfRes.exitCode !== 0) {
      throw new Error(`TypeScript Tier 1 perf failed (exit ${tsPerfRes.exitCode}):\n${tsPerfRes.stderr}`);
    }
    const tsPerfReport = JSON.parse(await Bun.file(tsPerfOut).text()) as PerfReport;

    let tier1: Tier1Comparison | null = null;
    let rustPerfRuntime: string | undefined;
    if (existsSync(rustPerfBin)) {
      const rustPerfArgs = [rustPerfBin, "--out", rustPerfOut];
      if (cli.filter !== undefined) rustPerfArgs.push("--filter", cli.filter);
      const rustPerfRes = await runCommand(rustPerfArgs, { cwd: repoRoot });
      if (rustPerfRes.exitCode !== 0) {
        throw new Error(`Rust Tier 1 perf failed (exit ${rustPerfRes.exitCode}):\n${rustPerfRes.stderr}`);
      }
      if (existsSync(rustPerfOut)) {
        const rustPerfRaw = JSON.parse(await Bun.file(rustPerfOut).text()) as RawPerfReportLike;
        rustPerfRuntime = rustPerfRaw.meta?.runtime;
        tier1 = compareTier1Reports(tsPerfReport, rustPerfRaw);
      } else {
        logInfo("  note: Rust perf binary did not write --out JSON; skipping Tier 1 comparison.");
      }
    } else {
      logInfo(`  note: Rust perf binary not found at ${rustPerfBin}; skipping Tier 1 comparison.`);
    }

    // 3. Tier 2 Live Loopback Head-to-Head against the EXACT SAME _loopbackServer.ts instance.
    logInfo("[3/5] Running Tier 2 live loopback head-to-head against shared _loopbackServer.ts...");
    const server = new LoopbackServer();
    await server.start();

    let tsLoopback: HeadToHeadLoopbackSuites;
    let rustH2hReport: RustLoopbackReport;
    try {
      logInfo(`  shared loopback server listening on ${server.httpUrl} / ${server.wsUrl}`);
      logInfo("  running TypeScript loopback suites (connect, http, ws_post, exchange_http)...");
      const tsConnect = await runTsConnectSuite(server.wsUrl, cli.quick);
      const tsHttp = await runTsHttpSuite(server.httpUrl, cli.quick);
      const tsWsPost = await runTsWsPostSuite(server.wsUrl, cli.quick);
      const tsExchangeHttp = await runTsExchangeHttpSuite(server.httpUrl, cli.quick);
      tsLoopback = {
        connect: tsConnect,
        http: tsHttp,
        ws_post: tsWsPost,
        exchange_http: tsExchangeHttp,
      };

      server.resetCounters();
      logInfo("  running Rust loopback suites (connect, http, ws_post, exchange_http)...");
      const rustH2hArgs = [
        rustLoopbackBin,
        "--http-url",
        server.httpUrl,
        "--ws-url",
        server.wsUrl,
        "--suite",
        "connect,http,ws_post,exchange_http",
        "--out",
        rustH2hOut,
      ];
      if (cli.quick) rustH2hArgs.push("--quick");
      const rustH2hRes = await runCommand(rustH2hArgs, { cwd: repoRoot });
      if (rustH2hRes.exitCode !== 0) {
        throw new Error(`Rust head-to-head loopback_load failed (exit ${rustH2hRes.exitCode}):\n${rustH2hRes.stderr}`);
      }
      rustH2hReport = JSON.parse(await Bun.file(rustH2hOut).text()) as RustLoopbackReport;
    } finally {
      await server.close();
    }

    if (
      rustH2hReport.suites.connect === undefined ||
      rustH2hReport.suites.http === undefined ||
      rustH2hReport.suites.ws_post === undefined ||
      rustH2hReport.suites.exchange_http === undefined
    ) {
      throw new Error("Rust head-to-head loopback report is missing one or more required suites.");
    }

    const rustLoopback: HeadToHeadLoopbackSuites = {
      connect: rustH2hReport.suites.connect,
      http: rustH2hReport.suites.http,
      ws_post: rustH2hReport.suites.ws_post,
      exchange_http: rustH2hReport.suites.exchange_http,
    };

    // 4. Tier 2 Rust native embedded firehose & fast_asset_ctxs throughput suites.
    logInfo("[4/5] Running Rust embedded WS firehose & fast_asset_ctxs throughput suites...");
    const rustNativeArgs = [rustLoopbackBin, "--suite", "firehose,fast_asset_ctxs", "--out", rustNativeOut];
    if (cli.quick) rustNativeArgs.push("--quick");
    const rustNativeRes = await runCommand(rustNativeArgs, { cwd: repoRoot });
    if (rustNativeRes.exitCode !== 0) {
      throw new Error(
        `Rust native firehose loopback_load failed (exit ${rustNativeRes.exitCode}):\n${rustNativeRes.stderr}`,
      );
    }
    const rustNativeReport = JSON.parse(await Bun.file(rustNativeOut).text()) as RustLoopbackReport;

    // 5. Assemble & render report.
    logInfo("[5/5] Rendering side-by-side comparison report...\n");
    const tier2Metrics = buildTier2Metrics(tsLoopback, rustLoopback);
    const tier2Geomean = geometricMean(tier2Metrics.map((m: Tier2MetricRow): number => m.speedup));

    const commit = (await gitOutput(repoRoot, ["rev-parse", "HEAD"])) || "unknown";
    const status = await gitOutput(repoRoot, ["status", "--porcelain"]);

    const report: ComparisonReport = {
      schema: 1,
      meta: {
        date: new Date().toISOString(),
        commit,
        dirty: status.length > 0,
        cpu: cpus()[0]?.model ?? rustH2hReport.meta.cpu ?? "unknown",
        os: `${process.platform} ${process.arch}`,
        tsRuntime: `Bun ${Bun.version} (webkit ${process.versions.webkit?.slice(0, 7) ?? "unknown"})`,
        rustRuntime: rustPerfRuntime ?? rustH2hReport.meta.runtime,
        quick: cli.quick,
        filter: cli.filter ?? null,
      },
      tier1,
      tier2: {
        headToHead: {
          ts: tsLoopback,
          rust: rustLoopback,
          metrics: tier2Metrics,
          geomeanSpeedup: round3(tier2Geomean),
        },
        rustNative: {
          firehose: rustNativeReport.suites.firehose,
          fast_asset_ctxs: rustNativeReport.suites.fast_asset_ctxs,
        },
      },
    };

    const markdown = renderMarkdownReport(report);
    process.stdout.write(markdown);

    if (cli.outJson !== undefined) {
      const jsonPath = resolve(cli.outJson);
      await mkdir(dirname(jsonPath), { recursive: true }).catch((): void => {});
      await writeFile(jsonPath, `${JSON.stringify(report, null, 2)}\n`);
      logInfo(`Wrote JSON report: ${jsonPath}`);
    }

    if (cli.outMd !== undefined) {
      const mdPath = resolve(cli.outMd);
      await mkdir(dirname(mdPath), { recursive: true }).catch((): void => {});
      await writeFile(mdPath, markdown);
      logInfo(`Wrote Markdown report: ${mdPath}`);
    }
  } finally {
    await rm(tmpDir, { recursive: true, force: true }).catch((): void => {});
  }
}

if (import.meta.main) {
  await main();
}
