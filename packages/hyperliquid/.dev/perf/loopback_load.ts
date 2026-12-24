/**
 * Tier 2 hermetic local-loopback benchmark & soak suite for Bun and Node.
 *
 * Unlike `tests/perf/` (in-memory mocks for paired PR CPU gating), this suite runs real
 * `WebSocketTransport` and `HttpTransport` traffic over localhost TCP (`127.0.0.1`) with real
 * RFC 6455 framing, HTTP/1.1 keep-alive, fault injection, event-loop lag monitoring, tail
 * latency tracking, and memory / internal-table leak checks.
 *
 * @example Run all suites (default profile, ~20–25 s)
 * ```sh
 * bun run .dev/perf/loopback_load.ts
 * node .dev/perf/loopback_load.ts
 * ```
 *
 * @example Quick CI / smoke profile (~6–8 s) with SLO gating
 * ```sh
 * bun run .dev/perf/loopback_load.ts --quick --gate
 * node .dev/perf/loopback_load.ts --quick --gate
 * ```
 *
 * @example 60-second soak writing a JSON report
 * ```sh
 * bun run .dev/perf/loopback_load.ts --suite soak --soak-sec 60 --out /tmp/soak.json
 * ```
 * @module
 */

import { mkdir, writeFile } from "node:fs/promises";
import { cpus } from "node:os";
import { dirname } from "node:path";
import { monitorEventLoopDelay } from "node:perf_hooks";
import { deflateRawSync } from "node:zlib";
import { ExchangeClient } from "../../src/api/exchange/client.ts";
import { _setForceStreamDecompressForTests } from "../../src/api/subscription/_methods/_base/_decompress.ts";
import { SubscriptionClient } from "../../src/api/subscription/client.ts";
import type { ISubscription } from "../../src/transport/_base.ts";
import { HttpTransport } from "../../src/transport/http/mod.ts";
import { WebSocketQuota, WebSocketTransport } from "../../src/transport/websocket/mod.ts";
import { encodeWsTextFrame, LoopbackServer, type LoopbackWsConnection } from "./_loopbackServer.ts";

// =============================================================================
// Statistics & event-loop lag probe
// =============================================================================

/** Nearest-rank percentile of a numeric list (non-mutating). */
export function percentile(values: readonly number[], q: number): number {
  if (values.length === 0) return 0;
  const sorted = [...values].sort((a, b) => a - b);
  const rank = Math.ceil(q * sorted.length) - 1;
  return sorted[Math.min(Math.max(rank, 0), sorted.length - 1)]!;
}

/** Rounds to 2 decimal places for compact JSON & table output. */
function round2(n: number): number {
  return Number.isFinite(n) ? Math.round(n * 100) / 100 : 0;
}

/** Event-loop lag summary collected over one benchmark window. */
export interface EventLoopLagSummary {
  samples: number;
  p50Ms: number;
  p99Ms: number;
  maxMs: number;
  stallsOver16ms: number;
  stallsOver50ms: number;
  histogramP99Ms: number | null;
  histogramMaxMs: number | null;
}

/**
 * Dual event-loop stall monitor:
 * 1. Lightweight 5 ms `setTimeout` drift canary (works identically on Bun and Node).
 * 2. `perf_hooks.monitorEventLoopDelay({ resolution: 1 })` when supported by the runtime.
 */
export class EventLoopProbe {
  private readonly _intervalMs: number;
  private readonly _driftsMs: number[] = [];
  private _timer: ReturnType<typeof setTimeout> | undefined;
  private _expected = 0;
  private _running = false;
  private _histogram: ReturnType<typeof monitorEventLoopDelay> | undefined;

  constructor(intervalMs = 5) {
    this._intervalMs = intervalMs;
  }

  /** Number of timer-drift samples recorded so far. */
  get samples(): number {
    return this._driftsMs.length;
  }

  start(): void {
    if (this._running) return;
    this._running = true;
    this._driftsMs.length = 0;
    try {
      this._histogram = monitorEventLoopDelay({ resolution: 1 });
      this._histogram.enable();
    } catch {
      this._histogram = undefined;
    }
    this._expected = performance.now() + this._intervalMs;
    const tick = (): void => {
      if (!this._running) return;
      const now = performance.now();
      this._driftsMs.push(Math.max(0, now - this._expected));
      this._expected = now + this._intervalMs;
      this._timer = setTimeout(tick, this._intervalMs);
      (this._timer as unknown as { unref?: () => void }).unref?.();
    };
    this._timer = setTimeout(tick, this._intervalMs);
    (this._timer as unknown as { unref?: () => void }).unref?.();
  }

  stop(): EventLoopLagSummary {
    this._running = false;
    if (this._timer !== undefined) {
      clearTimeout(this._timer);
      this._timer = undefined;
    }
    let histogramP99Ms: number | null = null;
    let histogramMaxMs: number | null = null;
    if (this._histogram !== undefined) {
      try {
        this._histogram.disable();
        const p99 = this._histogram.percentile(99) / 1e6;
        const max = this._histogram.max / 1e6;
        if (Number.isFinite(p99) && p99 >= 0) histogramP99Ms = round2(p99);
        if (Number.isFinite(max) && max >= 0) histogramMaxMs = round2(max);
      } catch {
        // Runtime histogram unavailable; timer-drift canary remains authoritative.
      }
      this._histogram = undefined;
    }

    let stallsOver16ms = 0;
    let stallsOver50ms = 0;
    for (const d of this._driftsMs) {
      if (d > 16) stallsOver16ms++;
      if (d > 50) stallsOver50ms++;
    }
    return {
      samples: this._driftsMs.length,
      p50Ms: round2(percentile(this._driftsMs, 0.5)),
      p99Ms: round2(percentile(this._driftsMs, 0.99)),
      maxMs: round2(this._driftsMs.length > 0 ? Math.max(...this._driftsMs) : 0),
      stallsOver16ms,
      stallsOver50ms,
      histogramP99Ms,
      histogramMaxMs,
    };
  }
}

/** One SLO assertion recorded by a Tier 2 suite. */
export interface SloCheck {
  suite: string;
  name: string;
  passed: boolean;
  actual: string;
  budget: string;
}

/** Complete JSON report emitted by {@linkcode runLoopbackBenchmarks}. */
export interface LoopbackReport {
  schema: 1;
  meta: {
    runtime: string;
    cpu: string;
    os: string;
    date: string;
    quick: boolean;
    soakSec: number;
  };
  results: Record<string, unknown>;
  slos: SloCheck[];
  passed: boolean;
}

/** Options controlling which Tier 2 suites run and how long they run. */
export interface LoopbackOptions {
  quick?: boolean;
  soakSec?: number;
  suites?: readonly string[];
}

const ALL_SUITES = ["connect", "reconnect", "firehose", "fast_asset_ctxs", "http", "soak"] as const;
// Deterministic synthetic unfunded secp256k1 scalar for offline loopback signing benchmarks.
const TEST_PRIVATE_KEY = `0x${"1".repeat(64)}` as const;

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** Waits until `predicate()` returns true or throws after `timeoutMs`. */
async function waitFor(predicate: () => boolean, timeoutMs: number, label: string): Promise<void> {
  const deadline = performance.now() + timeoutMs;
  while (!predicate()) {
    if (performance.now() >= deadline) {
      throw new Error(`Timed out after ${timeoutMs} ms waiting for ${label}`);
    }
    await sleep(2);
  }
}

/** Ordinary least-squares slope in MB/min from `(timeSec, heapMB)` samples. */
export function linearSlopeMBPerMin(samples: readonly { tSec: number; heapMB: number }[]): number {
  if (samples.length < 2) return 0;
  let sumX = 0;
  let sumY = 0;
  let sumXX = 0;
  let sumXY = 0;
  for (const s of samples) {
    sumX += s.tSec;
    sumY += s.heapMB;
    sumXX += s.tSec * s.tSec;
    sumXY += s.tSec * s.heapMB;
  }
  const n = samples.length;
  const denom = n * sumXX - sumX * sumX;
  if (denom === 0) return 0;
  const mbPerSec = (n * sumXY - sumX * sumY) / denom;
  return round2(mbPerSec * 60);
}

/** Reads private SDK table sizes for post-drain leak verification. */
function inspectTransportTables(transport: WebSocketTransport): Record<string, number> {
  const raw = transport as unknown as {
    _hlEvents: {
      _channels: Map<
        string,
        { bare?: unknown; primary?: Map<string, unknown>; compound?: Map<string, Map<string, unknown>> }
      >;
    };
    _subscriptionManager: { _subscriptions: Map<string, unknown> };
    _dispatcher: {
      _queue: Set<unknown>;
      _posts: Map<number, unknown>;
      _byEchoId: Map<string, unknown[]>;
      _echoFifo: unknown[];
      _echoHead: number;
      _terminating: Set<unknown>;
    };
  };
  let routedSlots = 0;
  for (const ch of raw._hlEvents._channels.values()) {
    if (ch.bare !== undefined) routedSlots++;
    if (ch.primary !== undefined) routedSlots += ch.primary.size;
    if (ch.compound !== undefined) {
      for (const inner of ch.compound.values()) routedSlots += inner.size;
    }
  }
  return {
    subscriptions: raw._subscriptionManager._subscriptions.size,
    dispatcherQueue: raw._dispatcher._queue.size,
    dispatcherPosts: raw._dispatcher._posts.size,
    dispatcherByEchoId: raw._dispatcher._byEchoId.size,
    dispatcherEchoFifoLive: raw._dispatcher._echoFifo.length - raw._dispatcher._echoHead,
    dispatcherTerminating: raw._dispatcher._terminating.size,
    eventTargetSlots: routedSlots,
    quotaSubscriptions: transport.quota.subscriptions,
    quotaUniqueUsers: transport.quota.uniqueUsers,
  };
}

// =============================================================================
// Suite 1: Connection speed (TTFF, TTFR, warmup overlap, 10-socket fan-out)
// =============================================================================

async function runConnectSuite(quick: boolean, slos: SloCheck[]): Promise<Record<string, unknown>> {
  const server = new LoopbackServer();
  await server.start();
  const rounds = quick ? 5 : 15;
  const connectMs: number[] = [];
  const firstSubMs: number[] = [];
  const firstFrameMs: number[] = [];
  const firstPostMs: number[] = [];

  try {
    // 1. Cold & warm TTFF / TTFR step breakdown
    for (let r = 0; r < rounds; r++) {
      const quota = new WebSocketQuota({ maxConnectionAttemptsPerMinute: null });
      const t0 = performance.now();
      const transport = new WebSocketTransport({ url: server.wsUrl, quota });
      await transport.ready();
      const tOpen = performance.now();

      const client = new SubscriptionClient({ transport });
      let resolveFirstFrame: (() => void) | undefined;
      const gotFrame = new Promise<void>((resolve) => {
        resolveFirstFrame = resolve;
      });
      await client.l2Book({ coin: "BTC" }, () => {
        resolveFirstFrame?.();
        resolveFirstFrame = undefined;
      });
      const tSub = performance.now();

      server.lastConnection!.sendText(
        JSON.stringify({
          channel: "l2Book",
          data: {
            coin: "BTC",
            time: Date.now(),
            levels: [[{ px: "97000", sz: "1", n: 1 }], [{ px: "97001", sz: "1", n: 1 }]],
          },
        }),
      );
      await gotFrame;
      const tFrame = performance.now();

      const tPostStart = performance.now();
      await transport.request("info", { type: "allMids" });
      const tPost = performance.now();

      connectMs.push(tOpen - t0);
      firstSubMs.push(tSub - tOpen);
      firstFrameMs.push(tFrame - t0);
      firstPostMs.push(tPost - tPostStart);

      transport.close();
    }

    // 2. Overlapped ExchangeClient.warmup() + transport.ready()
    const tOverlapStart = performance.now();
    const overlapTransport = new WebSocketTransport({
      url: server.wsUrl,
      quota: new WebSocketQuota({ maxConnectionAttemptsPerMinute: null }),
    });
    const exchange = new ExchangeClient({ transport: overlapTransport, wallet: TEST_PRIVATE_KEY });
    await Promise.all([overlapTransport.ready(), exchange.warmup()]);
    const overlappedReadyWarmupMs = round2(performance.now() - tOverlapStart);
    overlapTransport.close();

    // 3. 10 concurrent sockets sharing one WebSocketQuota (server per-IP limit)
    const sharedQuota = new WebSocketQuota({ maxConnections: 10, maxConnectionAttemptsPerMinute: 30 });
    const tFanStart = performance.now();
    const transports = Array.from(
      { length: 10 },
      () => new WebSocketTransport({ url: server.wsUrl, quota: sharedQuota }),
    );
    await Promise.all(transports.map((t) => t.ready()));
    const fanout10ConnectMs = round2(performance.now() - tFanStart);
    for (const t of transports) t.close();

    const warmConnect = connectMs.slice(1);
    const warmFirstFrame = firstFrameMs.slice(1);
    const warmConnectP95Ms = round2(percentile(warmConnect, 0.95));
    const warmFirstFrameP95Ms = round2(percentile(warmFirstFrame, 0.95));

    slos.push(
      {
        suite: "connect",
        name: "warm_connect_p95_ms",
        passed: warmConnectP95Ms <= 50,
        actual: `${warmConnectP95Ms} ms`,
        budget: "<= 50 ms",
      },
      {
        suite: "connect",
        name: "warm_ttff_p95_ms",
        passed: warmFirstFrameP95Ms <= 75,
        actual: `${warmFirstFrameP95Ms} ms`,
        budget: "<= 75 ms",
      },
    );

    return {
      rounds,
      coldConnectMs: round2(connectMs[0]!),
      warmConnectP50Ms: round2(percentile(warmConnect, 0.5)),
      warmConnectP95Ms,
      firstSubP50Ms: round2(percentile(firstSubMs.slice(1), 0.5)),
      warmFirstFrameP50Ms: round2(percentile(warmFirstFrame, 0.5)),
      warmFirstFrameP95Ms,
      firstPostP50Ms: round2(percentile(firstPostMs.slice(1), 0.5)),
      overlappedReadyWarmupMs,
      fanout10ConnectMs,
    };
  } finally {
    await server.close();
  }
}

// =============================================================================
// Suite 2: Reconnection (clean 1000 rotation, abrupt 1006 mid-resub flap, silent blackholes)
// =============================================================================

async function runReconnectSuite(quick: boolean, slos: SloCheck[]): Promise<Record<string, unknown>> {
  const server = new LoopbackServer({ rewriteEchoes: true });
  await server.start();
  const subsCount = quick ? 100 : 300;
  const rotations = quick ? 3 : 5;

  try {
    // --- 2a. Clean 1000 "Expired" rotations with rewritten echoes ---
    const probe = new EventLoopProbe(5);
    const cleanQuota = new WebSocketQuota({ maxConnectionAttemptsPerMinute: null });
    const cleanTransport = new WebSocketTransport({
      url: server.wsUrl,
      quota: cleanQuota,
      reconnect: { stableTimeout: 50 },
    });
    await cleanTransport.ready();
    const client = new SubscriptionClient({ transport: cleanTransport });

    let liveTag = 0;
    let resolveLive: (() => void) | undefined;
    await client.l2Book({ coin: "ROT0" }, (ev) => {
      if (ev.time === liveTag) {
        resolveLive?.();
        resolveLive = undefined;
      }
    });
    await Promise.all(
      Array.from({ length: subsCount - 1 }, (_, i) => client.l2Book({ coin: `ROT${i + 1}` }, () => {})),
    );

    const rotationMs: number[] = [];
    probe.start();
    for (let r = 0; r < rotations; r++) {
      // Let stableTimeout reset retryCount to 0 (matching routine 24h Hyperliquid rotation).
      await sleep(70);
      const prevConn = server.lastConnection!;
      const expectedUpgrade = server.wsUpgradeCount + 1;
      liveTag = 10_000 + r;
      const gotLive = new Promise<void>((resolve) => {
        resolveLive = resolve;
      });

      const tDrop = performance.now();
      prevConn.cleanRotate("Expired");

      // Wait until the replacement socket has received and echoed all N resubscribes.
      await waitFor(
        () =>
          server.wsUpgradeCount >= expectedUpgrade &&
          server.lastConnection !== prevConn &&
          server.lastConnection!.subscribesReceived >= subsCount,
        5_000,
        "clean rotation resubscribe completion",
      );
      server.lastConnection!.sendText(
        JSON.stringify({
          channel: "l2Book",
          data: {
            coin: "ROT0",
            time: liveTag,
            levels: [[{ px: "97000", sz: "1", n: 1 }], [{ px: "97001", sz: "1", n: 1 }]],
          },
        }),
      );
      await gotLive;
      rotationMs.push(performance.now() - tDrop);
    }
    const cleanLag = probe.stop();
    cleanTransport.close();

    // --- 2b. Abrupt 1006 drop + mid-resubscribe flap + interleaved post under paced quota ---
    const pacedQuota = new WebSocketQuota({ rateLimit: {}, maxConnectionAttemptsPerMinute: null });
    const flapTransport = new WebSocketTransport({
      url: server.wsUrl,
      quota: pacedQuota,
      reconnect: { reconnectionDelay: 25, stableTimeout: 50 },
    });
    await flapTransport.ready();
    const flapClient = new SubscriptionClient({ transport: flapTransport });
    let flapLiveReceived = false;
    await flapClient.l2Book({ coin: "FLAP0" }, (ev) => {
      if (ev.time === 99_999) flapLiveReceived = true;
    });
    await Promise.all(
      Array.from({ length: subsCount - 1 }, (_, i) => flapClient.l2Book({ coin: `FLAP${i + 1}` }, () => {})),
    );

    let midFlapTriggered = false;
    let flapTargetConnId = -1;
    server.onWsMessage = (conn: LoopbackWsConnection, text: string): boolean | undefined => {
      if (conn.id === flapTargetConnId && !midFlapTriggered && text.includes('"subscribe"')) {
        if (conn.subscribesReceived >= Math.floor(subsCount / 2)) {
          midFlapTriggered = true;
          conn.abruptDrop();
          return true;
        }
      }
      return undefined;
    };

    const initialConn = server.lastConnection!;
    const baseUpgrades = server.wsUpgradeCount;
    const tFlapStart = performance.now();
    // Drop #1 -> replacement connects -> server drops #2 mid-resubscribe -> replacement #3 finishes!
    server.onWsConnect = (conn) => {
      if (flapTargetConnId === -1) flapTargetConnId = conn.id;
    };
    initialConn.abruptDrop();

    // Wait for replacement #3 to open, then immediately fire an interleaved order `post` during resubscribe.
    await waitFor(
      () =>
        server.wsUpgradeCount >= baseUpgrades + 2 &&
        server.lastConnection !== undefined &&
        !server.lastConnection.closed,
      5_000,
      "post-flap replacement socket open",
    );
    const tPostStart = performance.now();
    await flapTransport.request("info", { type: "allMids" });
    const interleavedPostDuringResubMs = round2(performance.now() - tPostStart);

    await waitFor(() => server.lastConnection!.subscribesReceived >= subsCount, 5_000, "post-flap full resubscribe");
    server.lastConnection!.sendText(
      JSON.stringify({
        channel: "l2Book",
        data: {
          coin: "FLAP0",
          time: 99_999,
          levels: [[{ px: "97000", sz: "1", n: 1 }], [{ px: "97001", sz: "1", n: 1 }]],
        },
      }),
    );
    await waitFor(() => flapLiveReceived, 2_000, "post-flap live frame");
    const abruptFlapRecoveryMs = round2(performance.now() - tFlapStart);
    const quotaSubscriptionsAfterFlap = pacedQuota.subscriptions;
    server.onWsMessage = undefined;
    server.onWsConnect = undefined;
    flapTransport.close();

    // --- 2c. Silent half-open TCP blackholes (tests WebSocketKeepAlive + maxConnections=10 pressure) ---
    const blackholeAttempts = 12;
    const bhQuota = new WebSocketQuota({ maxConnections: 10, maxConnectionAttemptsPerMinute: null });
    const bhTransport = new WebSocketTransport({
      url: server.wsUrl,
      quota: bhQuota,
      keepAlive: { interval: 80, timeout: 80 },
      reconnect: { reconnectionDelay: 10, stableTimeout: 50 },
    });
    await bhTransport.ready();

    let blackholesRecovered = 0;
    let firstBlackholeMs = 0;
    let quotaStalledAtAttempt: number | null = null;
    const blackholeRecoveryMs: number[] = [];

    for (let attempt = 1; attempt <= blackholeAttempts; attempt++) {
      const doomed = server.lastConnection!;
      const expectedUpgrade = server.wsUpgradeCount + 1;
      const tBh = performance.now();
      doomed.blackhole();

      try {
        await waitFor(
          () =>
            server.wsUpgradeCount >= expectedUpgrade &&
            server.lastConnection !== doomed &&
            !server.lastConnection!.closed,
          1_500,
          `blackhole recovery #${attempt}`,
        );
        const elapsed = performance.now() - tBh;
        blackholeRecoveryMs.push(elapsed);
        if (attempt === 1) firstBlackholeMs = round2(elapsed);
        blackholesRecovered++;
      } catch {
        quotaStalledAtAttempt = attempt;
        break;
      }
    }
    const heldQuotaConnectionsAtEnd = bhQuota.connections;
    bhTransport.close();

    const cleanRotateP99Ms = round2(percentile(rotationMs, 0.99));
    slos.push(
      {
        suite: "reconnect",
        name: "clean_rotation_p99_ms",
        passed: cleanRotateP99Ms <= 400,
        actual: `${cleanRotateP99Ms} ms (${subsCount} subs)`,
        budget: "<= 400 ms",
      },
      {
        suite: "reconnect",
        name: "abrupt_mid_resub_flap_recovery",
        passed: midFlapTriggered && flapLiveReceived && quotaSubscriptionsAfterFlap === subsCount,
        actual: `recovered=${flapLiveReceived}, subs=${quotaSubscriptionsAfterFlap}/${subsCount}, post=${interleavedPostDuringResubMs} ms`,
        budget: `recovered=true, subs=${subsCount}/${subsCount}`,
      },
      {
        suite: "reconnect",
        name: "single_blackhole_detect_recover_ms",
        passed: blackholesRecovered >= 1 && firstBlackholeMs <= 1_000,
        actual: `${firstBlackholeMs} ms (recovered ${blackholesRecovered}/${blackholeAttempts}, stalledAt=${quotaStalledAtAttempt ?? "none"})`,
        budget: "<= 1000 ms",
      },
      {
        suite: "reconnect",
        name: "repeated_blackholes_no_quota_stall",
        passed: blackholesRecovered === blackholeAttempts && quotaStalledAtAttempt === null,
        actual: `${blackholesRecovered}/${blackholeAttempts} recovered (stalledAt=${quotaStalledAtAttempt ?? "none"}, held=${heldQuotaConnectionsAtEnd})`,
        budget: `${blackholeAttempts}/${blackholeAttempts}, stalledAt=none`,
      },
    );

    return {
      subsCount,
      rotations,
      cleanRotateP50Ms: round2(percentile(rotationMs, 0.5)),
      cleanRotateP99Ms,
      cleanRotateMaxMs: round2(Math.max(...rotationMs)),
      cleanRotateElLag: cleanLag,
      abruptFlapRecoveryMs,
      midFlapTriggered,
      interleavedPostDuringResubMs,
      quotaSubscriptionsAfterFlap,
      blackholesAttempted: blackholeAttempts,
      blackholesRecovered,
      firstBlackholeMs,
      blackholeP50Ms: round2(percentile(blackholeRecoveryMs, 0.5)),
      quotaStalledAtAttempt,
      heldQuotaConnectionsAtEnd,
    };
  } finally {
    await server.close();
  }
}

// =============================================================================
// Suite 3: Mixed-channel firehose + interleaved orders & keep-alive
// =============================================================================

async function runFirehoseSuite(quick: boolean, slos: SloCheck[]): Promise<Record<string, unknown>> {
  const server = new LoopbackServer();
  await server.start();
  const totalFrames = quick ? 10_000 : 30_000;

  try {
    const quota = new WebSocketQuota({ maxConnectionAttemptsPerMinute: null });
    const transport = new WebSocketTransport({
      url: server.wsUrl,
      quota,
      keepAlive: { interval: 250, timeout: 750 },
    });
    await transport.ready();

    let falseDisconnects = 0;
    let shuttingDown = false;
    transport.events.addEventListener("connectionstatechange", (ev) => {
      if (!shuttingDown && (ev.detail === "reconnecting" || ev.detail === "disconnected")) falseDisconnects++;
    });

    const client = new SubscriptionClient({ transport });
    const exchange = new ExchangeClient({ transport, wallet: TEST_PRIVATE_KEY });
    await exchange.warmup();

    let delivered = 0;
    const deliveryLatenciesMs: number[] = [];
    const onEvent = (): void => {
      delivered++;
    };

    const subs: Promise<ISubscription>[] = [];
    // Coin 0 carries latency-probe timestamps (microseconds of performance.now()).
    subs.push(
      client.l2Book({ coin: "FH0" }, (ev) => {
        delivered++;
        if (ev.time > 0) {
          const lagMs = performance.now() - ev.time / 1000;
          if (lagMs >= 0 && lagMs < 60_000) deliveryLatenciesMs.push(lagMs);
        }
      }),
    );
    for (let i = 1; i < 40; i++) subs.push(client.l2Book({ coin: `FH${i}` }, onEvent));
    for (let i = 0; i < 20; i++) subs.push(client.trades({ coin: `FH${i}` }, onEvent));
    for (let i = 0; i < 20; i++) subs.push(client.bbo({ coin: `FH${i}` }, onEvent));
    for (let i = 0; i < 10; i++) subs.push(client.candle({ coin: `FH${i}`, interval: "1m" }, onEvent));
    for (let i = 0; i < 5; i++) subs.push(client.activeAssetCtx({ coin: `FH${i}` }, onEvent));
    const users = Array.from({ length: 3 }, (_, i) => `0x${(i + 1).toString(16).padStart(40, "0")}` as `0x${string}`);
    for (const user of users) subs.push(client.clearinghouseState({ user }, onEvent));
    subs.push(client.spotState({ user: users[0]! }, onEvent));
    subs.push(client.allMids(onEvent));
    await Promise.all(subs);

    // Pre-encode a 20-frame mixed ring (17 matched, 3 noise = 15% unlistened/unsubscribed).
    const levels = [
      Array.from({ length: 10 }, (_, k) => ({ px: `${97_000 + k}`, sz: "1.5", n: 2 })),
      Array.from({ length: 10 }, (_, k) => ({ px: `${97_010 + k}`, sz: "1.2", n: 2 })),
    ];
    const ring: { buf: Buffer; delivered: boolean }[] = [];
    for (let i = 0; i < 20; i++) {
      if (i === 0 || i === 5 || i === 10 || i === 15) {
        const coin = `FH${1 + (i % 39)}`;
        ring.push({
          buf: encodeWsTextFrame(JSON.stringify({ channel: "l2Book", data: { coin, time: 0, levels } })),
          delivered: true,
        });
      } else if (i === 1 || i === 6 || i === 11) {
        ring.push({
          buf: encodeWsTextFrame(
            JSON.stringify({
              channel: "trades",
              data: [
                {
                  coin: `FH${i % 20}`,
                  side: "B",
                  px: "97000",
                  sz: "0.1",
                  time: 1_700_000_000_000,
                  hash: "0x0",
                  tid: i,
                },
              ],
            }),
          ),
          delivered: true,
        });
      } else if (i === 2 || i === 7 || i === 12) {
        ring.push({
          buf: encodeWsTextFrame(
            JSON.stringify({
              channel: "bbo",
              data: {
                coin: `FH${i % 20}`,
                time: 1_700_000_000_000,
                bbo: [
                  { px: "97000", sz: "1", n: 1 },
                  { px: "97001", sz: "1", n: 1 },
                ],
              },
            }),
          ),
          delivered: true,
        });
      } else if (i === 3 || i === 13) {
        ring.push({
          buf: encodeWsTextFrame(
            JSON.stringify({
              channel: "candle",
              data: { t: 1, T: 2, s: `FH${i % 10}`, i: "1m", o: "1", c: "2", h: "3", l: "1", v: "10", n: 5 },
            }),
          ),
          delivered: true,
        });
      } else if (i === 4 || i === 14) {
        ring.push({
          buf: encodeWsTextFrame(
            JSON.stringify({ channel: "activeAssetCtx", data: { coin: `FH${i % 5}`, ctx: { markPx: "97005" } } }),
          ),
          delivered: true,
        });
      } else if (i === 8) {
        ring.push({
          buf: encodeWsTextFrame(
            JSON.stringify({
              channel: "clearinghouseState",
              data: {
                dex: "",
                user: users[0]!,
                clearinghouseState: { assetPositions: [], withdrawable: "1000", time: 1 },
              },
            }),
          ),
          delivered: true,
        });
      } else if (i === 16) {
        ring.push({
          buf: encodeWsTextFrame(
            JSON.stringify({
              channel: "spotState",
              data: {
                user: users[0]!,
                spotState: { balances: [{ coin: "USDC", token: 0, total: "1000", hold: "0", entryNtl: "0" }] },
              },
            }),
          ),
          delivered: true,
        });
      } else if (i === 17) {
        ring.push({
          buf: encodeWsTextFrame(JSON.stringify({ channel: "allMids", data: { mids: { BTC: "97000", ETH: "3400" } } })),
          delivered: true,
        });
      } else if (i === 9) {
        ring.push({
          buf: encodeWsTextFrame(JSON.stringify({ channel: "orderUpdates", data: [{ status: "open" }] })),
          delivered: false,
        });
      } else {
        ring.push({
          buf: encodeWsTextFrame(JSON.stringify({ channel: "l2Book", data: { coin: "UNSUB", time: 0, levels } })),
          delivered: false,
        });
      }
    }

    const conn = server.lastConnection!;
    const probe = new EventLoopProbe(5);
    const postLatenciesMs: number[] = [];
    const orderLatenciesMs: number[] = [];
    let firehoseActive = true;
    let totalBytesSent = 0;
    let expectedDeliveries = 0;

    // Concurrent priority traffic (WS info posts + signed ExchangeClient orders) during the flood.
    const priorityTask = (async () => {
      let step = 0;
      while (firehoseActive) {
        const t0 = performance.now();
        if (step++ % 3 === 0) {
          await exchange.order({
            orders: [{ a: 0, b: true, p: "97000", s: "0.01", r: false, t: { limit: { tif: "Gtc" } } }],
            grouping: "na",
          });
          orderLatenciesMs.push(performance.now() - t0);
        } else {
          await transport.request("info", { type: "allMids" });
          postLatenciesMs.push(performance.now() - t0);
        }
        await sleep(15);
      }
    })();

    probe.start();
    const tStart = performance.now();
    // Blast frames in 100-frame chunks yielding between chunks so the client socket reads concurrently.
    for (let i = 0; i < totalFrames; i++) {
      let buf: Buffer;
      if (i % 50 === 0) {
        // Live latency-probe frame carrying server send timestamp in microseconds.
        const stampUs = Math.round(performance.now() * 1000);
        buf = encodeWsTextFrame(
          JSON.stringify({
            channel: "l2Book",
            data: { coin: "FH0", time: stampUs, levels },
          }),
        );
        expectedDeliveries++;
      } else {
        const slot = ring[i % ring.length]!;
        buf = slot.buf;
        if (slot.delivered) expectedDeliveries++;
      }
      totalBytesSent += buf.length;
      await conn.sendRawFrameWithBackpressure(buf);
      if (i % 200 === 199) await sleep(0);
    }

    await waitFor(() => delivered >= expectedDeliveries, 10_000, "firehose delivery drain");
    const elapsedSec = (performance.now() - tStart) / 1000;
    firehoseActive = false;
    await priorityTask;
    const elLag = probe.stop();

    // Real TCP outbound backpressure check: pause server reads, burst 50 posts, resume, verify drain.
    conn.pauseReads();
    const bpCount = 50;
    const bpPosts = Array.from({ length: bpCount }, () =>
      transport.request("info", { type: "allMids", pad: "x".repeat(2_048) }),
    );
    const peakOutboundBufferedBytes = transport.socket.bufferedAmount;
    const tBpResume = performance.now();
    conn.resumeReads();
    await Promise.all(bpPosts);
    const outboundBackpressureDrainMs = round2(performance.now() - tBpResume);

    shuttingDown = true;
    transport.close();

    const goodputFramesPerSec = Math.round(totalFrames / elapsedSec);
    const goodputMBPerSec = round2(totalBytesSent / (1024 * 1024) / elapsedSec);
    const deliveryP99Ms = round2(percentile(deliveryLatenciesMs, 0.99));
    const interleavedPostP99Ms = round2(percentile(postLatenciesMs, 0.99));
    const interleavedOrderP99Ms = round2(percentile(orderLatenciesMs, 0.99));

    slos.push(
      {
        suite: "firehose",
        name: "zero_false_disconnects",
        passed: falseDisconnects === 0,
        actual: `${falseDisconnects}`,
        budget: "0",
      },
      {
        suite: "firehose",
        name: "all_frames_delivered",
        passed: delivered === expectedDeliveries,
        actual: `${delivered}/${expectedDeliveries}`,
        budget: `${expectedDeliveries}/${expectedDeliveries}`,
      },
      {
        suite: "firehose",
        name: "event_loop_lag_p99_ms",
        passed: elLag.p99Ms <= 50,
        actual: `${elLag.p99Ms} ms (max ${elLag.maxMs} ms)`,
        budget: "<= 50 ms",
      },
      {
        suite: "firehose",
        name: "delivery_latency_p99_ms",
        passed: deliveryP99Ms <= 150,
        actual: `${deliveryP99Ms} ms`,
        budget: "<= 150 ms",
      },
      {
        suite: "firehose",
        name: "interleaved_post_p99_ms",
        passed: interleavedPostP99Ms <= 150,
        actual: `${interleavedPostP99Ms} ms (order p99 ${interleavedOrderP99Ms} ms)`,
        budget: "<= 150 ms",
      },
    );

    return {
      totalFrames,
      expectedDeliveries,
      delivered,
      elapsedSec: round2(elapsedSec),
      goodputFramesPerSec,
      goodputMBPerSec,
      falseDisconnects,
      deliveryP50Ms: round2(percentile(deliveryLatenciesMs, 0.5)),
      deliveryP99Ms,
      deliveryMaxMs: round2(deliveryLatenciesMs.length > 0 ? Math.max(...deliveryLatenciesMs) : 0),
      interleavedPostCount: postLatenciesMs.length,
      interleavedPostP50Ms: round2(percentile(postLatenciesMs, 0.5)),
      interleavedPostP99Ms,
      interleavedOrderCount: orderLatenciesMs.length,
      interleavedOrderP50Ms: round2(percentile(orderLatenciesMs, 0.5)),
      interleavedOrderP99Ms,
      peakOutboundBufferedBytes,
      outboundBackpressureDrainMs,
      elLag,
    };
  } finally {
    await server.close();
  }
}

// =============================================================================
// Suite 4: fastAssetCtxs heavy burst (native sync fan-out vs DecompressionStream queue)
// =============================================================================

function makeFastAssetCtxsWireFrame(coinCount: number): Buffer {
  const ctxs: Record<string, { markPx: string; midPx: string }> = {};
  for (let i = 0; i < coinCount; i++) {
    ctxs[`COIN${i}`] = { markPx: (1000 + i * 1.37).toFixed(4), midPx: (1000 + i * 1.36).toFixed(4) };
  }
  const compressed = Buffer.from(deflateRawSync(Buffer.from(JSON.stringify(ctxs)))).toString("base64");
  return encodeWsTextFrame(JSON.stringify({ channel: "fastAssetCtxs", data: compressed }));
}

async function runFastAssetCtxsSuite(quick: boolean, slos: SloCheck[]): Promise<Record<string, unknown>> {
  const server = new LoopbackServer();
  await server.start();
  const syncFrames = quick ? 200 : 600;
  const streamFrames = quick ? 100 : 250;
  const listeners = 5;

  try {
    const snapshotBuf = makeFastAssetCtxsWireFrame(320);
    const deltaBuf = makeFastAssetCtxsWireFrame(10);

    // --- 4a. Native sync inflate + 5-listener fan-out ---
    const syncTransport = new WebSocketTransport({
      url: server.wsUrl,
      quota: new WebSocketQuota({ maxConnectionAttemptsPerMinute: null }),
    });
    await syncTransport.ready();
    const syncClient = new SubscriptionClient({ transport: syncTransport });
    let syncDeliveries = 0;
    for (let i = 0; i < listeners; i++) {
      await syncClient.fastAssetCtxs(() => {
        syncDeliveries++;
      });
    }

    const syncProbe = new EventLoopProbe(5);
    syncProbe.start();
    const tSyncStart = performance.now();
    const syncConn = server.lastConnection!;
    for (let i = 0; i < syncFrames; i++) {
      await syncConn.sendRawFrameWithBackpressure(i % 10 === 0 ? snapshotBuf : deltaBuf);
      if (i % 25 === 24) await sleep(0);
    }
    const expectedSync = syncFrames * listeners;
    await waitFor(() => syncDeliveries >= expectedSync, 10_000, "fastAssetCtxs sync drain");
    const syncElapsedMs = round2(performance.now() - tSyncStart);
    const syncLag = syncProbe.stop();
    syncTransport.close();

    // --- 4b. Browser-equivalent DecompressionStream async queue path ---
    const streamTransport = new WebSocketTransport({
      url: server.wsUrl,
      quota: new WebSocketQuota({ maxConnectionAttemptsPerMinute: null }),
    });
    await streamTransport.ready();
    const streamClient = new SubscriptionClient({ transport: streamTransport });
    let streamDeliveries = 0;
    await streamClient.fastAssetCtxs(() => {
      streamDeliveries++;
    });

    const heapBefore = process.memoryUsage().heapUsed;
    const streamProbe = new EventLoopProbe(5);
    let streamElapsedMs = 0;
    let streamLag: EventLoopLagSummary;
    _setForceStreamDecompressForTests(true);
    try {
      streamProbe.start();
      const tStreamStart = performance.now();
      const streamConn = server.lastConnection!;
      for (let i = 0; i < streamFrames; i++) {
        await streamConn.sendRawFrameWithBackpressure(deltaBuf);
      }
      await waitFor(() => streamDeliveries >= streamFrames, 15_000, "fastAssetCtxs stream drain");
      streamElapsedMs = round2(performance.now() - tStreamStart);
      streamLag = streamProbe.stop();
    } finally {
      _setForceStreamDecompressForTests(false);
    }
    const streamHeapDeltaMB = round2((process.memoryUsage().heapUsed - heapBefore) / (1024 * 1024));
    streamTransport.close();

    slos.push(
      {
        suite: "fast_asset_ctxs",
        name: "sync_all_delivered",
        passed: syncDeliveries === expectedSync,
        actual: `${syncDeliveries}/${expectedSync}`,
        budget: `${expectedSync}/${expectedSync}`,
      },
      {
        suite: "fast_asset_ctxs",
        name: "sync_el_lag_max_ms",
        passed: syncLag.maxMs <= 150,
        actual: `${syncLag.maxMs} ms (p99 ${syncLag.p99Ms} ms)`,
        budget: "<= 150 ms",
      },
      {
        suite: "fast_asset_ctxs",
        name: "stream_fallback_all_delivered",
        passed: streamDeliveries === streamFrames,
        actual: `${streamDeliveries}/${streamFrames}`,
        budget: `${streamFrames}/${streamFrames}`,
      },
    );

    return {
      listeners,
      syncFrames,
      syncDeliveries,
      syncElapsedMs,
      syncFramesPerSec: Math.round((syncFrames / syncElapsedMs) * 1000),
      syncElLag: syncLag,
      streamFrames,
      streamDeliveries,
      streamElapsedMs,
      streamFramesPerSec: Math.round((streamFrames / streamElapsedMs) * 1000),
      streamHeapDeltaMB,
      streamElLag: streamLag,
    };
  } finally {
    await server.close();
  }
}

// =============================================================================
// Suite 5: Real loopback HTTP keep-alive reuse & 429 large-body retry storm
// =============================================================================

async function runHttpSuite(quick: boolean, slos: SloCheck[]): Promise<Record<string, unknown>> {
  const server = new LoopbackServer();
  await server.start();
  const seqCount = quick ? 50 : 150;
  const concCount = quick ? 30 : 60;
  const stormCount = quick ? 30 : 60;

  try {
    // --- 5a. Keep-alive connection reuse ---
    server.resetCounters();
    const transport = new HttpTransport({ apiUrl: server.httpUrl });
    const seqLatenciesMs: number[] = [];
    for (let i = 0; i < seqCount; i++) {
      const t0 = performance.now();
      await transport.request("info", { type: "allMids" });
      seqLatenciesMs.push(performance.now() - t0);
    }
    const seqTcpConns = server.tcpConnectionCount;

    const tConc = performance.now();
    await Promise.all(Array.from({ length: concCount }, () => transport.request("info", { type: "allMids" })));
    const concElapsedMs = round2(performance.now() - tConc);
    const totalTcpConns = server.tcpConnectionCount;
    const totalPoolRequests = seqCount + concCount;
    const keepAliveReuseRatio = round2(totalPoolRequests / Math.max(1, totalTcpConns));

    // --- 5b. 429 retry storm with 16 KB error bodies (stresses `response.clone()`) ---
    server.resetCounters();
    server.http429 = { failAttempts: 2, retryAfterSeconds: 0, errorBodyBytes: 16_384 };
    const retryTransport = new HttpTransport({
      apiUrl: server.httpUrl,
      retryOnRateLimit: { maxRetries: 3, maxDelayMs: 500 },
      runtime: { random: () => 0 },
    });

    const probe = new EventLoopProbe(5);
    const heapBefore = process.memoryUsage().heapUsed;
    probe.start();
    const tStorm = performance.now();
    const outcomes = await Promise.allSettled(
      Array.from({ length: stormCount }, (_, i) => retryTransport.request("info", { type: "allMids", reqId: i })),
    );
    const stormElapsedMs = round2(performance.now() - tStorm);
    const stormLag = probe.stop();
    const stormHeapDeltaMB = round2((process.memoryUsage().heapUsed - heapBefore) / (1024 * 1024));
    const stormSucceeded = outcomes.filter((o) => o.status === "fulfilled").length;
    const http429Emitted = server.http429Count;
    server.http429 = null;

    slos.push(
      {
        suite: "http",
        name: "keep_alive_reuse_ratio",
        passed: keepAliveReuseRatio >= 2,
        actual: `${keepAliveReuseRatio}x (${totalPoolRequests} reqs / ${totalTcpConns} TCP conns)`,
        budget: ">= 2x",
      },
      {
        suite: "http",
        name: "retry_429_storm_success",
        passed: stormSucceeded === stormCount && http429Emitted > 0,
        actual: `${stormSucceeded}/${stormCount} succeeded (${http429Emitted} 429s retried)`,
        budget: `${stormCount}/${stormCount}`,
      },
      {
        suite: "http",
        name: "retry_429_storm_el_lag_max_ms",
        passed: stormLag.maxMs <= 100,
        actual: `${stormLag.maxMs} ms`,
        budget: "<= 100 ms",
      },
    );

    return {
      seqCount,
      seqP50Ms: round2(percentile(seqLatenciesMs.slice(1), 0.5)),
      seqP99Ms: round2(percentile(seqLatenciesMs.slice(1), 0.99)),
      seqTcpConns,
      concCount,
      concElapsedMs,
      totalTcpConns,
      keepAliveReuseRatio,
      stormCount,
      stormSucceeded,
      http429Emitted,
      stormElapsedMs,
      stormHeapDeltaMB,
      stormElLag: stormLag,
    };
  } finally {
    await server.close();
  }
}

// =============================================================================
// Suite 6: Sustained soak (firehose + clean rotations + sub churn + posts + leak check)
// =============================================================================

async function runSoakSuite(soakSec: number, slos: SloCheck[]): Promise<Record<string, unknown>> {
  const server = new LoopbackServer({ rewriteEchoes: true });
  await server.start();

  try {
    const quota = new WebSocketQuota({ maxConnectionAttemptsPerMinute: null });
    const transport = new WebSocketTransport({
      url: server.wsUrl,
      quota,
      keepAlive: { interval: 1_000, timeout: 1_000 },
      reconnect: { stableTimeout: 100 },
    });
    await transport.ready();
    const client = new SubscriptionClient({ transport });

    // Stable baseline subscriptions that persist across rotations and churn.
    const stableSubs = 30;
    let totalFramesDelivered = 0;
    for (let i = 0; i < stableSubs; i++) {
      await client.l2Book({ coin: `SOAK${i}` }, () => {
        totalFramesDelivered++;
      });
    }
    const baselineTables = inspectTransportTables(transport);

    const levels = [
      Array.from({ length: 10 }, (_, k) => ({ px: `${97_000 + k}`, sz: "1", n: 1 })),
      Array.from({ length: 10 }, (_, k) => ({ px: `${97_010 + k}`, sz: "1", n: 1 })),
    ];
    const soakFrames = Array.from({ length: stableSubs }, (_, i) =>
      encodeWsTextFrame(JSON.stringify({ channel: "l2Book", data: { coin: `SOAK${i}`, time: 1, levels } })),
    );
    const noiseFrame = encodeWsTextFrame(
      JSON.stringify({ channel: "l2Book", data: { coin: "STRANGER", time: 1, levels } }),
    );

    const probe = new EventLoopProbe(5);
    const heapSamples: { tSec: number; heapMB: number; rssMB: number }[] = [];
    let rotations = 0;
    let churnCycles = 0;
    let postsCompleted = 0;
    let soakErrors = 0;
    let framesPushed = 0;

    probe.start();
    const startMs = performance.now();
    const endMs = startMs + soakSec * 1000;
    let nextSampleMs = startMs + 1_000;
    let nextRotateMs = startMs + Math.max(1_500, Math.min(3_000, (soakSec * 1000) / 2));
    let nextChurnMs = startMs + 500;
    let tick = 0;

    while (performance.now() < endMs) {
      const now = performance.now();
      const conn = server.lastConnection;
      if (conn !== undefined && !conn.closed) {
        // Push a batch of 60 frames (~3k–5k frames/sec with 10 ms tick pacing).
        for (let i = 0; i < 60; i++) {
          const buf = i % 10 === 9 ? noiseFrame : soakFrames[(tick + i) % soakFrames.length]!;
          conn.sendRawFrame(buf);
          framesPushed++;
        }
        tick += 60;
      }

      // Continuous WS post traffic (tolerate expected rejections right across a rotation).
      if (tick % 120 === 0 && transport.connectionState === "connected") {
        transport
          .request("info", { type: "allMids" })
          .then(() => {
            postsCompleted++;
          })
          .catch(() => {
            // Expected when a rotation cuts off an in-flight post.
          });
      }

      // Transient subscribe/unsubscribe churn (must leave zero table residue).
      if (now >= nextChurnMs && transport.connectionState === "connected") {
        nextChurnMs = now + 500;
        const cycleId = ++churnCycles;
        try {
          const temp = await Promise.all(
            Array.from({ length: 5 }, (_, k) => client.trades({ coin: `CHURN_${cycleId}_${k}` }, () => {})),
          );
          await Promise.all(temp.map((s) => s.unsubscribe()));
        } catch {
          // A rotation overlapping a transient churn call is benign; retry next window.
        }
      }

      // Periodic clean 1000 "Expired" rotation.
      if (now >= nextRotateMs && conn !== undefined && !conn.closed) {
        nextRotateMs = now + 3_000;
        conn.cleanRotate("Expired");
        rotations++;
        try {
          await waitFor(
            () =>
              server.lastConnection !== conn && server.lastConnection !== undefined && !server.lastConnection.closed,
            3_000,
            "soak rotation reopen",
          );
        } catch {
          soakErrors++;
        }
      }

      if (now >= nextSampleMs) {
        nextSampleMs = now + 1_000;
        const mem = process.memoryUsage();
        heapSamples.push({
          tSec: round2((now - startMs) / 1000),
          heapMB: round2(mem.heapUsed / (1024 * 1024)),
          rssMB: round2(mem.rss / (1024 * 1024)),
        });
      }

      await sleep(10);
    }

    // Drain any in-flight reconnect/posts before checking internal table cardinality.
    await waitFor(() => transport.connectionState === "connected", 3_000, "soak final connected state");
    await sleep(100);
    const elLag = probe.stop();
    const afterTables = inspectTransportTables(transport);

    const leakedEntries =
      Math.max(0, afterTables.subscriptions! - baselineTables.subscriptions!) +
      afterTables.dispatcherQueue! +
      afterTables.dispatcherPosts! +
      afterTables.dispatcherByEchoId! +
      Math.max(0, afterTables.eventTargetSlots! - baselineTables.eventTargetSlots!) +
      Math.max(0, afterTables.quotaSubscriptions! - baselineTables.quotaSubscriptions!);

    // Skip the first sample (warmup) when fitting heap slope if we have 3+ samples.
    const slopeInput = heapSamples.length >= 3 ? heapSamples.slice(1) : heapSamples;
    const heapSlopeMBPerMin = linearSlopeMBPerMin(slopeInput);
    const peakHeapMB = heapSamples.length > 0 ? Math.max(...heapSamples.map((s) => s.heapMB)) : 0;
    const peakRssMB = heapSamples.length > 0 ? Math.max(...heapSamples.map((s) => s.rssMB)) : 0;

    transport.close();

    slos.push(
      {
        suite: "soak",
        name: "zero_table_leaks",
        passed: leakedEntries === 0,
        actual: `${leakedEntries} leaked (subs=${afterTables.subscriptions}, queue=${afterTables.dispatcherQueue}, slots=${afterTables.eventTargetSlots})`,
        budget: "0",
      },
      {
        suite: "soak",
        name: "zero_soak_errors",
        passed: soakErrors === 0,
        actual: `${soakErrors}`,
        budget: "0",
      },
      {
        suite: "soak",
        name: "event_loop_lag_p99_ms",
        passed: elLag.p99Ms <= 50,
        actual: `${elLag.p99Ms} ms (max ${elLag.maxMs} ms)`,
        budget: "<= 50 ms",
      },
    );

    return {
      soakSec,
      framesPushed,
      totalFramesDelivered,
      rotations,
      churnCycles,
      postsCompleted,
      soakErrors,
      heapSlopeMBPerMin,
      peakHeapMB: round2(peakHeapMB),
      peakRssMB: round2(peakRssMB),
      baselineTables,
      afterTables,
      leakedEntries,
      elLag,
    };
  } finally {
    await server.close();
  }
}

// =============================================================================
// Runner & CLI
// =============================================================================

/** Runs the selected Tier 2 local-loopback suites and evaluates SLOs. */
export async function runLoopbackBenchmarks(options?: LoopbackOptions): Promise<LoopbackReport> {
  const quick = options?.quick ?? false;
  const soakSec = options?.soakSec ?? (quick ? 3 : 12);
  const selected = options?.suites && options.suites.length > 0 ? options.suites : ALL_SUITES;
  const slos: SloCheck[] = [];
  const results: Record<string, unknown> = {};

  for (const suite of selected) {
    if (suite === "connect") results.connect = await runConnectSuite(quick, slos);
    else if (suite === "reconnect") results.reconnect = await runReconnectSuite(quick, slos);
    else if (suite === "firehose") results.firehose = await runFirehoseSuite(quick, slos);
    else if (suite === "fast_asset_ctxs") results.fast_asset_ctxs = await runFastAssetCtxsSuite(quick, slos);
    else if (suite === "http") results.http = await runHttpSuite(quick, slos);
    else if (suite === "soak") results.soak = await runSoakSuite(soakSec, slos);
    else throw new Error(`Unknown loopback suite ${JSON.stringify(suite)}. Valid: ${ALL_SUITES.join(", ")}`);
  }

  const runtime =
    typeof Bun !== "undefined"
      ? `Bun ${Bun.version} (webkit ${process.versions.webkit?.slice(0, 7) ?? "unknown"})`
      : `Node ${process.version}`;

  return {
    schema: 1,
    meta: {
      runtime,
      cpu: cpus()[0]?.model ?? "unknown",
      os: `${process.platform} ${process.arch}`,
      date: new Date().toISOString(),
      quick,
      soakSec,
    },
    results,
    slos,
    passed: slos.every((s) => s.passed),
  };
}

/** Renders a human-readable summary table of suite metrics and SLO verdicts. */
export function renderLoopbackReport(report: LoopbackReport): string {
  const lines: string[] = [
    "# Loopback Load, Reconnect & Soak Report",
    "",
    `${report.meta.runtime} on ${report.meta.cpu} (${report.meta.os})`,
    `profile: ${report.meta.quick ? "quick" : "default"} (soak=${report.meta.soakSec}s)`,
    "",
  ];

  for (const [suite, data] of Object.entries(report.results)) {
    lines.push(`## ${suite}`, "", JSON.stringify(data, null, 2), "");
  }

  lines.push("## SLO checks", "");
  const head = ["status", "suite", "check", "actual", "budget"];
  const body = report.slos.map((s) => [s.passed ? "PASS" : "FAIL", s.suite, s.name, s.actual, s.budget]);
  const widths = head.map((h, i) => Math.max(h.length, ...body.map((row) => row[i]!.length)));
  const pad = (row: string[]): string =>
    row
      .map((cell, i) => cell.padEnd(widths[i]!))
      .join("  ")
      .trimEnd();
  lines.push(pad(head), widths.map((w) => "-".repeat(w)).join("  "));
  for (const row of body) lines.push(pad(row));
  lines.push("", report.passed ? "OVERALL: PASS" : "OVERALL: FAIL");
  return lines.join("\n");
}

function flag(args: readonly string[], name: string): string | undefined {
  const i = args.indexOf(`--${name}`);
  return i >= 0 && i + 1 < args.length ? args[i + 1] : undefined;
}

const isMain =
  typeof process !== "undefined" &&
  process.argv[1] !== undefined &&
  (process.argv[1].endsWith("loopback_load.ts") || process.argv[1].endsWith("loopback_load"));

if (isMain) {
  const args = process.argv.slice(2);
  const quick = args.includes("--quick");
  const gate = args.includes("--gate");
  const out = flag(args, "out");
  const suiteArg = flag(args, "suite");
  const soakSecRaw = flag(args, "soak-sec");
  const soakSec = soakSecRaw !== undefined ? Number(soakSecRaw) : undefined;
  if (soakSec !== undefined && (!Number.isFinite(soakSec) || soakSec <= 0)) {
    console.error(`--soak-sec must be a positive number, got ${soakSecRaw}`);
    process.exit(2);
  }
  const suites = suiteArg
    ? suiteArg
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean)
    : undefined;

  const report = await runLoopbackBenchmarks({ quick, soakSec, suites });
  console.log(renderLoopbackReport(report));

  if (out !== undefined) {
    await mkdir(dirname(out), { recursive: true }).catch(() => {});
    await writeFile(out, `${JSON.stringify(report, null, 2)}\n`);
    console.log(`\nWrote ${out}`);
  }
  if (gate && !report.passed) {
    process.exit(1);
  }
}
