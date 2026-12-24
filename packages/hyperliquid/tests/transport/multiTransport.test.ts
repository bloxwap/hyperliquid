import { describe, expect, test } from "bun:test";
import {
  HedgedTransport,
  HttpRequestError,
  HttpTransport,
  type IRequestTransport,
  type ISubscription,
  type ISubscriptionTransport,
  MultiWebSocketTransport,
  SplitTransport,
  TransportError,
} from "@bloxwap/hyperliquid";
import { FakeRuntime } from "../_fakeRuntime.ts";

// =============================================================================
// Helpers
// =============================================================================

interface StubRequestTransport extends IRequestTransport<"info" | "exchange" | "explorer"> {
  calls: { endpoint: string; payload: unknown; signal?: AbortSignal }[];
}

function makeRequestTransport(
  handler: (endpoint: "info" | "exchange" | "explorer", payload: unknown, signal?: AbortSignal) => Promise<unknown>,
  isTestnet = false,
): StubRequestTransport {
  const calls: { endpoint: string; payload: unknown; signal?: AbortSignal }[] = [];
  return {
    isTestnet,
    calls,
    request<T>(endpoint: "info" | "exchange" | "explorer", payload: unknown, signal?: AbortSignal): Promise<T> {
      calls.push({ endpoint, payload, signal });
      return handler(endpoint, payload, signal) as Promise<T>;
    },
  };
}

interface ControlledSub {
  channel: string;
  payload: unknown;
  emit: (detail: unknown) => void;
  fail: (error: TransportError) => void;
  confirm: () => void;
  rejectConfirm: (error: unknown) => void;
  unsubscribed: boolean;
}

function makeSubTransport(
  autoConfirm = true,
  failUnsubscribe = false,
): {
  transport: ISubscriptionTransport;
  subs: ControlledSub[];
} {
  const subs: ControlledSub[] = [];
  const transport: ISubscriptionTransport = {
    subscribe<T>(
      channel: string,
      payload: unknown,
      listener: (data: CustomEvent<T>) => void,
      options?: { signal?: AbortSignal; onError?: (error: TransportError) => void },
    ): Promise<ISubscription> {
      const deferred = Promise.withResolvers<ISubscription>();
      const failure = new AbortController();
      const ctrl: ControlledSub = {
        channel,
        payload,
        unsubscribed: false,
        emit: (detail) => {
          listener(new CustomEvent(channel, { detail }) as CustomEvent<T>);
        },
        fail: (error) => {
          failure.abort(error);
          options?.onError?.(error);
        },
        confirm: () => {
          deferred.resolve({
            failureSignal: failure.signal,
            unsubscribe: async () => {
              ctrl.unsubscribed = true;
              if (failUnsubscribe) throw new Error("unsubscribe failed");
            },
          });
        },
        rejectConfirm: (error) => {
          deferred.reject(error);
        },
      };
      subs.push(ctrl);
      if (autoConfirm) ctrl.confirm();
      return deferred.promise;
    },
  };
  return { transport, subs };
}

// =============================================================================
// 1. HttpTransport.warmup()
// =============================================================================

describe("HttpTransport.warmup()", () => {
  test("sends zero-weight HEAD to info/exchange/explorer and ignores HTTP status codes", async () => {
    const seen: { url: string; method: string | undefined; cancelled: boolean }[] = [];
    const transport = new HttpTransport({
      apiUrl: "https://edge.example.com",
      rpcUrl: "https://rpc.example.com",
      exchangeTimeout: 2_000,
      fetch: async (input, init) => {
        const record = { url: String(input), method: init?.method, cancelled: false };
        seen.push(record);
        const body = new ReadableStream({
          cancel() {
            record.cancelled = true;
          },
        });
        return new Response(body, { status: 405 });
      },
    });

    await transport.warmup();
    await transport.warmup({ endpoint: "exchange" });
    await transport.warmup({ endpoint: "explorer" });

    expect(seen).toEqual([
      { url: "https://edge.example.com/info", method: "HEAD", cancelled: true },
      { url: "https://edge.example.com/exchange", method: "HEAD", cancelled: true },
      { url: "https://rpc.example.com/explorer", method: "HEAD", cancelled: true },
    ]);
  });

  test("works with timeout: null and global fetch fallback", async () => {
    const origFetch = globalThis.fetch;
    let called = 0;
    globalThis.fetch = (async () => {
      called++;
      return new Response(null, { status: 200 });
    }) as unknown as typeof fetch;
    try {
      const transport = new HttpTransport({ timeout: null });
      await transport.warmup();
      expect(called).toBe(1);
    } finally {
      globalThis.fetch = origFetch;
    }
  });

  test("classifies timeout, caller abort, and network errors as HttpRequestError", async () => {
    const runtime = new FakeRuntime();
    const hanging = new HttpTransport({
      runtime,
      timeout: 50,
      fetch: (_input, init) =>
        new Promise((_resolve, reject) => {
          init?.signal?.addEventListener("abort", () => reject(init.signal!.reason), { once: true });
        }),
    });

    const timeoutPromise = hanging.warmup();
    runtime.advance(50);
    await expect(timeoutPromise).rejects.toThrow("Request timed out after 50 ms");

    const ac = new AbortController();
    const abortPromise = hanging.warmup({ signal: ac.signal });
    ac.abort(new Error("user stop"));
    await expect(abortPromise).rejects.toThrow("Request aborted");

    const failing = new HttpTransport({
      timeout: null,
      fetch: async () => {
        throw new Error("ECONNRESET");
      },
    });
    await expect(failing.warmup()).rejects.toBeInstanceOf(HttpRequestError);
  });
});

// =============================================================================
// 2. SplitTransport
// =============================================================================

describe("SplitTransport", () => {
  test("routes info, infoByType, exchange, and explorer cleanly", async () => {
    const baseInfo = makeRequestTransport(async (_ep, p) => ({ via: "baseInfo", p }));
    const fastMids = makeRequestTransport(async (_ep, p) => ({ via: "fastMids", p }));
    const exchange = makeRequestTransport(async (_ep, p) => ({ via: "exchange", p }));
    const explorer = makeRequestTransport(async (_ep, p) => ({ via: "explorer", p }));

    const split = new SplitTransport({
      info: baseInfo,
      infoByType: { allMids: fastMids },
      exchange,
      explorer,
    });
    expect(split.isTestnet).toBe(false);

    expect(await split.request("info", { type: "allMids" })).toEqual({ via: "fastMids", p: { type: "allMids" } });
    expect(await split.request("info", { type: "meta" })).toEqual({ via: "baseInfo", p: { type: "meta" } });
    expect(await split.request("info", null)).toEqual({ via: "baseInfo", p: null });
    expect(await split.request("exchange", { action: "order" })).toEqual({ via: "exchange", p: { action: "order" } });
    expect(await split.request("explorer", { type: "txDetails" })).toEqual({
      via: "explorer",
      p: { type: "txDetails" },
    });
  });

  test("falls back from infoByType to base info only when fallbackOnError is true and not aborted", async () => {
    const baseInfo = makeRequestTransport(async () => "from-base");
    const brokenOverride = makeRequestTransport(async () => {
      throw new TransportError("provider down");
    });

    const noFallback = new SplitTransport({ info: baseInfo, infoByType: { allMids: brokenOverride } });
    await expect(noFallback.request("info", { type: "allMids" })).rejects.toThrow("provider down");

    const withFallback = new SplitTransport({
      info: baseInfo,
      infoByType: { allMids: brokenOverride },
      fallbackOnError: true,
    });
    expect(await withFallback.request("info", { type: "allMids" })).toBe("from-base");

    const ac = new AbortController();
    ac.abort(new Error("cancelled"));
    await expect(withFallback.request("info", { type: "allMids" }, ac.signal)).rejects.toThrow("provider down");
  });

  test("rejects unconfigured endpoints and validates isTestnet consistency", async () => {
    const mainnet = makeRequestTransport(async () => "ok", false);
    const testnet = makeRequestTransport(async () => "ok", true);

    const readOnly = new SplitTransport({ info: mainnet });
    await expect(readOnly.request("exchange", {})).rejects.toBeInstanceOf(TransportError);
    await expect(readOnly.request("explorer", {})).rejects.toBeInstanceOf(TransportError);
    expect(await readOnly.request("info", { type: "allMids" })).toBe("ok");

    expect(() => new SplitTransport({ info: mainnet, exchange: testnet })).toThrow(TypeError);
    expect(() => new SplitTransport({ info: mainnet, explorer: testnet })).toThrow(TypeError);
    expect(() => new SplitTransport({ info: mainnet, infoByType: { allMids: testnet } })).toThrow(TypeError);
  });
});

// =============================================================================
// 3. HedgedTransport
// =============================================================================

describe("HedgedTransport", () => {
  test("validates upstreams, supports bare transports, and enforces endpoint/infoTypes scoping", async () => {
    expect(() => new HedgedTransport([])).toThrow(TypeError);

    const main = makeRequestTransport(async () => "main", false);
    const testT = makeRequestTransport(async () => "test", true);
    expect(() => new HedgedTransport([main, testT])).toThrow(TypeError);

    const partial = makeRequestTransport(async () => "partial");
    const full = makeRequestTransport(async () => "full");
    const hedged = new HedgedTransport([
      { name: "partial", transport: partial, endpoints: ["info"], infoTypes: ["allMids"] },
      { name: "full", transport: full, endpoints: ["info", "exchange"] },
    ]);

    expect(hedged.isTestnet).toBe(false);
    expect(await hedged.request("info", { type: "allMids" })).toBe("partial");
    expect(await hedged.request("info", { type: "meta" })).toBe("full");
    expect(await hedged.request("info", null)).toBe("full");
    await expect(hedged.request("explorer", {})).rejects.toBeInstanceOf(TransportError);

    const ac = new AbortController();
    ac.abort(new Error("already aborted"));
    await expect(hedged.request("info", { type: "allMids" }, ac.signal)).rejects.toThrow("Request aborted");
  });

  test("hedges slow primary, aborts loser, and re-ranks faster backup to #1 via EWMA", async () => {
    const runtime = new FakeRuntime();
    let slowAborted = 0;

    const slow = makeRequestTransport(
      (_ep, _p, signal) =>
        new Promise((resolve, reject) => {
          const timer = runtime.setTimeout(() => resolve("slow"), 300);
          signal?.addEventListener(
            "abort",
            () => {
              slowAborted++;
              runtime.clearTimeout(timer);
              reject(new Error("aborted"));
            },
            { once: true },
          );
        }),
    );

    const fast = makeRequestTransport(
      () =>
        new Promise((resolve) => {
          runtime.setTimeout(() => resolve("fast"), 10);
        }),
    );

    const hedged = new HedgedTransport(
      [
        { name: "slow", transport: slow },
        { name: "fast", transport: fast },
      ],
      {
        runtime,
        hedgeDelayMs: "adaptive",
        initialHedgeDelayMs: 50,
        minHedgeDelayMs: 20,
        maxHedgeDelayMs: 200,
        hedgeFactor: 1.5,
      },
    );

    // Request 1: slow is tried first; at t=50 hedge fires fast; at t=60 fast wins & aborts slow.
    const p1 = hedged.request<string>("info", { type: "allMids" });
    runtime.advance(50);
    runtime.advance(10);
    expect(await p1).toBe("fast");
    expect(slowAborted).toBe(1);

    const s1 = hedged.stats();
    expect(s1[1]!.ewmaMs).toBe(10);
    expect(s1[1]!.hedgesTriggered).toBe(1);
    expect(s1[1]!.hedgeWins).toBe(1);
    expect(s1[0]!.failures).toBe(0); // Aborted losing arm must not be penalized as a failure.

    // Request 2: fast is now ranked #1 (ewma 10 < Infinity) and answers in 10ms without hedging slow.
    const p2 = hedged.request<string>("info", { type: "allMids" });
    runtime.advance(10);
    expect(await p2).toBe("fast");
    expect(slow.calls.length).toBe(1);
    expect(hedged.stats()[1]!.ewmaMs).toBe(10);
  });

  test("handles immediate parallel race (hedgeDelayMs: 0), fixed delay, null delay, early failover, and caller abort", async () => {
    const runtime = new FakeRuntime();

    // 1. hedgeDelayMs: 0 races immediately; even if slow resolves after winner, late resolve is ignored.
    const d1 = Promise.withResolvers<string>();
    const d2 = Promise.withResolvers<string>();
    const race0 = new HedgedTransport(
      [makeRequestTransport(() => d1.promise), makeRequestTransport(() => d2.promise)],
      { runtime, hedgeDelayMs: 0 },
    );
    const racePromise = race0.request<string>("info", { type: "allMids" });
    d2.resolve("second-won");
    d1.resolve("late-first");
    expect(await racePromise).toBe("second-won");

    // 2. Fixed hedgeDelayMs + caller abort cancels all arms and clears timer.
    const pending = Promise.withResolvers<string>();
    let armAborted = false;
    const abortable = new HedgedTransport(
      [
        {
          name: "a",
          transport: makeRequestTransport(
            (_ep, _p, sig) =>
              new Promise((_res, rej) => {
                sig?.addEventListener(
                  "abort",
                  () => {
                    armAborted = true;
                    rej(new Error("arm aborted"));
                  },
                  { once: true },
                );
              }),
          ),
        },
        { name: "b", transport: makeRequestTransport(() => pending.promise) },
      ],
      { runtime, hedgeDelayMs: 40 },
    );
    const ac = new AbortController();
    const abortedRead = abortable.request("info", { type: "meta" }, ac.signal);
    ac.abort(new Error("caller stop"));
    await expect(abortedRead).rejects.toThrow("Request aborted");
    expect(armAborted).toBe(true);

    // 3. hedgeDelayMs: null disables hedging and fails over immediately on error, rejecting if all fail.
    let failFirst = true;
    const failover = new HedgedTransport(
      [
        {
          name: "p1",
          transport: makeRequestTransport(async () => {
            if (failFirst) throw new TransportError("p1 down");
            return "p1-ok";
          }),
        },
        {
          name: "p2",
          transport: makeRequestTransport(async () => {
            throw new TransportError("p2 down");
          }),
        },
      ],
      { runtime, hedgeDelayMs: null },
    );
    await expect(failover.request("info", { type: "meta" })).rejects.toThrow("p2 down");
    failFirst = false;
    expect(await failover.request("info", { type: "meta" })).toBe("p1-ok");
  });

  test("opens circuit breaker on consecutive failures, tries soonest-cooling when all open, and recovers after cooldown", async () => {
    const runtime = new FakeRuntime();
    let failA = false;
    let failB = false;

    const a = makeRequestTransport(async () => {
      if (failA) throw new TransportError("A down");
      return "A";
    });
    const b = makeRequestTransport(
      () =>
        new Promise((resolve, reject) => {
          runtime.setTimeout(() => {
            if (failB) reject(new TransportError("B down"));
            else resolve("B");
          }, 10);
        }),
    );

    const hedged = new HedgedTransport(
      [
        { name: "a", transport: a },
        { name: "b", transport: b },
      ],
      { runtime, hedgeDelayMs: null, failureThreshold: 2, cooldownMs: 1_000 },
    );

    // Warm A at 0ms so A is ranked #1 ahead of slower B (10ms).
    expect(await hedged.request("info", { type: "allMids" })).toBe("A");
    expect(hedged.stats()[0]!.ewmaMs).toBe(0);

    // Two consecutive failures trip A's circuit breaker while B serves both requests at 10ms.
    failA = true;
    const r1 = hedged.request("info", { type: "allMids" });
    await Promise.resolve();
    runtime.advance(10);
    expect(await r1).toBe("B");

    const r2 = hedged.request("info", { type: "allMids" });
    await Promise.resolve();
    runtime.advance(10);
    expect(await r2).toBe("B");

    expect(hedged.stats()[0]!.circuitOpen).toBe(true);
    expect(a.calls.length).toBe(3);

    // Next request skips cooling A directly to healthy B.
    const r3 = hedged.request("info", { type: "allMids" });
    runtime.advance(10);
    expect(await r3).toBe("B");
    expect(a.calls.length).toBe(3);

    // If B also fails twice, both are cooling; soonest-cooling A is probed first and recovers!
    runtime.advance(200);
    failB = true;
    const f1 = hedged.request("info", { type: "allMids" });
    runtime.advance(10);
    await expect(f1).rejects.toThrow("A down");
    const f2 = hedged.request("info", { type: "allMids" });
    runtime.advance(10);
    await expect(f2).rejects.toThrow("A down");
    expect(hedged.stats()[1]!.circuitOpen).toBe(true);

    // Both A and B are in cooldown, with A's openUntil strictly earlier than B's -> A is tried first and recovers!
    failA = false;
    expect(await hedged.request("info", { type: "allMids" })).toBe("A");
    expect(hedged.stats()[0]!.circuitOpen).toBe(false);
  });

  test("exchangePolicy primary sends once; race holds duplicate-nonce rejections and resolves winner", async () => {
    const runtime = new FakeRuntime();

    // 1. Default primary policy: never duplicates, respects abort without tripping breaker.
    let failPrimary = false;
    const exA = makeRequestTransport(async () => {
      if (failPrimary) throw new TransportError("exchange fail");
      return { status: "ok", via: "A" };
    });
    const exB = makeRequestTransport(async () => ({ status: "ok", via: "B" }));
    const primaryHedged = new HedgedTransport(
      [
        { name: "a", transport: exA },
        { name: "b", transport: exB },
      ],
      { runtime },
    );
    expect(await primaryHedged.request("exchange", { action: "order" })).toEqual({ status: "ok", via: "A" });
    expect(exB.calls.length).toBe(0);

    failPrimary = true;
    await expect(primaryHedged.request("exchange", { action: "order" })).rejects.toThrow("exchange fail");
    expect(primaryHedged.stats()[0]!.failures).toBe(1);

    // Caller abort on primary exchange does not increment failures.
    const abortCtrl = new AbortController();
    const hangEx = new HedgedTransport(
      [
        makeRequestTransport(
          (_ep, _p, sig) =>
            new Promise((_res, rej) => {
              sig?.addEventListener("abort", () => rej(new Error("aborted")), { once: true });
            }),
        ),
      ],
      { runtime },
    );
    const hangP = hangEx.request("exchange", {}, abortCtrl.signal);
    abortCtrl.abort(new Error("stop"));
    await expect(hangP).rejects.toThrow("aborted");
    expect(hangEx.stats()[0]!.failures).toBe(0);

    // 2. exchangePolicy: "race" holds duplicate-nonce response from arm B until arm A returns ok!
    const armA = Promise.withResolvers<unknown>();
    const armB = Promise.withResolvers<unknown>();
    const raceEx = new HedgedTransport(
      [
        { name: "a", transport: makeRequestTransport(() => armA.promise) },
        { name: "b", transport: makeRequestTransport(() => armB.promise) },
      ],
      { runtime, exchangePolicy: "race" },
    );
    const orderP = raceEx.request("exchange", { action: "order", nonce: 123 });
    armB.resolve({ status: "err", response: "Invalid nonce: duplicate nonce 123" });
    await Promise.resolve();
    armA.resolve({ status: "ok", response: { type: "order" } });
    expect(await orderP).toEqual({ status: "ok", response: { type: "order" } });

    // 3. When one arm returns duplicate-nonce and the other rejects, resolves the held nonce response.
    const armC = Promise.withResolvers<unknown>();
    const armD = Promise.withResolvers<unknown>();
    const raceNonceFallback = new HedgedTransport(
      [
        { name: "c", transport: makeRequestTransport(() => armC.promise) },
        { name: "d", transport: makeRequestTransport(() => armD.promise) },
      ],
      { runtime, exchangePolicy: "race" },
    );
    const pNonce = raceNonceFallback.request("exchange", { nonce: 1 });
    armC.resolve({ status: "err", response: "Nonce already used" });
    armD.reject(new TransportError("socket reset"));
    expect(await pNonce).toEqual({ status: "err", response: "Nonce already used" });

    // 4. When all arms reject (non-nonce), rejects with last error; also test non-object win + mid-race abort.
    const allFailRace = new HedgedTransport(
      [
        makeRequestTransport(async () => {
          throw new TransportError("fail-1");
        }),
        makeRequestTransport(async () => {
          throw new TransportError("fail-2");
        }),
      ],
      { runtime, exchangePolicy: "race" },
    );
    await expect(allFailRace.request("exchange", {})).rejects.toThrow("fail-2");

    const primWin = new HedgedTransport(
      [makeRequestTransport(async () => null), makeRequestTransport(async () => "late")],
      { runtime, exchangePolicy: "race" },
    );
    expect(await primWin.request("exchange", {})).toBeNull();

    const acRace = new AbortController();
    const pendingRace = new HedgedTransport(
      [makeRequestTransport(() => new Promise(() => {})), makeRequestTransport(() => new Promise(() => {}))],
      { runtime, exchangePolicy: "race" },
    );
    const pAbortRace = pendingRace.request("exchange", {}, acRace.signal);
    acRace.abort(new Error("abort race"));
    await expect(pAbortRace).rejects.toThrow("Request aborted");
  });

  test("rejects invalid numeric options eagerly in constructor", () => {
    const ok = makeRequestTransport(async () => ({ ok: true }));
    const invalidOptions = [
      { maxHedges: -1 },
      { maxHedges: Number.NaN },
      { maxHedges: 1.5 },
      { ewmaAlpha: Number.NaN },
      { ewmaAlpha: 0 },
      { ewmaAlpha: -0.1 },
      { ewmaAlpha: 1.5 },
      { hedgeDelayMs: Number.NaN },
      { hedgeDelayMs: -1 },
      { hedgeDelayMs: Number.POSITIVE_INFINITY },
      { initialHedgeDelayMs: -1 },
      { minHedgeDelayMs: Number.NaN },
      { maxHedgeDelayMs: Number.POSITIVE_INFINITY },
      { hedgeFactor: 0 },
      { hedgeFactor: Number.NaN },
      { failureThreshold: 0 },
      { failureThreshold: 1.5 },
      { cooldownMs: -1 },
      { cooldownMs: Number.NaN },
    ];
    for (const opts of invalidOptions) {
      expect(() => new HedgedTransport([ok], opts)).toThrow(RangeError);
    }
  });
});

// =============================================================================
// 4. MultiWebSocketTransport
// =============================================================================

describe("MultiWebSocketTransport", () => {
  test("validates upstreams, resolves on first confirm, and cleans up late confirmations on unsubscribe", async () => {
    expect(() => new MultiWebSocketTransport([])).toThrow(TypeError);

    const a = makeSubTransport(false);
    const b = makeSubTransport(false, true);
    const multi = new MultiWebSocketTransport([a.transport, b.transport]);

    const preAborted = new AbortController();
    preAborted.abort(new Error("pre"));
    await expect(
      multi.subscribe("l2Book", { type: "l2Book", coin: "BTC" }, () => {}, { signal: preAborted.signal }),
    ).rejects.toThrow("Subscription aborted");

    const subPromise = multi.subscribe("l2Book", { type: "l2Book", coin: "BTC" }, () => {});
    a.subs[0]!.confirm();
    const handle = await subPromise;
    expect(multi.stats()[0]!.activeSubscriptions).toBe(1);

    // Unsubscribe before b confirms, then confirm b late — b must immediately unsubscribe itself.
    await handle.unsubscribe();
    await handle.unsubscribe(); // idempotent
    b.subs[0]!.confirm();
    await Promise.resolve();
    expect(a.subs[0]!.unsubscribed).toBe(true);
    expect(b.subs[0]!.unsubscribed).toBe(true);
  });

  test("active-active racing deduplicates l2Book, bbo, trades, orderUpdates, userFills, and custom dedup tokens", async () => {
    const a = makeSubTransport(true);
    const b = makeSubTransport(true);
    const multi = new MultiWebSocketTransport(
      [
        { name: "a", transport: a.transport },
        { name: "b", transport: b.transport },
      ],
      { dedupCacheSize: 3 },
    );

    // 1. l2Book monotonic time dedup (plus non-object pass-through)
    const books: unknown[] = [];
    const subBook = await multi.subscribe("l2Book", { type: "l2Book", coin: "BTC" }, (e) => books.push(e.detail));
    a.subs[0]!.emit({ coin: "BTC", time: 100 });
    b.subs[0]!.emit({ coin: "BTC", time: 100 }); // duplicate dropped
    b.subs[0]!.emit({ coin: "BTC", time: 99 }); // stale dropped
    b.subs[0]!.emit({ coin: "BTC", time: 101 }); // newer delivered
    a.subs[0]!.emit("raw-unstructured"); // non-object passes through
    expect(books).toEqual([{ coin: "BTC", time: 100 }, { coin: "BTC", time: 101 }, "raw-unstructured"]);
    await subBook.unsubscribe();

    // 2. trades ring-set dedup: all-unseen, all-seen, partial overlap, missing tid, and eviction past cacheSize=3
    const trades: unknown[] = [];
    const subTrades = await multi.subscribe("trades", { type: "trades", coin: "ETH" }, (e) => trades.push(e.detail));
    a.subs[1]!.emit([{ tid: 1 }, { tid: 2 }]); // all unseen (zero-copy)
    b.subs[1]!.emit([{ tid: 1 }, { tid: 2 }]); // all seen (dropped)
    b.subs[1]!.emit([{ tid: 2 }, { tid: 3 }, { raw: true }]); // partial overlap (filtered to tid:3 + raw)
    a.subs[1]!.emit([{ tid: 4 }]); // evicts tid:1 from size-3 ring
    a.subs[1]!.emit([{ tid: 1 }]); // evicted tid:1 is accepted again (proves bounded ring eviction)
    expect(trades).toEqual([[{ tid: 1 }, { tid: 2 }], [{ tid: 3 }, { raw: true }], [{ tid: 4 }], [{ tid: 1 }]]);
    await subTrades.unsubscribe();

    // 3. orderUpdates dedup
    const updates: unknown[] = [];
    const subOrders = await multi.subscribe("orderUpdates", { type: "orderUpdates" }, (e) => updates.push(e.detail));
    a.subs[2]!.emit([{ order: { oid: 10 }, status: "open", statusTimestamp: 500 }, { bad: true }]);
    b.subs[2]!.emit([
      { order: { oid: 10 }, status: "open", statusTimestamp: 500 },
      { order: { oid: 10 }, status: "filled", statusTimestamp: 501 },
    ]);
    expect(updates).toEqual([
      [{ order: { oid: 10 }, status: "open", statusTimestamp: 500 }, { bad: true }],
      [{ order: { oid: 10 }, status: "filled", statusTimestamp: 501 }],
    ]);
    await subOrders.unsubscribe();

    // 4. userFills snapshot suppression + incremental dedup + malformed fallback
    const fills: unknown[] = [];
    const subFills = await multi.subscribe("userFills", { type: "userFills" }, (e) => fills.push(e.detail));
    a.subs[3]!.emit({ isSnapshot: true, fills: [{ tid: 100 }] });
    b.subs[3]!.emit({ isSnapshot: true, fills: [{ tid: 100 }] }); // duplicate snapshot dropped
    b.subs[3]!.emit({ fills: [{ tid: 100 }] }); // already seen from snapshot -> dropped
    b.subs[3]!.emit({ fills: [{ tid: 100 }, { tid: 101 }, { noTid: true }] }); // partial overlap
    a.subs[3]!.emit({ fills: [{ tid: 102 }] }); // all unseen
    a.subs[3]!.emit({ fills: "not-array" }); // fallback passthrough
    expect(fills).toEqual([
      { isSnapshot: true, fills: [{ tid: 100 }] },
      { fills: [{ tid: 101 }, { noTid: true }] },
      { fills: [{ tid: 102 }] },
      { fills: "not-array" },
    ]);
    await subFills.unsubscribe();

    // 5. Custom dedup extractor (monotonic, id, and undefined fallback) + explicit mode: "race"
    const c1 = makeSubTransport(true);
    const c2 = makeSubTransport(true);
    const custom = new MultiWebSocketTransport([c1.transport, c2.transport], {
      mode: "race",
      dedup: (_ch, detail) => {
        const d = detail as { seq?: number; id?: string };
        if (d.seq !== undefined) return { kind: "monotonic", value: d.seq };
        if (d.id !== undefined) return { kind: "id", value: d.id };
        return undefined;
      },
    });
    const customOut: unknown[] = [];
    const subCustom = await custom.subscribe("customFeed", { type: "customFeed" }, (e) => customOut.push(e.detail));
    c1.subs[0]!.emit({ seq: 1 });
    c2.subs[0]!.emit({ seq: 1 }); // dropped
    c2.subs[0]!.emit({ id: "x" });
    c1.subs[0]!.emit({ id: "x" }); // dropped
    c1.subs[0]!.emit({ other: true }); // undefined fallback -> delivered
    expect(customOut).toEqual([{ seq: 1 }, { id: "x" }, { other: true }]);
    await subCustom.unsubscribe();

    const stats = multi.stats();
    expect(stats[0]!.framesDelivered).toBeGreaterThan(0);
    expect(stats[1]!.duplicatesDropped).toBeGreaterThan(0);
  });

  test("hot-standby cuts over in 0 ms on primary error or stall, and fails only when all upstreams die", async () => {
    const runtime = new FakeRuntime();
    const a = makeSubTransport(true);
    const b = makeSubTransport(true);
    const multi = new MultiWebSocketTransport(
      [
        { name: "primary", transport: a.transport },
        { name: "backup", transport: b.transport },
      ],
      { runtime, mode: "auto", stallTimeoutMs: 1_000 },
    );

    const received: unknown[] = [];
    const errors: TransportError[] = [];
    const sub = await multi.subscribe("allMids", { type: "allMids" }, (e) => received.push(e.detail), {
      onError: (err) => errors.push(err),
    });

    // Primary delivers; backup frame is dropped while primary is healthy.
    a.subs[0]!.emit({ mids: { BTC: "100" } });
    b.subs[0]!.emit({ mids: { BTC: "99" } });
    expect(received).toEqual([{ mids: { BTC: "100" } }]);
    expect(multi.stats()[1]!.duplicatesDropped).toBe(1);

    // Primary stalls for 1000 ms; backup delivers a fresh frame -> automatic 0 ms cutover to backup!
    runtime.advance(1_000);
    b.subs[0]!.emit({ mids: { BTC: "101" } });
    expect(received).toEqual([{ mids: { BTC: "100" } }, { mids: { BTC: "101" } }]);
    expect(multi.stats()[1]!.cutoversTo).toBe(1);

    // Backup now errors -> cuts back to live primary without notifying caller onError!
    b.subs[0]!.fail(new TransportError("backup dropped"));
    expect(errors.length).toBe(0);
    expect(sub.failureSignal?.aborted).toBe(false);
    expect(multi.stats()[0]!.cutoversTo).toBe(1);

    a.subs[0]!.emit({ mids: { BTC: "102" } });
    expect(received).toEqual([{ mids: { BTC: "100" } }, { mids: { BTC: "101" } }, { mids: { BTC: "102" } }]);

    // Now primary also dies -> all upstreams dead -> aborts failureSignal & calls onError once!
    a.subs[0]!.fail(new TransportError("primary dropped"));
    expect(errors.length).toBe(1);
    expect(sub.failureSignal?.aborted).toBe(true);

    // Late frames or errors after close are silently ignored.
    a.subs[0]!.emit({ mids: { BTC: "999" } });
    a.subs[0]!.fail(new TransportError("late"));
    expect(received.length).toBe(3);
    expect(errors.length).toBe(1);
  });

  test("handles initial confirmation failures, non-TransportError wrapping, and stallTimeoutMs: null", async () => {
    const a = makeSubTransport(false);
    const b = makeSubTransport(false);
    const multi = new MultiWebSocketTransport([a.transport, b.transport], { stallTimeoutMs: null });

    // Both fail to confirm (with non-TransportError) -> rejects wrapped in TransportError.
    const pAllFail = multi.subscribe("allMids", { type: "allMids" }, () => {});
    a.subs[0]!.rejectConfirm(new Error("e1"));
    b.subs[0]!.rejectConfirm(new Error("e2"));
    await expect(pAllFail).rejects.toBeInstanceOf(TransportError);

    // First fails to confirm, second succeeds -> resolves cleanly; frame arriving before activeIndex set works.
    const pOneSurvives = multi.subscribe("allMids", { type: "allMids" }, () => {});
    a.subs[1]!.rejectConfirm(new TransportError("a fail"));
    b.subs[1]!.emit({ mids: { BTC: "1" } }); // frame before confirm sets activeIndex
    b.subs[1]!.confirm();
    const handle = await pOneSurvives;
    await handle.unsubscribe();
  });

  test("rejects invalid dedupCacheSize and stallTimeoutMs eagerly in constructor", () => {
    const a = makeSubTransport(true);
    for (const dedupCacheSize of [-1, 0, 1.5, Number.NaN, Number.POSITIVE_INFINITY, 2 ** 32]) {
      expect(() => new MultiWebSocketTransport([a.transport], { dedupCacheSize })).toThrow(RangeError);
    }
    for (const stallTimeoutMs of [-1, Number.NaN, Number.POSITIVE_INFINITY]) {
      expect(() => new MultiWebSocketTransport([a.transport], { stallTimeoutMs })).toThrow(RangeError);
    }
  });
});
