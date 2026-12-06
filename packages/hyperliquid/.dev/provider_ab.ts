/**
 * A/B latency and freshness check: the same `/info` reads against two upstreams, side by side.
 *
 * Each round fires every request type at both upstreams at the same instant, so the latency
 * columns compare like with like and the freshness column (B's `time` minus A's) shows which
 * side serves newer state. Responses whose shape differs from A's — an error, a missing key,
 * an array where A returned an object — are counted as mismatches: that is how an upstream
 * that only partially implements the info API shows up.
 *
 * Both upstreams draw from one weight budget (half the public API's 1200/min by default), so a
 * run never trips a 429 on the native side even with the app sharing the same IP. When no
 * `--user` is given, an active address is taken from the latest BTC trade on upstream A.
 *
 * The B upstream's bearer token is read from `HL_AB_B_TOKEN` (and A's from `HL_AB_A_TOKEN`) so
 * it never lands in shell history; providers that embed the key in the URL need neither.
 *
 * @example Native vs Hydromancer
 * ```sh
 * HL_AB_B_TOKEN=... bun run .dev/provider_ab.ts --b-url https://api.hydromancer.xyz --b-name hydromancer
 * ```
 *
 * @example Native vs a key-in-URL provider, more rounds, JSON report
 * ```sh
 * bun run .dev/provider_ab.ts --b-url https://example.quiknode.pro/<key> --rounds 100 --out ab.json
 * ```
 *
 * @example Only order books, for two coins
 * ```sh
 * bun run .dev/provider_ab.ts --b-url https://api.hydromancer.xyz --types l2Book --coins BTC,ETH
 * ```
 * @module
 */

import { writeFile } from "node:fs/promises";
import { parseArgs } from "node:util";
import { TokenBucketRateLimiter } from "../src/transport/_rateLimiter.ts";
import { MAINNET_API_URL } from "../src/transport/http/mod.ts";

/** One upstream under test. */
interface Upstream {
  name: string;
  infoUrl: string;
  /** Origin only, for output: key-in-URL providers carry the secret in the path. */
  display: string;
  headers: Record<string, string>;
}

/** A request type in the probe set: how to build its payload and what it costs against the budget. */
interface Probe {
  type: string;
  /** Builds one payload per round; several when a probe fans out across coins. */
  payloads(ctx: { user: string; coins: string[] }): Record<string, unknown>[];
  /** Base weight from the public API's rate-limit table. */
  weight: number;
  /** Extra weight per this many returned items, for the endpoints the API surcharges. */
  perItems?: number;
  /** Pulls the server timestamp out of a response, for the freshness comparison. */
  time?(body: unknown): number | undefined;
}

/** One request's outcome. */
interface Sample {
  ok: boolean;
  status: number;
  /** Headers received, in ms from dispatch. */
  ttfbMs: number;
  /** Full body received, in ms from dispatch. */
  totalMs: number;
  body?: unknown;
  error?: string;
}

const timeField = (body: unknown): number | undefined =>
  typeof body === "object" && body !== null && typeof (body as { time?: unknown }).time === "number"
    ? (body as { time: number }).time
    : undefined;

/** Weights follow https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/rate-limits-and-user-limits. */
const PROBES: Probe[] = [
  { type: "allMids", payloads: () => [{ type: "allMids" }], weight: 2 },
  {
    type: "l2Book",
    payloads: ({ coins }) => coins.map((coin) => ({ type: "l2Book", coin })),
    weight: 2,
    time: timeField,
  },
  {
    type: "clearinghouseState",
    payloads: ({ user }) => [{ type: "clearinghouseState", user }],
    weight: 2,
    time: timeField,
  },
  { type: "openOrders", payloads: ({ user }) => [{ type: "openOrders", user }], weight: 20 },
  { type: "userFills", payloads: ({ user }) => [{ type: "userFills", user }], weight: 20, perItems: 20 },
  { type: "metaAndAssetCtxs", payloads: () => [{ type: "metaAndAssetCtxs" }], weight: 20 },
];

const { values: args } = parseArgs({
  options: {
    "a-url": { type: "string", default: MAINNET_API_URL },
    "a-name": { type: "string", default: "native" },
    "b-url": { type: "string" },
    "b-name": { type: "string", default: "b" },
    rounds: { type: "string", default: "30" },
    warmup: { type: "string", default: "2" },
    budget: { type: "string", default: "600" },
    types: { type: "string" },
    coins: { type: "string", default: "BTC,ETH" },
    user: { type: "string" },
    timeout: { type: "string", default: "10000" },
    out: { type: "string" },
  },
});

if (args["b-url"] === undefined) {
  console.error("Missing --b-url (the upstream to compare against native). See the header of this file for examples.");
  process.exit(2);
}

/** Accepts either a base URL or one already ending in `/info`. */
function infoUrl(base: string): string {
  const trimmed = base.replace(/\/+$/, "");
  return trimmed.endsWith("/info") ? trimmed : `${trimmed}/info`;
}

function upstream(name: string, base: string, token: string | undefined): Upstream {
  const headers: Record<string, string> = { "Content-Type": "application/json" };
  if (token) headers.Authorization = `Bearer ${token}`;
  const url = infoUrl(base);
  return { name, infoUrl: url, display: new URL(url).origin, headers };
}

const A = upstream(args["a-name"], args["a-url"], process.env.HL_AB_A_TOKEN);
const B = upstream(args["b-name"], args["b-url"], process.env.HL_AB_B_TOKEN);
const ROUNDS = Number(args.rounds);
const WARMUP = Number(args.warmup);
const TIMEOUT_MS = Number(args.timeout);
const COINS = args.coins
  .split(",")
  .map((coin) => coin.trim())
  .filter(Boolean);
const wanted = args.types?.split(",").map((type) => type.trim());
const probes = wanted ? PROBES.filter((probe) => wanted.includes(probe.type)) : PROBES;
if (probes.length === 0) {
  console.error(`No probes match --types ${args.types}. Known: ${PROBES.map((probe) => probe.type).join(", ")}`);
  process.exit(2);
}

/** Both upstreams share one bucket: the cheaper bound, and the native side is the one that bans. */
const budget = Number(args.budget);
const limiter = new TokenBucketRateLimiter(budget, budget);

async function send(target: Upstream, payload: Record<string, unknown>): Promise<Sample> {
  const start = performance.now();
  try {
    const response = await fetch(target.infoUrl, {
      method: "POST",
      headers: target.headers,
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
    const ttfbMs = performance.now() - start;
    const text = await response.text();
    const totalMs = performance.now() - start;
    if (!response.ok) return { ok: false, status: response.status, ttfbMs, totalMs, error: text.slice(0, 200) };
    try {
      return { ok: true, status: response.status, ttfbMs, totalMs, body: JSON.parse(text) };
    } catch {
      return { ok: false, status: response.status, ttfbMs, totalMs, error: `non-JSON body: ${text.slice(0, 200)}` };
    }
  } catch (error) {
    const totalMs = performance.now() - start;
    return {
      ok: false,
      status: 0,
      ttfbMs: totalMs,
      totalMs,
      error: error instanceof Error ? error.message : String(error),
    };
  }
}

/** Coarse structural fingerprint: enough to catch "different endpoint semantics", not value drift. */
function shape(body: unknown): string {
  if (Array.isArray(body)) return "array";
  if (body === null || typeof body !== "object") return typeof body;
  return `{${Object.keys(body).sort().join(",")}}`;
}

function cost(probe: Probe, sample: Sample): number {
  if (!probe.perItems || !Array.isArray(sample.body)) return 0;
  return Math.floor(sample.body.length / probe.perItems);
}

async function discoverUser(): Promise<string> {
  await limiter.acquire(20);
  const sample = await send(A, { type: "recentTrades", coin: COINS[0] ?? "BTC" });
  const trades = sample.body as { users?: [string, string] }[] | undefined;
  const user = Array.isArray(trades) ? trades.find((trade) => trade.users)?.users?.[0] : undefined;
  if (!user)
    throw new Error(`Could not discover an active user from ${A.name}; pass --user. (${sample.error ?? "no trades"})`);
  return user;
}

/** Per-probe accumulator. */
interface Tally {
  a: Sample[];
  b: Sample[];
  /** B's server time minus A's, per pair where both carried one. */
  freshnessMs: number[];
  /** Pairs where B finished first. */
  bWins: number;
  shapeMismatches: number;
  /** First mismatch seen, so the report can show what differed. */
  mismatchExample?: string;
}

const user = args.user ?? (await discoverUser());
const ctx = { user, coins: COINS };
const tallies = new Map<string, Tally>(
  probes.map((probe) => [probe.type, { a: [], b: [], freshnessMs: [], bWins: 0, shapeMismatches: 0 }]),
);
const roundWeight = probes.reduce((sum, probe) => sum + probe.weight * probe.payloads(ctx).length * 2, 0);

console.log(`A: ${A.name}  ${A.display}`);
console.log(`B: ${B.name}  ${B.display}${B.headers.Authorization ? "  (bearer token set)" : ""}`);
console.log(`user ${user}  coins ${COINS.join(",")}  rounds ${ROUNDS} (+${WARMUP} warm-up)  budget ${budget}/min`);
console.log(`~${roundWeight} weight per round → at least ${((roundWeight / budget) * 60).toFixed(1)}s per round\n`);

for (let round = 0; round < WARMUP + ROUNDS; round++) {
  const measured = round >= WARMUP;
  for (const probe of probes) {
    for (const payload of probe.payloads(ctx)) {
      await limiter.acquire(probe.weight * 2);
      const [a, b] = await Promise.all([send(A, payload), send(B, payload)]);
      limiter.charge(cost(probe, a) + cost(probe, b));
      if (!measured) continue;

      const tally = tallies.get(probe.type)!;
      tally.a.push(a);
      tally.b.push(b);
      if (a.ok && b.ok) {
        if (b.totalMs < a.totalMs) tally.bWins++;
        const aTime = probe.time?.(a.body);
        const bTime = probe.time?.(b.body);
        if (aTime !== undefined && bTime !== undefined) tally.freshnessMs.push(bTime - aTime);
      }
      const aShape = a.ok ? shape(a.body) : `error ${a.status}`;
      const bShape = b.ok ? shape(b.body) : `error ${b.status}`;
      if (aShape !== bShape) {
        tally.shapeMismatches++;
        tally.mismatchExample ??= `${A.name}: ${aShape} | ${B.name}: ${bShape}${b.error ? ` — ${b.error}` : ""}`;
      }
      // Bodies can be megabytes (metaAndAssetCtxs, userFills); only shapes and timings are kept.
      delete a.body;
      delete b.body;
    }
  }
  if (measured) process.stdout.write(`\rround ${round - WARMUP + 1}/${ROUNDS}`);
}
process.stdout.write("\n\n");

function quantile(sorted: number[], q: number): number {
  if (sorted.length === 0) return Number.NaN;
  const index = Math.min(sorted.length - 1, Math.max(0, Math.ceil(q * sorted.length) - 1));
  return sorted[index]!;
}

function summarize(samples: Sample[]) {
  const ok = samples.filter((sample) => sample.ok);
  const total = ok.map((sample) => sample.totalMs).sort((x, y) => x - y);
  const ttfb = ok.map((sample) => sample.ttfbMs).sort((x, y) => x - y);
  const errors: Record<string, number> = {};
  for (const sample of samples)
    if (!sample.ok) errors[sample.status || "network"] = (errors[sample.status || "network"] ?? 0) + 1;
  return {
    n: samples.length,
    ok: ok.length,
    errors,
    p50: quantile(total, 0.5),
    p95: quantile(total, 0.95),
    p99: quantile(total, 0.99),
    ttfbP50: quantile(ttfb, 0.5),
  };
}

const ms = (value: number) => (Number.isNaN(value) ? "—" : value.toFixed(0));
const report = probes.map((probe) => {
  const tally = tallies.get(probe.type)!;
  const pairs = Math.min(tally.a.filter((sample) => sample.ok).length, tally.b.filter((sample) => sample.ok).length);
  const freshness = [...tally.freshnessMs].sort((x, y) => x - y);
  return {
    type: probe.type,
    a: summarize(tally.a),
    b: summarize(tally.b),
    bWinRate: pairs === 0 ? Number.NaN : tally.bWins / pairs,
    freshnessMsP50: quantile(freshness, 0.5),
    shapeMismatches: tally.shapeMismatches,
    mismatchExample: tally.mismatchExample,
  };
});

console.table(
  report.map((row) => ({
    type: row.type,
    [`${A.name} p50/p95`]: `${ms(row.a.p50)} / ${ms(row.a.p95)}`,
    [`${B.name} p50/p95`]: `${ms(row.b.p50)} / ${ms(row.b.p95)}`,
    "ttfb p50 A/B": `${ms(row.a.ttfbP50)} / ${ms(row.b.ttfbP50)}`,
    [`${B.name} faster`]: Number.isNaN(row.bWinRate) ? "—" : `${(row.bWinRate * 100).toFixed(0)}%`,
    [`${B.name} fresher by`]: Number.isNaN(row.freshnessMsP50) ? "—" : `${row.freshnessMsP50.toFixed(0)}ms`,
    [`ok ${A.name}/${B.name}`]: `${row.a.ok}/${row.a.n} · ${row.b.ok}/${row.b.n}`,
    mismatches: row.shapeMismatches,
  })),
);
console.log(
  "Latencies in ms (full body received). Freshness is the median of B.time − A.time; positive means B is newer.",
);

for (const row of report) {
  const errorsA = Object.entries(row.a.errors);
  const errorsB = Object.entries(row.b.errors);
  if (errorsA.length) console.log(`  ${row.type}: ${A.name} errors ${errorsA.map(([k, v]) => `${k}×${v}`).join(", ")}`);
  if (errorsB.length) console.log(`  ${row.type}: ${B.name} errors ${errorsB.map(([k, v]) => `${k}×${v}`).join(", ")}`);
  if (row.mismatchExample) console.log(`  ${row.type}: shape mismatch — ${row.mismatchExample}`);
}

if (args.out) {
  await writeFile(
    args.out,
    JSON.stringify(
      {
        at: new Date().toISOString(),
        a: { name: A.name, origin: A.display },
        b: { name: B.name, origin: B.display },
        user,
        coins: COINS,
        rounds: ROUNDS,
        report,
      },
      null,
      2,
    ),
  );
  console.log(`\nWrote ${args.out}`);
}
