/**
 * WebSocket connection, reconnection, and disconnect fan-out benchmarks (offline, deterministic).
 *
 * Every scenario runs against an in-memory socket injected through `webSocketFactory` and a
 * virtual {@linkcode FakeRuntime} clock, so there is no network I/O, no timer clamping, and no
 * global `WebSocket` patching. Together these scenarios cover the lifecycle paths that steady-state
 * request/frame benchmarks exclude:
 *
 * - initial transport construction + `ready()` + `ready()` waiter fan-in;
 * - pre-open request/subscribe buffering and `open` flush;
 * - real clean `1000 "Expired"` rotation (`close` -> immediate reconnect -> `_handleOpen()`
 *   resubscribe -> live post-reconnect frame delivery);
 * - abrupt `1006` disconnect fan-out over 100 in-flight signed exchange `post` frames
 *   (including synchronous `JSON.parse` + `redactSignature`);
 * - 1,000-subscription reconnect with rewritten AND shuffled server echoes (forcing the
 *   secondary subset index past both the exact-string and FIFO head probes);
 * - `WebSocketQuota.acquireConnection()` rolling-window admission and abort churn.
 * @module
 */

import { SubscriptionClient, WebSocketQuota, WebSocketRequestError, WebSocketTransport } from "@bloxwap/hyperliquid";
import { FakeRuntime } from "../../_fakeRuntime.ts";
import { RealCloseEvent } from "../../_noCloseEvent.ts";
import { scenario } from "../_harness.ts";
import { ORDER_SUCCESS } from "../_helpers.ts";

/** Lightweight in-memory WebSocket injected via `webSocketFactory` (no global patching). */
class PerfSocket extends EventTarget {
  readonly url: string;
  binaryType: BinaryType = "blob";
  readyState: 0 | 1 | 2 | 3 = 0;
  bufferedAmount = 0;
  protocol = "";
  extensions = "";
  readonly sent: string[] = [];
  autoAnswer: boolean;
  postData: unknown = { BTC: "97000.0", ETH: "3400.5" };

  constructor(url: string, options?: { autoOpen?: boolean; autoAnswer?: boolean }) {
    super();
    this.url = url;
    this.autoAnswer = options?.autoAnswer ?? true;
    if (options?.autoOpen ?? true) {
      queueMicrotask(() => this.open());
    }
  }

  open(): void {
    if (this.readyState !== 0) return;
    this.readyState = 1;
    this.dispatchEvent(new Event("open"));
  }

  send(data: string | ArrayBufferLike | Blob | ArrayBufferView): void {
    const text = typeof data === "string" ? data : String(data);
    this.sent.push(text);
    if (!this.autoAnswer) {
      if (text === '{"method":"ping"}') {
        queueMicrotask(() => this.receiveRaw('{"channel":"pong"}'));
      }
      return;
    }

    let frame: { method?: string; subscription?: unknown; id?: number; request?: unknown };
    try {
      frame = JSON.parse(text) as { method?: string; subscription?: unknown; id?: number; request?: unknown };
    } catch {
      return;
    }
    if (frame.method === "ping") {
      queueMicrotask(() => this.receiveRaw('{"channel":"pong"}'));
      return;
    }
    if (frame.method === "subscribe" || frame.method === "unsubscribe") {
      const confirmation = JSON.stringify({
        channel: "subscriptionResponse",
        data: { method: frame.method, subscription: frame.subscription },
      });
      queueMicrotask(() => this.receiveRaw(confirmation));
      return;
    }
    if (frame.method === "post" && typeof frame.id === "number") {
      const { id } = frame;
      const wrapped = frame.request as { type?: string; payload?: { type?: string } } | undefined;
      const response =
        wrapped?.type === "action"
          ? { type: "action", payload: ORDER_SUCCESS }
          : { type: "info", payload: { type: wrapped?.payload?.type ?? "unknown", data: this.postData } };
      const reply = JSON.stringify({ channel: "post", data: { id, response } });
      queueMicrotask(() => this.receiveRaw(reply));
    }
  }

  /** Client-initiated close (mirrors browser/Bun/Node emitting a clean close event). */
  close(code = 1000, reason = ""): void {
    if (this.readyState >= 2) return;
    this.readyState = 3;
    this.dispatchEvent(new RealCloseEvent("close", { code, reason, wasClean: code === 1000 }));
  }

  /** Server-initiated close (clean rotation 1000 or abrupt 1006 drop). */
  serverClose(code: number, reason: string, wasClean: boolean): void {
    if (this.readyState >= 2) return;
    this.readyState = 3;
    this.dispatchEvent(new RealCloseEvent("close", { code, reason, wasClean }));
  }

  /** Delivers a pre-serialized raw frame string directly onto the socket. */
  receiveRaw(text: string): void {
    if (this.readyState !== 1) return;
    this.dispatchEvent(new MessageEvent("message", { data: text }));
  }
}

/** Drains microtasks so settled promises finish their `.finally()` bookkeeping. */
async function flushMicrotasks(turns = 4): Promise<void> {
  for (let i = 0; i < turns; i++) await Promise.resolve();
}

/** Deterministic in-place Fisher-Yates shuffle (fixed LCG seed). */
function deterministicShuffle<T>(items: T[], seed: number): T[] {
  let state = seed >>> 0;
  for (let i = items.length - 1; i > 0; i--) {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    const j = state % (i + 1);
    const tmp = items[i]!;
    items[i] = items[j]!;
    items[j] = tmp;
  }
  return items;
}

// =============================================================================
// 1. Initial connect + ready() plumbing
// =============================================================================

scenario({
  name: "connection/ws_connect_ready",
  group: "connection",
  description: "Construct WebSocketTransport, pass quota admission, open socket, resolve ready(), and close cleanly",
  unit: "connect",
  // Each connect allocates several DOM EventTarget / AbortController wrappers, so JSC runs
  // periodic sweeps; 300 iterations (~3 ms/sample) across 25 samples keeps the median steady.
  iterations: 300,
  samples: 25,
  warmupSamples: 5,
  setup: () => {
    const runtime = new FakeRuntime();
    const quota = new WebSocketQuota({ runtime, maxConnectionAttemptsPerMinute: null });
    const webSocketFactory = (url: string): WebSocket =>
      new PerfSocket(url, { autoOpen: true }) as unknown as WebSocket;
    return { runtime, quota, webSocketFactory };
  },
  run: async ({
    runtime,
    quota,
    webSocketFactory,
  }: {
    runtime: FakeRuntime;
    quota: WebSocketQuota;
    webSocketFactory: (url: string) => WebSocket;
  }) => {
    const transport = new WebSocketTransport({
      url: "wss://perf.local/ws",
      runtime,
      quota,
      webSocketFactory,
    });
    await transport.ready();
    transport.close();
  },
});

// =============================================================================
// 2. Concurrent ready() fan-in
// =============================================================================

const READY_WAITERS = 500;

scenario({
  name: "connection/ws_ready_fanin_500",
  group: "connection",
  description: `${READY_WAITERS} concurrent transport.ready() callers waiting on a connecting socket until open`,
  unit: "waiter",
  unitsPerIteration: READY_WAITERS,
  iterations: 1,
  samples: 20,
  warmupSamples: 4,
  run: async () => {
    const runtime = new FakeRuntime();
    const quota = new WebSocketQuota({ runtime, maxConnectionAttemptsPerMinute: null });
    let socket: PerfSocket | undefined;
    const transport = new WebSocketTransport({
      url: "wss://perf.local/ws",
      runtime,
      quota,
      webSocketFactory: (url) => {
        socket = new PerfSocket(url, { autoOpen: false });
        return socket as unknown as WebSocket;
      },
    });
    const waiters = Array.from({ length: READY_WAITERS }, () => transport.ready());
    socket!.open();
    await Promise.all(waiters);
    transport.close();
    return { waiters: READY_WAITERS };
  },
});

// =============================================================================
// 3. Pre-open queue buffering & open flush
// =============================================================================

const PREOPEN_POSTS = 100;
const PREOPEN_SUBS = 200;
const PREOPEN_TOTAL = PREOPEN_POSTS + PREOPEN_SUBS;

scenario({
  name: "connection/ws_preopen_flush_300",
  group: "connection",
  description: `Queue ${PREOPEN_POSTS} post + ${PREOPEN_SUBS} subscribe frames while CONNECTING, then open and flush all ${PREOPEN_TOTAL} responses`,
  unit: "frame",
  unitsPerIteration: PREOPEN_TOTAL,
  iterations: 1,
  samples: 15,
  warmupSamples: 3,
  run: async () => {
    const runtime = new FakeRuntime();
    const quota = new WebSocketQuota({ runtime, maxConnectionAttemptsPerMinute: null });
    let socket: PerfSocket | undefined;
    const transport = new WebSocketTransport({
      url: "wss://perf.local/ws",
      runtime,
      quota,
      timeout: null,
      webSocketFactory: (url) => {
        socket = new PerfSocket(url, { autoOpen: false, autoAnswer: true });
        return socket as unknown as WebSocket;
      },
    });
    const client = new SubscriptionClient({ transport });

    const pending: Promise<unknown>[] = [];
    for (let i = 0; i < PREOPEN_POSTS; i++) {
      pending.push(transport.request("info", { type: "allMids" }));
    }
    for (let i = 0; i < PREOPEN_SUBS; i++) {
      pending.push(client.l2Book({ coin: `PRE${i}` }, () => {}));
    }

    socket!.open();
    await Promise.all(pending);
    const sent = socket!.sent.length;
    transport.close();
    return { sent };
  },
});

// =============================================================================
// 4. Clean 1000 "Expired" rotation: real drop -> reconnect -> resubscribe -> live frame
// =============================================================================

const ROTATION_SUBS = 200;

interface RotationContext {
  runtime: FakeRuntime;
  transport: WebSocketTransport;
  getSocket: () => PerfSocket;
  liveFrame: string;
  state: { delivered: number; reconnects: number };
}

scenario({
  name: "connection/ws_clean_rotation_reconnect_200",
  group: "connection",
  description:
    `Real clean 1000 "Expired" rotation with ${ROTATION_SUBS} active l2Book subscriptions: ` +
    "close -> delay=0 reconnect -> _handleOpen() resubscribe -> echoes -> first post-reconnect live frame",
  unit: "subscription",
  unitsPerIteration: ROTATION_SUBS,
  iterations: 1,
  samples: 15,
  warmupSamples: 3,
  setup: async (): Promise<RotationContext> => {
    const runtime = new FakeRuntime();
    const quota = new WebSocketQuota({ runtime, maxConnectionAttemptsPerMinute: null });
    let activeSocket: PerfSocket | undefined;
    const state = { delivered: 0, reconnects: 0 };

    const transport = new WebSocketTransport({
      url: "wss://perf.local/ws",
      runtime,
      quota,
      timeout: null,
      webSocketFactory: (url) => {
        activeSocket = new PerfSocket(url, { autoOpen: false, autoAnswer: true });
        return activeSocket as unknown as WebSocket;
      },
    });
    activeSocket!.open();
    await transport.ready();

    const client = new SubscriptionClient({ transport });
    await client.l2Book({ coin: "ROT0" }, () => {
      state.delivered++;
    });
    const rest = Array.from({ length: ROTATION_SUBS - 1 }, (_, i) => client.l2Book({ coin: `ROT${i + 1}` }, () => {}));
    await Promise.all(rest);

    // Advance past `stableTimeout` (3_000 ms) so `_retryCount` is 0 and clean 1000 takes delay=0.
    runtime.advance(3_000);
    await flushMicrotasks();

    const liveFrame = JSON.stringify({
      channel: "l2Book",
      data: {
        coin: "ROT0",
        time: 1_700_000_000_000,
        levels: [[{ px: "100", sz: "1", n: 1 }], [{ px: "101", sz: "1", n: 1 }]],
      },
    });
    return { runtime, transport, getSocket: () => activeSocket!, liveFrame, state };
  },
  run: async ({ runtime, getSocket, liveFrame, state }: RotationContext) => {
    const prevSocket = getSocket();
    state.delivered = 0;

    // 1. Server initiates clean 1000 "Expired" close.
    prevSocket.serverClose(1000, "Expired", true);
    // 2. Clean 1000 on retryCount === 0 uses delay = 0: advancing 0 ms must open the replacement.
    runtime.advance(0);
    const nextSocket = getSocket();
    if (nextSocket === prevSocket) {
      throw new Error("Clean 1000 rotation did not spawn replacement socket at delay=0");
    }

    // 3. Replacement opens -> _handleOpen() sends all 200 resubscribes -> autoAnswer echoes them.
    nextSocket.open();
    await flushMicrotasks(6);
    if (nextSocket.sent.length !== ROTATION_SUBS) {
      throw new Error(`Expected ${ROTATION_SUBS} resubscribe frames, got ${nextSocket.sent.length}`);
    }

    // 4. First live post-reconnect market-data frame must reach the surviving listener.
    nextSocket.receiveRaw(liveFrame);
    if (state.delivered !== 1) {
      throw new Error(`Expected 1 post-reconnect live frame delivery, got ${state.delivered}`);
    }

    // 5. Mark connection stable so the next sample starts from `_retryCount === 0`.
    runtime.advance(3_000);
    state.reconnects++;
    return { resubscribed: nextSocket.sent.length, liveFrames: state.delivered, reconnects: state.reconnects };
  },
  teardown: ({ transport }: RotationContext) => {
    transport.close();
  },
});

// =============================================================================
// 5. Abrupt disconnect fan-out over 100 signed in-flight post requests
// =============================================================================

const SIGNED_POSTS = 100;

/** Realistic signed exchange action envelope (carries `"signature"` so `redactSignature` runs). */
const SIGNED_ORDER_PAYLOAD = {
  action: {
    type: "order",
    orders: [{ a: 0, b: true, p: "97000", s: "0.01", r: false, t: { limit: { tif: "Gtc" } } }],
    grouping: "na",
  },
  nonce: 1_700_000_000_001,
  signature: {
    r: "0x1111111111111111111111111111111111111111111111111111111111111111",
    s: "0x2222222222222222222222222222222222222222222222222222222222222222",
    v: 27,
  },
};

interface DisconnectFanoutContext {
  runtime: FakeRuntime;
  transport: WebSocketTransport;
  getSocket: () => PerfSocket;
}

scenario({
  name: "connection/ws_disconnect_fanout_100_signed_posts",
  group: "connection",
  description:
    `Abrupt 1006 disconnect rejecting ${SIGNED_POSTS} in-flight signed exchange post requests ` +
    "(synchronous frameError JSON.parse + redactSignature fan-out; disconnect phase reported as disconnectNsPerPost)",
  unit: "post",
  unitsPerIteration: SIGNED_POSTS,
  iterations: 1,
  samples: 20,
  warmupSamples: 4,
  setup: async (): Promise<DisconnectFanoutContext> => {
    const runtime = new FakeRuntime();
    const quota = new WebSocketQuota({ runtime, maxConnectionAttemptsPerMinute: null });
    let activeSocket: PerfSocket | undefined;

    const transport = new WebSocketTransport({
      url: "wss://perf.local/ws",
      runtime,
      quota,
      timeout: null,
      reconnect: { reconnectionDelay: 0, stableTimeout: 1 },
      webSocketFactory: (url) => {
        // autoAnswer=false keeps every post in flight until the socket drops.
        activeSocket = new PerfSocket(url, { autoOpen: false, autoAnswer: false });
        return activeSocket as unknown as WebSocket;
      },
    });
    activeSocket!.open();
    await transport.ready();
    return { runtime, transport, getSocket: () => activeSocket! };
  },
  run: async ({ runtime, transport, getSocket }: DisconnectFanoutContext) => {
    const socket = getSocket();
    const posts = Array.from({ length: SIGNED_POSTS }, () => transport.request("exchange", SIGNED_ORDER_PAYLOAD));

    // Measure the synchronous disconnect fan-out (JSON.parse + redactSignature for every signed frame).
    const disconnectStart = performance.now();
    socket.serverClose(1006, "", false);
    const disconnectNs = (performance.now() - disconnectStart) * 1e6;

    const settled = await Promise.allSettled(posts);
    let rejected = 0;
    for (const outcome of settled) {
      if (outcome.status === "rejected" && outcome.reason instanceof WebSocketRequestError) rejected++;
    }
    if (rejected !== SIGNED_POSTS) {
      throw new Error(`Expected ${SIGNED_POSTS} WebSocketRequestError rejections, got ${rejected}`);
    }

    // Reopen cleanly for the next sample.
    runtime.advance(0);
    getSocket().open();
    runtime.advance(1);
    return { disconnectNsPerPost: Math.round(disconnectNs / SIGNED_POSTS), rejected };
  },
  teardown: ({ transport }: DisconnectFanoutContext) => {
    transport.close();
  },
});

// =============================================================================
// 6. 1,000-subscription reconnect with rewritten + shuffled server echoes
// =============================================================================

const REWRITTEN_SUBS = 1000;

interface RewrittenReconnectContext {
  runtime: FakeRuntime;
  transport: WebSocketTransport;
  getSocket: () => PerfSocket;
  shuffledEchoes: string[];
}

/** Turns a subscribed frame into a server-rewritten echo (server key order + server-added defaults). */
function toRewrittenEcho(frameText: string): string {
  const { method, subscription } = JSON.parse(frameText) as {
    method: string;
    subscription: Record<string, unknown>;
  };
  const { type, ...rest } = subscription;
  const rewritten = type === "l2Book" ? { type, ...rest, nSigFigs: null, mantissa: null } : { type, ...rest };
  return JSON.stringify({
    channel: "subscriptionResponse",
    data: { method, subscription: rewritten },
  });
}

scenario({
  name: "connection/ws_resubscribe_rewritten_ooo_1000",
  group: "connection",
  description:
    `Real reconnect of ${REWRITTEN_SUBS} mixed subscriptions (l2Book, candle, trades, clearinghouseState) ` +
    "answered by rewritten AND shuffled server echoes (defeats exact-match and FIFO head probes)",
  unit: "echo",
  unitsPerIteration: REWRITTEN_SUBS,
  iterations: 1,
  samples: 20,
  warmupSamples: 4,
  setup: async (): Promise<RewrittenReconnectContext> => {
    const runtime = new FakeRuntime();
    const quota = new WebSocketQuota({
      runtime,
      maxConnectionAttemptsPerMinute: null,
      maxUniqueUsers: null,
    });
    let activeSocket: PerfSocket | undefined;
    let initialSetup = true;

    const transport = new WebSocketTransport({
      url: "wss://perf.local/ws",
      runtime,
      quota,
      timeout: null,
      webSocketFactory: (url) => {
        activeSocket = new PerfSocket(url, { autoOpen: false, autoAnswer: initialSetup });
        return activeSocket as unknown as WebSocket;
      },
    });
    activeSocket!.open();
    await transport.ready();

    const client = new SubscriptionClient({ transport });
    const subs: Promise<unknown>[] = [];
    // 600 l2Book + 200 candle (20 coins x 10 intervals) + 150 trades + 50 clearinghouseState = 1000
    for (let i = 0; i < 600; i++) {
      subs.push(client.l2Book({ coin: `L2_${i}` }, () => {}));
    }
    const intervals = ["1m", "3m", "5m", "15m", "30m", "1h", "2h", "4h", "8h", "1d"] as const;
    for (let c = 0; c < 20; c++) {
      for (const interval of intervals) {
        subs.push(client.candle({ coin: `CND_${c}`, interval }, () => {}));
      }
    }
    for (let i = 0; i < 150; i++) {
      subs.push(client.trades({ coin: `TRD_${i}` }, () => {}));
    }
    for (let i = 0; i < 50; i++) {
      const user = `0x${(i + 1).toString(16).padStart(40, "0")}` as `0x${string}`;
      subs.push(client.clearinghouseState({ user }, () => {}));
    }
    await Promise.all(subs);

    // Pre-build rewritten + shuffled echoes from the initial 1000 frames.
    const shuffledEchoes = deterministicShuffle(activeSocket!.sent.map(toRewrittenEcho), 0x51a7c0de);
    initialSetup = false;
    runtime.advance(3_000);
    await flushMicrotasks();

    return { runtime, transport, getSocket: () => activeSocket!, shuffledEchoes };
  },
  run: async ({ runtime, getSocket, shuffledEchoes }: RewrittenReconnectContext) => {
    const prevSocket = getSocket();
    prevSocket.serverClose(1000, "Expired", true);
    runtime.advance(0);
    const nextSocket = getSocket();
    nextSocket.open();

    if (nextSocket.sent.length !== REWRITTEN_SUBS) {
      throw new Error(`Expected ${REWRITTEN_SUBS} resubscribe frames, got ${nextSocket.sent.length}`);
    }

    const echoStart = performance.now();
    for (let i = 0; i < shuffledEchoes.length; i++) {
      nextSocket.receiveRaw(shuffledEchoes[i]!);
    }
    const echoNs = (performance.now() - echoStart) * 1e6;

    await flushMicrotasks(6);
    runtime.advance(3_000);
    return { echoNsPerFrame: Math.round(echoNs / shuffledEchoes.length), matched: shuffledEchoes.length };
  },
  teardown: ({ transport }: RewrittenReconnectContext) => {
    transport.close();
  },
});

// =============================================================================
// 7. WebSocketQuota connection-admission churn
// =============================================================================

const QUOTA_WINDOWS = 10;
const QUOTA_ATTEMPTS_PER_WINDOW = 30;
const QUOTA_TOTAL_ADMISSIONS = QUOTA_WINDOWS * QUOTA_ATTEMPTS_PER_WINDOW;

scenario({
  name: "connection/ws_quota_admission_churn",
  group: "connection",
  description:
    `WebSocketQuota.acquireConnection() over ${QUOTA_TOTAL_ADMISSIONS} admissions across ${QUOTA_WINDOWS} rolling ` +
    "60 s windows (maxConnections=10, maxConnectionAttemptsPerMinute=30, with queued waiters and mid-wait aborts)",
  unit: "admission",
  unitsPerIteration: QUOTA_TOTAL_ADMISSIONS,
  iterations: 1,
  samples: 20,
  warmupSamples: 4,
  run: async () => {
    const runtime = new FakeRuntime();
    const quota = new WebSocketQuota({
      runtime,
      maxConnections: 10,
      maxConnectionAttemptsPerMinute: QUOTA_ATTEMPTS_PER_WINDOW,
    });
    let admitted = 0;
    let aborted = 0;

    for (let window = 0; window < QUOTA_WINDOWS; window++) {
      // 3 batches of 10 concurrent connections exhaust the 30/min rolling attempt cap.
      for (let batch = 0; batch < 3; batch++) {
        const releases: (() => void)[] = [];
        for (let i = 0; i < 10; i++) {
          const res = quota.acquireConnection();
          releases.push(typeof res === "function" ? res : await res);
          admitted++;
        }

        // While all 10 slots are held, enqueue 2 waiters and abort 1 mid-wait to exercise FIFO cancellation.
        const controller = new AbortController();
        const cancelled = Promise.resolve(quota.acquireConnection(controller.signal)).catch(() => {
          aborted++;
        });
        controller.abort(new Error("cancelled"));
        await cancelled;

        for (const release of releases) release();
      }
      // Advance past the 60 s rolling-attempt cutoff for the next window.
      runtime.advance(60_001);
    }

    if (quota.connections !== 0 || admitted !== QUOTA_TOTAL_ADMISSIONS) {
      throw new Error(`Unexpected quota state: connections=${quota.connections}, admitted=${admitted}`);
    }
    return { admitted, aborted };
  },
});
