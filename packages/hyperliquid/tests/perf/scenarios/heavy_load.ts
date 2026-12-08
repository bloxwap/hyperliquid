/**
 * Heavy-traffic & high-concurrency scaling benchmarks (offline, deterministic).
 *
 * Complements the single-channel and single-in-flight scenarios in `subscription.ts` and
 * `transport.ts` with workloads designed to surface tail-scaling and lockup regressions:
 *
 * - interleaved multi-channel firehose across 200 subscriptions (defeats the single-channel
 *   `_listenedPrefix` cache, includes 15% unlistened/unsubscribed noise);
 * - the same firehose with one public `socket.addEventListener("message")` attached (quantifies
 *   the `_onFrame` bypass vs `MessageEvent` allocation cliff);
 * - multi-listener fan-out (10 listeners/slot) + dynamic listener churn inside callbacks +
 *   isolated throwing-listener resilience;
 * - `fastAssetCtxs` multi-listener fan-out (10 listeners, mixed snapshots & deltas);
 * - 100 concurrent in-flight WebSocket `post` requests (at `MAX_INFLIGHT_POSTS`) with mid-flight
 *   aborts and shuffled responses;
 * - `TimeoutWheel` under 1,000 mixed out-of-order deadlines + out-of-order cancellation storms;
 * - `TokenBucketRateLimiter` under 1,000 contended queued waiters + 300 mid-queue aborts;
 * - `OrderBatcher` under 1,000-order burst across 4 partition keys + 100 pre-dispatch aborts.
 * @module
 */

import { deflateRawSync } from "node:zlib";
import {
  type IRequestTransport,
  type ISubscription,
  SubscriptionClient,
  TokenBucketRateLimiter,
  WebSocketQuota,
  WebSocketTransport,
} from "@bloxwap/hyperliquid";
import { createOrderBatcher } from "@bloxwap/hyperliquid/actions/orderBatcher";
import { TimeoutWheel } from "../../../src/transport/_abort.ts";
import { FakeRuntime } from "../../_fakeRuntime.ts";
import { RealCloseEvent } from "../../_noCloseEvent.ts";
import { scenario } from "../_harness.ts";

/** Minimal injectable socket for deterministic heavy-load scenarios (no global patching). */
class LoadSocket extends EventTarget {
  readonly url: string;
  binaryType: BinaryType = "blob";
  readyState: 0 | 1 | 2 | 3 = 0;
  bufferedAmount = 0;
  protocol = "";
  extensions = "";
  autoAnswerPosts: boolean;
  readonly capturedPosts: { id: number; text: string }[] = [];

  constructor(url: string, options?: { autoAnswerPosts?: boolean }) {
    super();
    this.url = url;
    this.autoAnswerPosts = options?.autoAnswerPosts ?? true;
    queueMicrotask(() => {
      if (this.readyState !== 0) return;
      this.readyState = 1;
      this.dispatchEvent(new Event("open"));
    });
  }

  send(data: string | ArrayBufferLike | Blob | ArrayBufferView): void {
    const text = typeof data === "string" ? data : String(data);
    let frame: { method?: string; subscription?: unknown; id?: number };
    try {
      frame = JSON.parse(text) as { method?: string; subscription?: unknown; id?: number };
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
      if (!this.autoAnswerPosts) {
        this.capturedPosts.push({ id: frame.id, text });
        return;
      }
      const reply = JSON.stringify({
        channel: "post",
        data: { id: frame.id, response: { type: "info", payload: { type: "allMids", data: { BTC: "97000" } } } },
      });
      queueMicrotask(() => this.receiveRaw(reply));
    }
  }

  close(code = 1000, reason = ""): void {
    if (this.readyState >= 2) return;
    this.readyState = 3;
    this.dispatchEvent(new RealCloseEvent("close", { code, reason, wasClean: code === 1000 }));
  }

  receiveRaw(text: string): void {
    if (this.readyState !== 1) return;
    this.dispatchEvent(new MessageEvent("message", { data: text }));
  }
}

/** Deterministic Fisher-Yates shuffle so shuffled-response bursts are repeatable. */
function shuffle<T>(items: T[], seed: number): T[] {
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
// 1 & 2. Mixed-channel firehose (200 subs, 1,000 interleaved frames) + public-listener cliff
// =============================================================================

const FIREHOSE_FRAMES = 1000;

interface FirehoseContext {
  transport: WebSocketTransport;
  socket: LoadSocket;
  frames: string[];
  expectedDeliveries: number;
  counter: { delivered: number; publicMessages: number };
}

/** Builds a 200-subscription transport and a 1,000-frame interleaved stream with 15% noise. */
async function setupMixedFirehose(attachPublicListener: boolean): Promise<FirehoseContext> {
  const runtime = new FakeRuntime();
  const quota = new WebSocketQuota({ runtime, maxConnectionAttemptsPerMinute: null });
  let socket: LoadSocket | undefined;

  const transport = new WebSocketTransport({
    url: "wss://perf.local/ws",
    runtime,
    quota,
    webSocketFactory: (url) => {
      socket = new LoadSocket(url);
      return socket as unknown as WebSocket;
    },
  });
  await transport.ready();

  const counter = { delivered: 0, publicMessages: 0 };
  if (attachPublicListener) {
    transport.socket.addEventListener("message", () => {
      counter.publicMessages++;
    });
  }

  const client = new SubscriptionClient({ transport });
  const onEvent = (): void => {
    counter.delivered++;
  };

  const subs: Promise<ISubscription>[] = [];
  for (let i = 0; i < 80; i++) subs.push(client.l2Book({ coin: `COIN${i}` }, onEvent));
  for (let i = 0; i < 40; i++) subs.push(client.trades({ coin: `COIN${i}` }, onEvent));
  for (let i = 0; i < 40; i++) subs.push(client.bbo({ coin: `COIN${i}` }, onEvent));
  for (let i = 0; i < 10; i++) {
    subs.push(client.candle({ coin: `COIN${i}`, interval: "1m" }, onEvent));
    subs.push(client.candle({ coin: `COIN${i}`, interval: "5m" }, onEvent));
  }
  for (let i = 0; i < 10; i++) subs.push(client.activeAssetCtx({ coin: `COIN${i}` }, onEvent));
  const users = Array.from({ length: 5 }, (_, i) => `0x${(i + 1).toString(16).padStart(40, "0")}` as `0x${string}`);
  for (let i = 0; i < 5; i++) subs.push(client.clearinghouseState({ user: users[i]! }, onEvent));
  for (let i = 0; i < 3; i++) subs.push(client.spotState({ user: users[i]! }, onEvent));
  subs.push(client.webData3({ user: users[0]! }, onEvent));
  subs.push(client.allMids(onEvent));
  await Promise.all(subs);

  // Build 1,000 frames alternating channels every tick (defeating `_listenedPrefix` single-channel cache).
  // 850 frames match a live subscription; 150 frames are unlistened channels or unsubscribed coins/users.
  const levels = [
    Array.from({ length: 10 }, (_, k) => ({ px: `${30_000 + k}`, sz: "1.2", n: 2 })),
    Array.from({ length: 10 }, (_, k) => ({ px: `${30_010 + k}`, sz: "1.1", n: 2 })),
  ];
  const frames: string[] = [];
  let expectedDeliveries = 0;
  for (let i = 0; i < FIREHOSE_FRAMES; i++) {
    const slot = i % 20;
    if (slot === 0 || slot === 5 || slot === 10 || slot === 15) {
      frames.push(
        JSON.stringify({
          channel: "l2Book",
          data: { coin: `COIN${i % 80}`, time: 1_700_000_000_000 + i, levels },
        }),
      );
      expectedDeliveries++;
    } else if (slot === 1 || slot === 6 || slot === 11) {
      frames.push(
        JSON.stringify({
          channel: "trades",
          data: [
            {
              coin: `COIN${i % 40}`,
              side: "B",
              px: "97000",
              sz: "0.05",
              time: 1_700_000_000_000 + i,
              hash: "0x0",
              tid: i,
            },
          ],
        }),
      );
      expectedDeliveries++;
    } else if (slot === 2 || slot === 7 || slot === 12) {
      frames.push(
        JSON.stringify({
          channel: "bbo",
          data: {
            coin: `COIN${i % 40}`,
            time: 1_700_000_000_000 + i,
            bbo: [
              { px: "97000", sz: "1", n: 1 },
              { px: "97001", sz: "1", n: 1 },
            ],
          },
        }),
      );
      expectedDeliveries++;
    } else if (slot === 3 || slot === 13) {
      frames.push(
        JSON.stringify({
          channel: "candle",
          data: {
            t: 1_700_000_000_000,
            T: 1_700_000_059_999,
            s: `COIN${i % 10}`,
            i: i % 2 === 0 ? "1m" : "5m",
            o: "97000",
            c: "97010",
            h: "97020",
            l: "96990",
            v: "12.5",
            n: 42,
          },
        }),
      );
      expectedDeliveries++;
    } else if (slot === 4) {
      frames.push(
        JSON.stringify({
          channel: "activeAssetCtx",
          data: { coin: `COIN${i % 10}`, ctx: { markPx: "97005", midPx: "97004", oraclePx: "97003" } },
        }),
      );
      expectedDeliveries++;
    } else if (slot === 8) {
      frames.push(
        JSON.stringify({
          channel: "clearinghouseState",
          data: {
            dex: "",
            user: users[i % 5]!,
            clearinghouseState: { assetPositions: [], withdrawable: "1000", time: 1_700_000_000_000 + i },
          },
        }),
      );
      expectedDeliveries++;
    } else if (slot === 14) {
      frames.push(
        JSON.stringify({
          channel: "spotState",
          data: {
            user: users[i % 3]!,
            spotState: { balances: [{ coin: "USDC", token: 0, total: "1000", hold: "0", entryNtl: "0" }] },
          },
        }),
      );
      expectedDeliveries++;
    } else if (slot === 16) {
      frames.push(
        JSON.stringify({
          channel: "webData3",
          data: { userState: { user: users[0]!, serverTime: 1_700_000_000_000 + i }, perpDexStates: [] },
        }),
      );
      expectedDeliveries++;
    } else if (slot === 17) {
      frames.push(JSON.stringify({ channel: "allMids", data: { mids: { BTC: "97000", ETH: "3400", SOL: "180" } } }));
      expectedDeliveries++;
    } else if (slot === 9) {
      // Unlistened channel (tests prefix skip without JSON.parse).
      frames.push(
        JSON.stringify({
          channel: "orderUpdates",
          data: [{ order: { coin: "BTC", side: "B", limitPx: "97000", sz: "1", oid: i }, status: "open" }],
        }),
      );
    } else if (slot === 18) {
      // Listened channel, unsubscribed coin (tests routed miss).
      frames.push(
        JSON.stringify({
          channel: "l2Book",
          data: { coin: "UNSUB_COIN", time: 1_700_000_000_000 + i, levels },
        }),
      );
    } else {
      // slot === 19: Listened user channel, unsubscribed user (tests BY_USER miss).
      frames.push(
        JSON.stringify({
          channel: "clearinghouseState",
          data: {
            dex: "",
            user: "0x9999999999999999999999999999999999999999",
            clearinghouseState: { assetPositions: [], withdrawable: "0", time: 1_700_000_000_000 + i },
          },
        }),
      );
    }
  }

  return { transport, socket: socket!, frames, expectedDeliveries, counter };
}

scenario({
  name: "heavy_load/ws_mixed_firehose_200_subs",
  group: "heavy_load",
  description:
    `Interleaved ${FIREHOSE_FRAMES}-frame mixed-channel firehose across 200 subscriptions ` +
    "(l2Book, trades, bbo, candle, activeAssetCtx, user channels, allMids + 15% noise; defeats single-channel prefix cache)",
  unit: "frame",
  unitsPerIteration: FIREHOSE_FRAMES,
  iterations: 1,
  samples: 25,
  warmupSamples: 6,
  setup: () => setupMixedFirehose(false),
  run: ({ socket, frames, expectedDeliveries, counter }: FirehoseContext) => {
    counter.delivered = 0;
    for (let i = 0; i < frames.length; i++) {
      socket.receiveRaw(frames[i]!);
    }
    if (counter.delivered !== expectedDeliveries) {
      throw new Error(`Expected ${expectedDeliveries} deliveries, got ${counter.delivered}`);
    }
    return { delivered: counter.delivered, skipped: frames.length - counter.delivered };
  },
  teardown: ({ transport }: FirehoseContext) => {
    transport.close();
  },
});

scenario({
  name: "heavy_load/ws_public_message_listener_penalty",
  group: "heavy_load",
  description:
    `Same ${FIREHOSE_FRAMES}-frame mixed firehose with one public socket.addEventListener("message") attached ` +
    "(measures MessageEvent + EventTarget overhead relative to heavy_load/ws_mixed_firehose_200_subs)",
  unit: "frame",
  unitsPerIteration: FIREHOSE_FRAMES,
  iterations: 1,
  samples: 25,
  warmupSamples: 6,
  setup: () => setupMixedFirehose(true),
  run: ({ socket, frames, expectedDeliveries, counter }: FirehoseContext) => {
    counter.delivered = 0;
    counter.publicMessages = 0;
    for (let i = 0; i < frames.length; i++) {
      socket.receiveRaw(frames[i]!);
    }
    if (counter.delivered !== expectedDeliveries || counter.publicMessages !== frames.length) {
      throw new Error(
        `Unexpected counts: delivered=${counter.delivered}/${expectedDeliveries}, public=${counter.publicMessages}/${frames.length}`,
      );
    }
    return { delivered: counter.delivered, publicMessages: counter.publicMessages };
  },
  teardown: ({ transport }: FirehoseContext) => {
    transport.close();
  },
});

// =============================================================================
// 3. Multi-listener fan-out + mid-dispatch churn + isolated throwing listener
// =============================================================================

const CHURN_FRAMES = 500;
const SLOT_LISTENERS = 10;

interface ChurnContext {
  transport: WebSocketTransport;
  client: SubscriptionClient;
  socket: LoadSocket;
  l2Frame: string;
  midsFrame: string;
  counter: { deliveries: number; throws: number; churns: number };
}

scenario({
  name: "heavy_load/ws_multi_listener_and_churn",
  group: "heavy_load",
  description:
    `${CHURN_FRAMES} frames across ${SLOT_LISTENERS} listeners per slot (l2Book + allMids), ` +
    "with dynamic unsubscribe/resubscribe churn inside callbacks and 1 throwing listener every 20th frame",
  unit: "frame",
  unitsPerIteration: CHURN_FRAMES,
  iterations: 1,
  samples: 15,
  warmupSamples: 3,
  setup: async (): Promise<ChurnContext> => {
    const runtime = new FakeRuntime();
    const quota = new WebSocketQuota({ runtime, maxConnectionAttemptsPerMinute: null });
    let socket: LoadSocket | undefined;

    const transport = new WebSocketTransport({
      url: "wss://perf.local/ws",
      runtime,
      quota,
      webSocketFactory: (url) => {
        socket = new LoadSocket(url);
        return socket as unknown as WebSocket;
      },
    });
    await transport.ready();
    const client = new SubscriptionClient({ transport });
    const counter = { deliveries: 0, throws: 0, churns: 0 };

    // 9 stable listeners + 1 throwing listener on l2Book("BTC")
    for (let i = 0; i < SLOT_LISTENERS - 1; i++) {
      await client.l2Book({ coin: "BTC" }, () => {
        counter.deliveries++;
      });
    }
    let tick = 0;
    await client.l2Book({ coin: "BTC" }, () => {
      counter.deliveries++;
      if (++tick % 20 === 0) {
        counter.throws++;
        throw new Error("isolated listener fault");
      }
    });

    // 10 listeners on allMids (broadcast channel)
    for (let i = 0; i < SLOT_LISTENERS; i++) {
      await client.allMids(() => {
        counter.deliveries++;
      });
    }

    const l2Frame = JSON.stringify({
      channel: "l2Book",
      data: {
        coin: "BTC",
        time: 1_700_000_000_000,
        levels: [[{ px: "97000", sz: "1", n: 1 }], [{ px: "97001", sz: "1", n: 1 }]],
      },
    });
    const midsFrame = JSON.stringify({
      channel: "allMids",
      data: { mids: { BTC: "97000", ETH: "3400" } },
    });
    return { transport, client, socket: socket!, l2Frame, midsFrame, counter };
  },
  run: async ({ client, socket, l2Frame, midsFrame, counter }: ChurnContext) => {
    counter.deliveries = 0;
    counter.throws = 0;
    counter.churns = 0;

    let dynamicSub: ISubscription | undefined;
    for (let i = 0; i < CHURN_FRAMES; i++) {
      // Every 25 frames, churn a dynamic extra listener sharing the confirmed l2Book("BTC") entry.
      if (i % 25 === 0) {
        if (dynamicSub !== undefined) {
          await dynamicSub.unsubscribe();
          dynamicSub = undefined;
        }
        dynamicSub = await client.l2Book({ coin: "BTC" }, () => {
          counter.deliveries++;
        });
        counter.churns++;
      }
      socket.receiveRaw(i % 2 === 0 ? l2Frame : midsFrame);
    }
    if (dynamicSub !== undefined) await dynamicSub.unsubscribe();

    return { deliveries: counter.deliveries, throws: counter.throws, churns: counter.churns };
  },
  teardown: ({ transport }: ChurnContext) => {
    transport.close();
  },
});

// =============================================================================
// 4. fastAssetCtxs multi-listener fan-out (10 listeners, mixed snapshots & deltas)
// =============================================================================

const FAST_CTXS_LISTENERS = 10;
const FAST_CTXS_FRAMES = 200;

interface FastCtxsFanoutContext {
  transport: WebSocketTransport;
  socket: LoadSocket;
  frames: string[];
  counter: { deliveries: number };
}

function makeFastAssetCtxsFrame(coinCount: number): string {
  const ctxs: Record<string, { markPx: string; midPx: string }> = {};
  for (let i = 0; i < coinCount; i++) {
    ctxs[`COIN${i}`] = { markPx: (1000 + i * 1.37).toFixed(4), midPx: (1000 + i * 1.36).toFixed(4) };
  }
  const compressed = Buffer.from(deflateRawSync(Buffer.from(JSON.stringify(ctxs)))).toString("base64");
  return JSON.stringify({ channel: "fastAssetCtxs", data: compressed });
}

scenario({
  name: "heavy_load/fast_asset_ctxs_fanout_10_listeners",
  group: "heavy_load",
  description:
    `fastAssetCtxs delivery to ${FAST_CTXS_LISTENERS} concurrent listeners across ${FAST_CTXS_FRAMES} mixed frames ` +
    "(10% 320-coin snapshots, 90% 10-coin deltas; guards single-decode + per-recipient clone fan-out)",
  unit: "frame",
  unitsPerIteration: FAST_CTXS_FRAMES,
  iterations: 1,
  samples: 15,
  warmupSamples: 3,
  setup: async (): Promise<FastCtxsFanoutContext> => {
    const runtime = new FakeRuntime();
    const quota = new WebSocketQuota({ runtime, maxConnectionAttemptsPerMinute: null });
    let socket: LoadSocket | undefined;

    const transport = new WebSocketTransport({
      url: "wss://perf.local/ws",
      runtime,
      quota,
      webSocketFactory: (url) => {
        socket = new LoadSocket(url);
        return socket as unknown as WebSocket;
      },
    });
    await transport.ready();

    const counter = { deliveries: 0 };
    const client = new SubscriptionClient({ transport });
    for (let i = 0; i < FAST_CTXS_LISTENERS; i++) {
      await client.fastAssetCtxs(() => {
        counter.deliveries++;
      });
    }

    const snapshot = makeFastAssetCtxsFrame(320);
    const delta = makeFastAssetCtxsFrame(10);
    const frames = Array.from({ length: FAST_CTXS_FRAMES }, (_, i) => (i % 10 === 0 ? snapshot : delta));
    return { transport, socket: socket!, frames, counter };
  },
  run: ({ socket, frames, counter }: FastCtxsFanoutContext) => {
    counter.deliveries = 0;
    for (let i = 0; i < frames.length; i++) {
      socket.receiveRaw(frames[i]!);
    }
    const expected = FAST_CTXS_FRAMES * FAST_CTXS_LISTENERS;
    if (counter.deliveries !== expected) {
      throw new Error(`Expected ${expected} synchronous deliveries, got ${counter.deliveries}`);
    }
    return { deliveries: counter.deliveries };
  },
  teardown: ({ transport }: FastCtxsFanoutContext) => {
    transport.close();
  },
});

// =============================================================================
// 5. 100 concurrent in-flight WebSocket `post` requests + aborts + shuffled replies
// =============================================================================

const CONCURRENT_POSTS = 100;
const ABORTED_POSTS = 10;

interface ConcurrentPostContext {
  transport: WebSocketTransport;
  socket: LoadSocket;
}

scenario({
  name: "heavy_load/ws_post_100_inflight_concurrent",
  group: "heavy_load",
  description:
    `${CONCURRENT_POSTS} simultaneous in-flight WebSocketTransport.request() calls (at MAX_INFLIGHT_POSTS), ` +
    `${ABORTED_POSTS} aborted mid-flight and ${CONCURRENT_POSTS - ABORTED_POSTS} answered in shuffled order`,
  unit: "request",
  unitsPerIteration: CONCURRENT_POSTS,
  iterations: 1,
  samples: 20,
  warmupSamples: 4,
  setup: async (): Promise<ConcurrentPostContext> => {
    const runtime = new FakeRuntime();
    const quota = new WebSocketQuota({ runtime, maxConnectionAttemptsPerMinute: null });
    let socket: LoadSocket | undefined;

    const transport = new WebSocketTransport({
      url: "wss://perf.local/ws",
      runtime,
      quota,
      webSocketFactory: (url) => {
        socket = new LoadSocket(url, { autoAnswerPosts: false });
        return socket as unknown as WebSocket;
      },
    });
    await transport.ready();
    return { transport, socket: socket! };
  },
  run: async ({ transport, socket }: ConcurrentPostContext) => {
    socket.capturedPosts.length = 0;
    const controllers: AbortController[] = [];
    const promises: Promise<unknown>[] = [];

    for (let i = 0; i < CONCURRENT_POSTS; i++) {
      if (i < ABORTED_POSTS) {
        const controller = new AbortController();
        controllers.push(controller);
        promises.push(transport.request("info", { type: "allMids" }, controller.signal));
      } else {
        promises.push(transport.request("info", { type: "allMids" }));
      }
    }

    const maxInFlight = socket.capturedPosts.length;
    for (const controller of controllers) controller.abort(new Error("caller abort"));

    // Answer the remaining 90 in-flight posts in shuffled order.
    const toAnswer = shuffle(socket.capturedPosts.slice(ABORTED_POSTS), 0x9e3779b9);
    for (const post of toAnswer) {
      socket.receiveRaw(
        `{"channel":"post","data":{"id":${post.id},"response":{"type":"info","payload":{"type":"allMids","data":{"BTC":"97000"}}}}}`,
      );
    }

    const settled = await Promise.allSettled(promises);
    let resolved = 0;
    let rejected = 0;
    for (const outcome of settled) {
      if (outcome.status === "fulfilled") resolved++;
      else rejected++;
    }
    if (resolved !== CONCURRENT_POSTS - ABORTED_POSTS || rejected !== ABORTED_POSTS) {
      throw new Error(`Unexpected settlement: resolved=${resolved}, rejected=${rejected}`);
    }
    return { maxInFlight, resolved, aborted: rejected };
  },
  teardown: ({ transport }: ConcurrentPostContext) => {
    transport.close();
  },
});

// =============================================================================
// 6. TimeoutWheel under 1,000 mixed out-of-order deadlines + out-of-order cancels
// =============================================================================

const WHEEL_ENTRIES = 1000;
const MIXED_TIMEOUTS_MS = [10_000, 2_000, 30_000, 500, 5_000, 1_000, 15_000, 250] as const;

scenario({
  name: "heavy_load/timeout_wheel_mixed_deadlines_1000",
  group: "heavy_load",
  description:
    `TimeoutWheel scheduling ${WHEEL_ENTRIES} concurrent entries with mixed out-of-order deadlines ` +
    "(250 ms–30 s), cancelling 80% out of order (tombstone compaction), and firing the remaining 20%",
  unit: "schedule",
  unitsPerIteration: WHEEL_ENTRIES,
  iterations: 1,
  samples: 20,
  warmupSamples: 4,
  run: () => {
    const runtime = new FakeRuntime();
    const wheel = new TimeoutWheel(runtime);
    let fired = 0;
    const target = {
      abort(): void {
        fired++;
      },
    };
    const handles: { cancel(): void }[] = new Array(WHEEL_ENTRIES);

    for (let i = 0; i < WHEEL_ENTRIES; i++) {
      // Interleave short and long deadlines so binary-search insertion runs on non-monotonic order.
      handles[i] = wheel.schedule(target, MIXED_TIMEOUTS_MS[i % MIXED_TIMEOUTS_MS.length]!);
    }

    // Cancel 80% in reverse/strided order to stress tombstone trimming and compaction.
    let cancelled = 0;
    for (let i = WHEEL_ENTRIES - 1; i >= 0; i--) {
      if (i % 5 !== 0) {
        handles[i]!.cancel();
        cancelled++;
      }
    }

    runtime.advance(30_001);
    if (fired !== WHEEL_ENTRIES - cancelled || runtime.pendingTimers !== 0) {
      throw new Error(`TimeoutWheel mismatch: fired=${fired}, pendingTimers=${runtime.pendingTimers}`);
    }
    return { cancelled, fired };
  },
});

// =============================================================================
// 7. TokenBucketRateLimiter under 1,000 contended waiters + 300 mid-queue aborts
// =============================================================================

const LIMITER_WAITERS = 1000;
const LIMITER_ABORTS = 300;

scenario({
  name: "heavy_load/rate_limiter_contended_1000_with_aborts",
  group: "heavy_load",
  description:
    `TokenBucketRateLimiter with ${LIMITER_WAITERS} queued waiters, ${LIMITER_ABORTS} mid-queue AbortSignal ` +
    "cancellations (O(1) doubly-linked unlink), and full drain of the remaining 700",
  unit: "waiter",
  unitsPerIteration: LIMITER_WAITERS,
  iterations: 3,
  samples: 25,
  warmupSamples: 6,
  run: async () => {
    const runtime = new FakeRuntime();
    // 60,000 tokens/min = 1 token/ms; start drained so every waiter enters the linked FIFO.
    const limiter = new TokenBucketRateLimiter(100, 60_000, runtime);
    limiter.tryAcquire(100);

    const controllers: (AbortController | undefined)[] = new Array(LIMITER_WAITERS);
    const promises: Promise<void>[] = new Array(LIMITER_WAITERS);
    for (let i = 0; i < LIMITER_WAITERS; i++) {
      if (i % 10 < 3) {
        const c = new AbortController();
        controllers[i] = c;
        promises[i] = limiter.acquire(1, c.signal);
      } else {
        promises[i] = limiter.acquire(1);
      }
    }

    // Abort scattered head/middle/tail waiters.
    for (let i = LIMITER_WAITERS - 1; i >= 0; i--) {
      controllers[i]?.abort(new Error("aborted"));
    }

    runtime.advance(LIMITER_WAITERS - LIMITER_ABORTS);
    const settled = await Promise.allSettled(promises);
    let served = 0;
    let aborted = 0;
    for (const outcome of settled) {
      if (outcome.status === "fulfilled") served++;
      else aborted++;
    }
    if (served !== LIMITER_WAITERS - LIMITER_ABORTS || aborted !== LIMITER_ABORTS || runtime.pendingTimers !== 0) {
      throw new Error(`RateLimiter mismatch: served=${served}, aborted=${aborted}, timers=${runtime.pendingTimers}`);
    }
    return { served, aborted };
  },
});

// =============================================================================
// 8. OrderBatcher burst: 1,000 orders across 4 partition keys + 100 mid-queue aborts
// =============================================================================

const BATCHER_ORDERS = 1000;
const BATCHER_ABORTS = 100;
const VAULT_A = "0x1111111111111111111111111111111111111111" as const;

/** Instant mock transport returning one resting status per order in the batch. */
class BatchOrderTransport implements IRequestTransport {
  readonly isTestnet = true;
  batches = 0;

  request<T>(_endpoint: "info" | "exchange", payload: unknown): Promise<T> {
    this.batches++;
    const orders = (payload as { action?: { orders?: unknown[] } })?.action?.orders;
    const count = Array.isArray(orders) ? orders.length : 1;
    const statuses = Array.from({ length: count }, (_, i) => ({ resting: { oid: i + 1 } }));
    return Promise.resolve({
      status: "ok",
      response: { type: "order", data: { statuses } },
    } as unknown as T);
  }
}

/** Stub wallet skipping ECDSA so the scenario isolates OrderBatcher queue/partition/abort overhead. */
function stubWallet(address: `0x${string}`): {
  address: `0x${string}`;
  sign: (args: { hash: `0x${string}` }) => Promise<`0x${string}`>;
  signTypedData: (params: unknown) => Promise<`0x${string}`>;
} {
  const signature = `0x${"11".repeat(64)}1b` as `0x${string}`;
  return {
    address,
    sign: () => Promise.resolve(signature),
    signTypedData: () => Promise.resolve(signature),
  };
}

scenario({
  name: "heavy_load/order_batcher_burst_1000_with_aborts",
  group: "heavy_load",
  description:
    `OrderBatcher enqueueing ${BATCHER_ORDERS} orders across 4 partition keys (GTC/ALO x default/vault), ` +
    `aborting ${BATCHER_ABORTS} pre-dispatch from a deep queue, then flushing`,
  unit: "order",
  unitsPerIteration: BATCHER_ORDERS,
  iterations: 3,
  samples: 25,
  warmupSamples: 6,
  run: async () => {
    const runtime = new FakeRuntime();
    const transport = new BatchOrderTransport();
    const batcher = createOrderBatcher(
      { transport, wallet: stubWallet("0x2222222222222222222222222222222222222222") },
      { runtime, maxQueueSize: BATCHER_ORDERS, maxBatchSize: 250, flushIntervalMs: 10 },
    );

    const promises: Promise<unknown>[] = [];
    const controllers: AbortController[] = [];

    // Enqueue 800 orders first (200 per partition key, all below maxBatchSize=250 so all stay queued).
    for (let i = 0; i < 800; i++) {
      const tif = i % 2 === 0 ? ("Gtc" as const) : ("Alo" as const);
      const vaultAddress = (i >> 1) % 2 === 0 ? undefined : VAULT_A;
      const shouldAbort = i % 8 === 0; // 100 pre-dispatch aborts distributed across the deep queue
      const controller = shouldAbort ? new AbortController() : undefined;
      if (controller !== undefined) controllers.push(controller);
      promises.push(
        batcher.enqueue(
          { a: i % 50, b: i % 2 === 0, p: "30000", s: "0.01", r: false, t: { limit: { tif } } },
          { vaultAddress, signal: controller?.signal },
        ),
      );
    }

    // Abort all 100 queued callers while queue depth is 700–800.
    for (const controller of controllers) controller.abort(new Error("caller abort"));

    // Enqueue the remaining 200 orders, then flush and await settlement.
    for (let i = 800; i < BATCHER_ORDERS; i++) {
      const tif = i % 2 === 0 ? ("Gtc" as const) : ("Alo" as const);
      const vaultAddress = (i >> 1) % 2 === 0 ? undefined : VAULT_A;
      promises.push(
        batcher.enqueue(
          { a: i % 50, b: i % 2 === 0, p: "30000", s: "0.01", r: false, t: { limit: { tif } } },
          { vaultAddress },
        ),
      );
    }

    await batcher.flush();
    const settled = await Promise.allSettled(promises);
    await batcher.close();

    let resolved = 0;
    let aborted = 0;
    for (const outcome of settled) {
      if (outcome.status === "fulfilled") resolved++;
      else aborted++;
    }
    if (resolved !== BATCHER_ORDERS - BATCHER_ABORTS || aborted !== BATCHER_ABORTS || batcher.pending !== 0) {
      throw new Error(`Batcher mismatch: resolved=${resolved}, aborted=${aborted}, pending=${batcher.pending}`);
    }
    return { resolved, aborted, batches: transport.batches };
  },
});
