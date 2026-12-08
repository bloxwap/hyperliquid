/**
 * Offline unit tests exercising remaining edge cases across transport and WebSocket modules.
 * @module
 */

import { describe, expect, test } from "bun:test";
import { relay2, TimeoutWheel } from "../../src/transport/_abort.ts";
import { UNSERIALIZABLE_REQUEST } from "../../src/transport/_redact.ts";
import {
  directExchangeBilling,
  type ExchangeWireWeight,
  exchangeWireJSON,
  isValidatedWireAction,
  registerExchangeWireRequest,
  registerImmutableWireAction,
  registerValidatedWireAction,
} from "../../src/transport/_wire.ts";
import { HttpRequestError, HttpTransport, sharedHttpRateLimiter } from "../../src/transport/http/mod.ts";
import { delay, resolveRuntime, systemRuntime } from "../../src/transport/runtime.ts";
import { WebSocketDispatcher, WebSocketRequestError } from "../../src/transport/websocket/_dispatcher.ts";
import { HyperliquidEventTarget } from "../../src/transport/websocket/_events.ts";
import { WebSocketQuota } from "../../src/transport/websocket/_quota.ts";
import { WebSocketTransport } from "../../src/transport/websocket/mod.ts";
import {
  ReconnectingWebSocket,
  type ReconnectingWebSocketError,
} from "../../src/transport/websocket/_reconnectingSocket.ts";
import { KEY_SEPARATOR } from "../../src/transport/websocket/_routing.ts";
import { WebSocketSubscriptionManager } from "../../src/transport/websocket/_subscriptionManager.ts";
import { drain, FakeRuntime } from "../_fakeRuntime.ts";
import { FakeSocket } from "../_fakeSocket.ts";
import { MockWebSocket, RESPONSES } from "./websocket/_mock.ts";

describe("runtime.ts coverage", () => {
  test("systemRuntime exercises all platform clock, timer, interval, and random methods", async () => {
    expect(typeof systemRuntime.now()).toBe("number");
    expect(typeof systemRuntime.monotonicNow()).toBe("number");
    const rand = systemRuntime.random();
    expect(rand).toBeGreaterThanOrEqual(0);
    expect(rand).toBeLessThan(1);

    const t1 = systemRuntime.setTimeout(() => {}, 60_000);
    systemRuntime.clearTimeout(t1);

    const iv = systemRuntime.setInterval(() => {}, 60_000);
    systemRuntime.clearInterval(iv);

    // Default runtime resolution and normal timer completion in delay().
    await delay(0);

    const clock = new FakeRuntime();
    const resolved = resolveRuntime(clock);
    expect(resolveRuntime(resolved)).toBe(resolved);
    const pending = delay(10, clock);
    clock.advance(10);
    await pending;

    const preAborted = AbortSignal.abort("already-aborted");
    await expect(delay(10, clock, preAborted)).rejects.toBe("already-aborted");
  });
});

describe("_abort.ts coverage", () => {
  test("relay2 handles null/undefined, pre-aborted signals, live signals, and detach", () => {
    // Neither signal
    const t0 = new AbortController();
    const d0 = relay2(null, undefined, t0);
    d0();
    expect(t0.signal.aborted).toBe(false);

    // Only b, already aborted
    const reasonB = new Error("b-pre");
    const t1 = new AbortController();
    const d1 = relay2(undefined, AbortSignal.abort(reasonB), t1);
    expect(t1.signal.aborted).toBe(true);
    expect(t1.signal.reason).toBe(reasonB);
    d1();

    // Only b, live abort and live detach
    const bLive1 = new AbortController();
    const t2 = new AbortController();
    const d2 = relay2(null, bLive1.signal, t2);
    bLive1.abort(reasonB);
    expect(t2.signal.reason).toBe(reasonB);
    d2();

    const bLive2 = new AbortController();
    const t3 = new AbortController();
    const d3 = relay2(null, bLive2.signal, t3);
    d3();
    bLive2.abort(reasonB);
    expect(t3.signal.aborted).toBe(false);

    // Only a, already aborted and live
    const reasonA = new Error("a-pre");
    const t4 = new AbortController();
    relay2(AbortSignal.abort(reasonA), null, t4)();
    expect(t4.signal.reason).toBe(reasonA);

    const aLive = new AbortController();
    const t5 = new AbortController();
    const d5 = relay2(aLive.signal, undefined, t5);
    aLive.abort(reasonA);
    expect(t5.signal.reason).toBe(reasonA);
    d5();

    // Both signals: a already aborted
    const t6 = new AbortController();
    const bOther = new AbortController();
    const d6 = relay2(AbortSignal.abort(reasonA), bOther.signal, t6);
    expect(t6.signal.aborted).toBe(true);
    expect(t6.signal.reason).toBe(reasonA);
    d6();

    // Both signals: b already aborted
    const t7 = new AbortController();
    const aOther = new AbortController();
    const d7 = relay2(aOther.signal, AbortSignal.abort(reasonB), t7);
    expect(t7.signal.aborted).toBe(true);
    expect(t7.signal.reason).toBe(reasonB);
    d7();

    // Both signals live: a aborts first
    const a1 = new AbortController();
    const b1 = new AbortController();
    const t8 = new AbortController();
    const d8 = relay2(a1.signal, b1.signal, t8);
    a1.abort(reasonA);
    expect(t8.signal.aborted).toBe(true);
    expect(t8.signal.reason).toBe(reasonA);
    d8();

    // Both signals live: b aborts first
    const a2 = new AbortController();
    const b2 = new AbortController();
    const t9 = new AbortController();
    const d9 = relay2(a2.signal, b2.signal, t9);
    b2.abort(reasonB);
    expect(t9.signal.aborted).toBe(true);
    expect(t9.signal.reason).toBe(reasonB);
    d9();

    // Both signals live: detach before either aborts
    const a3 = new AbortController();
    const b3 = new AbortController();
    const t10 = new AbortController();
    const d10 = relay2(a3.signal, b3.signal, t10);
    d10();
    a3.abort(reasonA);
    b3.abort(reasonB);
    expect(t10.signal.aborted).toBe(false);
  });

  test("TimeoutWheel disabled handle lazily memoizes its TimeoutError reason", () => {
    const wheel = new TimeoutWheel(new FakeRuntime());
    const handle = wheel.schedule(new AbortController(), null);
    expect(handle.reason).toBeInstanceOf(Error);
    expect(handle.reason).toBe(handle.reason);
    handle.cancel();
  });

  test("TimeoutWheel mid-heap cancel sifts replacement up when last leaf precedes replaced parent", () => {
    const clock = new FakeRuntime();
    const wheel = new TimeoutWheel(clock);
    const fired: string[] = [];
    const add = (label: string, ms: number) => {
      const c = new AbortController();
      c.signal.addEventListener("abort", () => fired.push(label));
      return wheel.schedule(c, ms);
    };
    // Heap indices: 0(10), 1(50), 2(20), 3(60), 4(70), 5(25), 6(30), 7(80), 8(90), 9(15?) ->
    // Build a heap where index 4 has parent index 1 (50), and the last leaf has deadline < 50:
    // 0:10, 1:50, 2:20, 3:60, 4:70, 5:25, 6:30 -> cancelling index 4 swaps with index 6 (30 < parent 50) -> sifts UP!
    add("10", 10);
    add("50", 50);
    add("20", 20);
    add("60", 60);
    const h70 = add("70", 70);
    add("25", 25);
    add("30", 30);

    h70.cancel();
    clock.advance(100);
    expect(fired).toEqual(["10", "20", "25", "30", "50", "60"]);
    expect(clock.pendingTimers).toBe(0);
  });
});

describe("_wire.ts coverage", () => {
  test("isValidatedWireAction and directExchangeBilling cover batch types and decline guards", () => {
    const transport = {};
    const otherTransport = {};

    expect(isValidatedWireAction(null)).toBe(false);
    expect(isValidatedWireAction({})).toBe(false);

    // Non-object / unregistered / wrong transport
    const billing: ExchangeWireWeight = {};
    expect(directExchangeBilling(null, transport, billing)).toBe(false);
    expect(directExchangeBilling({}, transport, billing)).toBe(false);

    // Prototype / toJSON declines
    const protoAction = { type: "order", orders: [{ a: 0 }] };
    registerValidatedWireAction(protoAction);
    expect(isValidatedWireAction(protoAction)).toBe(true);

    const nullProtoReq = Object.assign(Object.create(null) as Record<string, unknown>, { action: protoAction });
    registerExchangeWireRequest(nullProtoReq, protoAction, transport);
    expect(directExchangeBilling(nullProtoReq, otherTransport, billing)).toBe(false);
    expect(directExchangeBilling(nullProtoReq, transport, billing)).toBe(false);

    const toJsonReq = { action: protoAction, toJSON: () => ({}) };
    registerExchangeWireRequest(toJsonReq, protoAction, transport);
    expect(directExchangeBilling(toJsonReq, transport, billing)).toBe(false);

    // Mutated action property declines
    const mutatedReq = { action: protoAction };
    registerExchangeWireRequest(mutatedReq, protoAction, transport);
    mutatedReq.action = { type: "order", orders: [] };
    expect(directExchangeBilling(mutatedReq, transport, billing)).toBe(false);

    // order batch
    const orderAction = { type: "order", orders: Array.from({ length: 40 }, () => ({ a: 0 })) };
    registerValidatedWireAction(orderAction);
    const orderReq = { action: orderAction };
    registerExchangeWireRequest(orderReq, orderAction, transport);
    expect(directExchangeBilling(orderReq, transport, billing)).toBe(true);
    expect(billing).toEqual({ weight: 2, type: "order" });

    // cancel batch
    const cancelAction = { type: "cancel", cancels: Array.from({ length: 40 }, () => ({ a: 0, o: 1 })) };
    registerValidatedWireAction(cancelAction);
    const cancelReq = { action: cancelAction };
    registerExchangeWireRequest(cancelReq, cancelAction, transport);
    expect(directExchangeBilling(cancelReq, transport, billing)).toBe(true);
    expect(billing).toEqual({ weight: 2, type: "cancel" });

    // cancelByCloid batch
    const cancelByCloidAction = {
      type: "cancelByCloid",
      cancels: Array.from({ length: 80 }, () => ({ asset: 0, cloid: "0x01" })),
    };
    registerValidatedWireAction(cancelByCloidAction);
    const cancelByCloidReq = { action: cancelByCloidAction };
    registerExchangeWireRequest(cancelByCloidReq, cancelByCloidAction, transport);
    expect(directExchangeBilling(cancelByCloidReq, transport, billing)).toBe(true);
    expect(billing).toEqual({ weight: 3, type: "cancelByCloid" });

    // batchModify
    const modifyAction = { type: "batchModify", modifies: Array.from({ length: 40 }, () => ({ oid: 1 })) };
    registerValidatedWireAction(modifyAction);
    const modifyReq = { action: modifyAction };
    registerExchangeWireRequest(modifyReq, modifyAction, transport);
    expect(directExchangeBilling(modifyReq, transport, billing)).toBe(true);
    expect(billing).toEqual({ weight: 2, type: "batchModify" });

    // Fallback maxArrayLength + non-string type
    const genericAction = { type: 123, nested: { items: Array.from({ length: 40 }, () => 1) } };
    registerValidatedWireAction(genericAction);
    const genericReq = { action: genericAction };
    registerExchangeWireRequest(genericReq, genericAction, transport);
    expect(directExchangeBilling(genericReq, transport, billing)).toBe(true);
    expect(billing).toEqual({ weight: 2, type: undefined });
  });

  test("exchangeWireJSON handles non-bulk immutable billing and declines non-primitive metadata", () => {
    // Non-bulk immutable action (< 8 elements): keeps native JSON.stringify while populating billing
    const smallAction = { type: "order", orders: [{ a: 0 }] };
    registerImmutableWireAction(smallAction);
    const smallReq = { action: smallAction, signature: { r: "0x1", s: "0x2", v: 27 }, nonce: 1 };
    registerExchangeWireRequest(smallReq, smallAction);

    const billing: ExchangeWireWeight = {};
    expect(exchangeWireJSON(smallReq, billing)).toBeUndefined();
    expect(billing).toEqual({ weight: 1, type: "order" });
    // Second call uses cached entry.weight
    const billing2: ExchangeWireWeight = {};
    expect(exchangeWireJSON(smallReq, billing2)).toBeUndefined();
    expect(billing2).toEqual({ weight: 1, type: "order" });

    // Non-bulk immutable action with non-string type
    const untypedSmall = { type: 42 };
    registerImmutableWireAction(untypedSmall);
    const untypedReq = { action: untypedSmall, signature: { r: "0x1", s: "0x2", v: 27 }, nonce: 2 };
    registerExchangeWireRequest(untypedReq, untypedSmall);
    const billing3: ExchangeWireWeight = {};
    expect(exchangeWireJSON(untypedReq, billing3)).toBeUndefined();
    expect(billing3).toEqual({ weight: 1, type: undefined });

    // Bulk immutable action (>= 8 elements) with non-primitive signature or metadata values declines
    const bulkAction = { type: "order", orders: Array.from({ length: 8 }, (_, i) => ({ a: i })) };
    registerImmutableWireAction(bulkAction);

    const badSigReq = { action: bulkAction, signature: { r: { nested: 1 }, s: "0x2", v: 27 }, nonce: 1 };
    registerExchangeWireRequest(badSigReq, bulkAction);
    expect(exchangeWireJSON(badSigReq)).toBeUndefined();

    for (const badMeta of [{ nonce: 1n }, { vaultAddress: { nested: true } }, { expiresAfter: () => 1 }]) {
      const bulkReq = { action: bulkAction, signature: { r: "0x1", s: "0x2", v: 27 }, ...badMeta };
      registerExchangeWireRequest(bulkReq, bulkAction);
      expect(exchangeWireJSON(bulkReq)).toBeUndefined();
    }
  });
});

describe("http/mod.ts coverage", () => {
  test("validates rateLimit, rateLimit.shared, retryOnRateLimit, invalid shared host URL, and bare HttpRequestError", () => {
    // httpRateLimitHost catch fallback on unparseable URL string
    const fallbackLimiter = sharedHttpRateLimiter("http://[invalid-coverage-host");
    expect(sharedHttpRateLimiter("http://[invalid-coverage-host")).toBe(fallbackLimiter);

    // Invalid rateLimit option type
    expect(() => new HttpTransport({ rateLimit: 123 as unknown as boolean })).toThrow(TypeError);
    expect(() => new HttpTransport({ rateLimit: null as unknown as boolean })).toThrow(TypeError);

    // Invalid rateLimit.shared option type
    expect(() => new HttpTransport({ rateLimit: { shared: "yes" as unknown as boolean } })).toThrow(TypeError);

    // Invalid retryOnRateLimit bounds
    expect(() => new HttpTransport({ retryOnRateLimit: { maxRetries: -1 } })).toThrow(RangeError);
    expect(() => new HttpTransport({ retryOnRateLimit: { maxRetries: 1.5 } })).toThrow(RangeError);
    expect(() => new HttpTransport({ retryOnRateLimit: { maxDelayMs: 0 } })).toThrow(RangeError);
    expect(() => new HttpTransport({ retryOnRateLimit: { maxDelayMs: Infinity } })).toThrow(RangeError);

    // Bare HttpRequestError with no response, detail, or cause
    const bareError = new HttpRequestError();
    expect(bareError.message).toBe("Unknown HTTP request error");
    expect(bareError.status).toBeUndefined();
  });

  test("exchange request uses directExchangeBilling fast path when registered for the transport", async () => {
    const clock = new FakeRuntime();
    const transport = new HttpTransport({
      runtime: clock,
      rateLimit: { capacity: 100, refillPerMinute: 100 },
      fetch: async () => new Response('{"status":"ok"}', { headers: { "Content-Type": "application/json" } }),
    });
    const action = { type: "cancel", cancels: Array.from({ length: 40 }, () => ({ a: 0, o: 1 })) };
    registerValidatedWireAction(action);
    const payload = { action, signature: { r: "0x1", s: "0x2", v: 27 }, nonce: 1 };
    registerExchangeWireRequest(payload, action, transport);

    const result = await transport.request<{ status: string }>("exchange", payload);
    expect(result).toEqual({ status: "ok" });
  });
});

describe("websocket/_events.ts coverage", () => {
  test("compound and primary slot lookup, once duplicate/cancel, compound removal, re-entrancy, and throwing listeners", () => {
    const socket = new MockWebSocket() as unknown as WebSocket & MockWebSocket;
    const events = new HyperliquidEventTarget(socket);

    const candle1m = `candle${KEY_SEPARATOR}BTC${KEY_SEPARATOR}1m`;
    const candle5m = `candle${KEY_SEPARATOR}BTC${KEY_SEPARATOR}5m`;
    const candleEth1m = `candle${KEY_SEPARATOR}ETH${KEY_SEPARATOR}1m`;
    const candlePrimary = `candle${KEY_SEPARATOR}BTC`;
    const bookBtc = `l2Book${KEY_SEPARATOR}BTC`;

    // _getSlot on unregistered routed channel (dispatch === undefined) via once registration
    const tempOnce = () => {};
    events.addEventListener(candle1m, tempOnce, { once: true });
    // Cancel unfired once listener (lines 390-395)
    events.removeEventListener(candle1m, tempOnce);

    // Register compound and primary listeners, then test duplicate `{ once: true }` suppression
    let c1Count = 0;
    const c1 = () => c1Count++;
    const c2 = () => {};
    const c3 = () => {};
    const c4 = () => {};
    const b1 = () => {};

    events.addEventListener(candle1m, c1);
    // Single listener in compound slot -> _getSlot compound + _hasRegistered non-array
    events.addEventListener(candle1m, c1, { once: true });
    // Add a second listener so slot becomes an array -> _hasRegistered array branch
    events.addEventListener(candle1m, c2);
    events.addEventListener(candle1m, c1, { once: true });

    // Primary-only key on compound-capable channel + primary-only channel
    events.addEventListener(candlePrimary, c4);
    events.addEventListener(candlePrimary, c4, { once: true });
    events.addEventListener(bookBtc, b1);
    events.addEventListener(bookBtc, b1, { once: true });

    // Additional compound entries so removal exercises all cleanup branches
    events.addEventListener(candle5m, c2);
    events.addEventListener(candleEth1m, c3);

    socket.mockMessage(RESPONSES.channelEvent("candle", { s: "BTC", i: "1m" }));
    expect(c1Count).toBe(1);

    // Remove listeners in order to exercise partial secondary map, empty secondary map, empty compound map, and primary on compound channel
    events.removeEventListener(candle1m, c2);
    events.removeEventListener(candle1m, c1);
    events.removeEventListener(candle5m, c2);
    events.removeEventListener(candleEth1m, c3);
    events.removeEventListener(candlePrimary, c4);
    events.removeEventListener(bookBtc, b1);

    // Defensive empty-slot guard in _addRegistered when an undefined listener created a slot
    let afterEmpty = 0;
    events.addEventListener("emptySlotChan", undefined as unknown as null);
    events.addEventListener("emptySlotChan", () => afterEmpty++);
    socket.mockMessage(RESPONSES.channelEvent("emptySlotChan", { ok: true }));
    expect(afterEmpty).toBe(1);

    // Re-entrant dispatch allocates a fresh shell while outer shell is busy
    const seen: unknown[] = [];
    let nested = false;
    events.addEventListener("reenterChan", (ev) => {
      if (!nested) {
        nested = true;
        socket.mockMessage(RESPONSES.channelEvent("reenterChan", "inner"));
      }
      seen.push(ev.detail);
    });
    socket.mockMessage(RESPONSES.channelEvent("reenterChan", "outer"));
    expect(seen).toEqual(["inner", "outer"]);

    // Single throwing function listener (line 486) and single throwing EventListenerObject (line 494)
    events.addEventListener("throwFn", () => {
      throw new Error("fn boom");
    });
    socket.mockMessage(RESPONSES.channelEvent("throwFn", 1));

    events.addEventListener("throwObj", {
      handleEvent() {
        throw new Error("obj boom");
      },
    });
    socket.mockMessage(RESPONSES.channelEvent("throwObj", 2));

    // Direct `_onFrame` hook on a real ReconnectingWebSocket + `{ once: true }` firing + `{ signal }` abort
    let fakeRaw!: FakeSocket;
    const realSocket = new ReconnectingWebSocket("wss://test.invalid", {
      runtime: new FakeRuntime(),
      webSocketFactory: () => {
        fakeRaw = new FakeSocket();
        return fakeRaw as unknown as WebSocket;
      },
    });
    const directEvents = new HyperliquidEventTarget(realSocket);
    let directSeen = 0;
    directEvents.addEventListener(
      "l2Book",
      () => {
        directSeen++;
      },
      { once: true },
    );
    const abortCtrl = new AbortController();
    let abortedSeen = 0;
    directEvents.addEventListener(
      "l2Book",
      () => {
        abortedSeen++;
      },
      { signal: abortCtrl.signal },
    );
    abortCtrl.abort();
    fakeRaw.open();
    fakeRaw.receive(RESPONSES.channelEvent("l2Book", { coin: "BTC" }));
    fakeRaw.receive(RESPONSES.channelEvent("l2Book", { coin: "BTC" }));
    expect(directSeen).toBe(1);
    expect(abortedSeen).toBe(0);
    realSocket.close();
  });
});

describe("websocket/_dispatcher.ts coverage", () => {
  test("pre-aborted and pre-terminated non-post requests with quota reject without spending quota", async () => {
    const runtime = new FakeRuntime();
    const quota = new WebSocketQuota({ runtime, rateLimit: { capacity: 1, refillPerMinute: 60 } });
    const socket = new MockWebSocket() as unknown as ReconnectingWebSocket & MockWebSocket;
    const events = new HyperliquidEventTarget(socket);
    const dispatcher = new WebSocketDispatcher(socket, events, 5_000, quota, runtime);

    const abortReason = new Error("caller-aborted");
    await expect(dispatcher.request("subscribe", { type: "allMids" }, AbortSignal.abort(abortReason))).rejects.toThrow(
      "Request aborted",
    );

    // Quota token was NOT spent by the pre-aborted call
    expect(quota.tryAcquireSend()).toBe(true);

    socket.terminate();
    await expect(dispatcher.request("subscribe", { type: "allMids" })).rejects.toThrow(
      "WebSocket connection permanently terminated",
    );
  });

  test("unknown synchronous errors wrap cleanly with frame or unserializable snapshot", async () => {
    const socket = new MockWebSocket() as unknown as ReconnectingWebSocket & MockWebSocket;
    const events = new HyperliquidEventTarget(socket);
    const dispatcher = new WebSocketDispatcher(socket, events, 5_000);

    // Unserializable BigInt payload -> frame is undefined -> UNSERIALIZABLE_REQUEST
    const err1 = await dispatcher.request("post", { bad: 1n }).catch((e: unknown) => e);
    expect(err1).toBeInstanceOf(WebSocketRequestError);
    expect((err1 as WebSocketRequestError).message).toContain("Unknown error while making a WebSocket request");
    expect((err1 as WebSocketRequestError).request).toBe(UNSERIALIZABLE_REQUEST);

    // socket.send throwing -> frame is defined -> parsed snapshot attached
    socket.send = () => {
      throw new Error("socket send blew up");
    };
    const err2 = await dispatcher.request("post", { type: "allMids" }).catch((e: unknown) => e);
    expect(err2).toBeInstanceOf(WebSocketRequestError);
    expect((err2 as WebSocketRequestError).message).toContain("socket send blew up");
    expect((err2 as WebSocketRequestError).request).toEqual({ type: "allMids" });
  });

  test("post request uses exchangeWireJSON fragment reuse when exchangePayload hint is registered", async () => {
    const socket = new MockWebSocket() as unknown as ReconnectingWebSocket & MockWebSocket;
    const events = new HyperliquidEventTarget(socket);
    const dispatcher = new WebSocketDispatcher(socket, events, 5_000);

    const bulkAction = { type: "order", orders: Array.from({ length: 8 }, (_, i) => ({ a: i })) };
    registerImmutableWireAction(bulkAction);
    const exchangePayload = { action: bulkAction, signature: { r: "0x1", s: "0x2", v: 27 }, nonce: 123 };
    registerExchangeWireRequest(exchangePayload, bulkAction);

    const pending = dispatcher.request("post", { type: "action", payload: exchangePayload }, undefined, {
      exchangePayload,
    });
    const sent = JSON.parse(socket.sentMessages[0]!) as { id: number; request: { payload: unknown } };
    expect(sent.request.payload).toEqual(exchangePayload);
    socket.mockMessage(RESPONSES.action(sent.id, { status: "ok", response: { type: "order" } }));
    expect(await pending).toEqual({ status: "ok", response: { type: "order" } });
    socket.terminate();
  });

  test("jsonClone handles plain arrays, array subclasses, sparse arrays, and non-JSON elements on error snapshots", async () => {
    const cases: { payload: Record<string, unknown>; expected: unknown }[] = [
      { payload: { items: [1, "a", true, null] }, expected: { items: [1, "a", true, null] } },
      {
        payload: (() => {
          class SubArray extends Array {}
          const arr = new SubArray();
          arr.push(1, 2);
          return { items: arr };
        })(),
        expected: { items: [1, 2] },
      },
      {
        payload: (() => {
          const sparse: unknown[] = [];
          sparse.length = 1;
          return { items: sparse };
        })(),
        expected: { items: [null] },
      },
      { payload: { items: [undefined] }, expected: { items: [null] } },
    ];

    for (const { payload, expected } of cases) {
      const socket = new MockWebSocket() as unknown as ReconnectingWebSocket & MockWebSocket;
      const events = new HyperliquidEventTarget(socket);
      const dispatcher = new WebSocketDispatcher(socket, events, 5_000);

      const pending = dispatcher
        .request("subscribe", payload, undefined, { subscriptionId: JSON.stringify(payload) })
        .catch((e: unknown) => e);
      socket.disconnect();

      const err = await pending;
      expect(err).toBeInstanceOf(WebSocketRequestError);
      expect((err as WebSocketRequestError).request).toEqual(expected);
      socket.terminate();
    }
  });

  test("lazy frameError request getter caches once materialized and supports direct overwrite via setter", async () => {
    const socket = new MockWebSocket() as unknown as ReconnectingWebSocket & MockWebSocket;
    const events = new HyperliquidEventTarget(socket);
    const dispatcher = new WebSocketDispatcher(socket, events, 5_000);

    const p1 = dispatcher.request("post", { type: "allMids" }).catch((e: unknown) => e);
    const p2 = dispatcher.request("post", { type: "meta" }).catch((e: unknown) => e);
    socket.disconnect();

    const err1 = (await p1) as WebSocketRequestError;
    const err2 = (await p2) as WebSocketRequestError;

    // First read materializes & replaces getter with plain own data property; repeat read returns same object.
    const snap1 = err1.request;
    expect(snap1).toEqual({ type: "allMids" });
    expect(err1.request).toBe(snap1);

    // Writing before reading exercises the setter and drops the closed-over frame cleanly.
    err2.request = { custom: true };
    expect(err2.request).toEqual({ custom: true });
    socket.terminate();
  });
});

describe("websocket/mod.ts ready() fan-in coverage", () => {
  test("shared ready() fan-in rejects all pending waiters (with and without signals) on termination and detaches on sole abort", async () => {
    const clock = new FakeRuntime();
    const transport = new WebSocketTransport({
      url: "wss://test.invalid",
      runtime: clock,
      quota: new WebSocketQuota({ runtime: clock }),
      webSocketFactory: () => new FakeSocket() as unknown as WebSocket,
    });

    // Sole waiter aborts -> detaches shared listeners cleanly.
    const soleAbort = new AbortController();
    const sole = transport.ready(soleAbort.signal);
    soleAbort.abort(new Error("sole-cancel"));
    await expect(sole).rejects.toThrow("Waiting for the connection was aborted");

    // Two concurrent waiters (one with signal, one without) -> both reject when transport closes before open.
    const waiterSignal = new AbortController();
    const w1 = transport.ready(waiterSignal.signal);
    const w2 = transport.ready();
    transport.close();
    await expect(w1).rejects.toThrow("Failed to establish WebSocket connection");
    await expect(w2).rejects.toThrow("Failed to establish WebSocket connection");
    // Aborting the signal afterward must be a no-op (listener was detached on termination).
    waiterSignal.abort(new Error("late-abort"));
  });
});

describe("websocket/_reconnectingSocket.ts coverage", () => {
  test("validates close and reconnect code and UTF-8 reason length", () => {
    const clock = new FakeRuntime();
    const ws = new ReconnectingWebSocket("wss://test.invalid", {
      runtime: clock,
      webSocketFactory: () => new FakeSocket() as unknown as WebSocket,
    });

    expect(() => ws.close(1001)).toThrow();
    expect(() => ws.reconnect(5000)).toThrow();
    expect(() => ws.close(1000, "x".repeat(124))).toThrow();
    expect(() => ws.reconnect(1000, "é".repeat(62))).toThrow();
    ws.close();
  });

  test("throws TypeError when neither webSocketFactory nor global WebSocket is available", () => {
    const origWebSocket = globalThis.WebSocket;
    try {
      (globalThis as { WebSocket?: unknown }).WebSocket = undefined;
      expect(() => new ReconnectingWebSocket("wss://test.invalid")).toThrow(TypeError);
    } finally {
      globalThis.WebSocket = origWebSocket;
    }
  });

  test("handles url/protocols factory failures while active and after close", async () => {
    const clock = new FakeRuntime();
    const boom = new Error("url boom");
    const ws1 = new ReconnectingWebSocket(
      async () => {
        throw boom;
      },
      {
        runtime: clock,
        maxRetries: 0,
        webSocketFactory: () => new FakeSocket() as unknown as WebSocket,
      },
    );
    await drain();
    expect(ws1.terminationSignal.aborted).toBe(true);
    expect((ws1.terminationSignal.reason as ReconnectingWebSocketError).code).toBe("RECONNECTION_LIMIT");
    expect((ws1.terminationSignal.reason as ReconnectingWebSocketError).cause).toBe(boom);

    // Reject after close -> ignored cleanly
    let rejectUrl!: (err: Error) => void;
    const ws2 = new ReconnectingWebSocket(
      () =>
        new Promise<string>((_res, rej) => {
          rejectUrl = rej;
        }),
      {
        runtime: clock,
        webSocketFactory: () => new FakeSocket() as unknown as WebSocket,
      },
    );
    ws2.close();
    rejectUrl(new Error("late url failure"));
    await drain();
    expect((ws2.terminationSignal.reason as ReconnectingWebSocketError).code).toBe("TERMINATED_BY_USER");
  });

  test("handles acquireConnection rejection, post-close rejection/resolution, and webSocketFactory throws", async () => {
    const clock = new FakeRuntime();

    // acquireConnection rejects while active
    const acqErr = new Error("admission denied");
    const ws1 = new ReconnectingWebSocket("wss://test.invalid", {
      runtime: clock,
      maxRetries: 0,
      acquireConnection: async () => {
        throw acqErr;
      },
      webSocketFactory: () => new FakeSocket() as unknown as WebSocket,
    });
    await drain();
    expect(ws1.terminationSignal.aborted).toBe(true);
    expect((ws1.terminationSignal.reason as ReconnectingWebSocketError).cause).toBe(acqErr);

    // acquireConnection rejects after close
    let rejectAcq!: (err: Error) => void;
    const ws2 = new ReconnectingWebSocket("wss://test.invalid", {
      runtime: clock,
      acquireConnection: () =>
        new Promise<() => void>((_res, rej) => {
          rejectAcq = rej;
        }),
      webSocketFactory: () => new FakeSocket() as unknown as WebSocket,
    });
    ws2.close();
    rejectAcq(new Error("late admission error"));
    await drain();
    expect((ws2.terminationSignal.reason as ReconnectingWebSocketError).code).toBe("TERMINATED_BY_USER");

    // acquireConnection resolves after close -> releases immediately
    let resolveAcq!: (release: () => void) => void;
    let releasedLate = 0;
    const ws3 = new ReconnectingWebSocket("wss://test.invalid", {
      runtime: clock,
      acquireConnection: () =>
        new Promise<() => void>((res) => {
          resolveAcq = res;
        }),
      webSocketFactory: () => new FakeSocket() as unknown as WebSocket,
    });
    ws3.close();
    resolveAcq(() => releasedLate++);
    await drain();
    expect(releasedLate).toBe(1);

    // webSocketFactory throws -> releases admission and terminates at maxRetries: 0
    let releasedOnCtorThrow = 0;
    const ws4 = new ReconnectingWebSocket("wss://test.invalid", {
      runtime: clock,
      maxRetries: 0,
      acquireConnection: () => () => releasedOnCtorThrow++,
      webSocketFactory: () => {
        throw new Error("socket ctor failed");
      },
    });
    await drain();
    expect(releasedOnCtorThrow).toBe(1);
    expect(ws4.terminationSignal.aborted).toBe(true);
  });

  test("handles throwing socket.close() on timeout/close/reconnect and throwing socket.send() on buffer flush", async () => {
    const clock = new FakeRuntime();

    // 1) Connection timeout when underlying socket.close() throws
    let releasedTimeout = 0;
    const wsTimeout = new ReconnectingWebSocket("wss://test.invalid", {
      runtime: clock,
      connectionTimeout: 10,
      maxRetries: 0,
      acquireConnection: () => () => releasedTimeout++,
      webSocketFactory: () => {
        const s = new FakeSocket();
        s.close = () => {
          throw new Error("close failed on timeout");
        };
        return s as unknown as WebSocket;
      },
    });
    await drain();
    clock.advance(10);
    expect(releasedTimeout).toBe(1);
    expect(wsTimeout.terminationSignal.aborted).toBe(true);

    // 2) _flushBuffer drops an unsendable buffered message and sends the rest
    let flushSocket!: FakeSocket;
    const wsFlush = new ReconnectingWebSocket("wss://test.invalid", {
      runtime: clock,
      webSocketFactory: () => {
        flushSocket = new FakeSocket((data) => {
          if (data === "bad") throw new Error("send failed");
        });
        return flushSocket as unknown as WebSocket;
      },
    });
    await drain();
    wsFlush.send("bad");
    wsFlush.send("good");
    flushSocket.open();
    expect(flushSocket.sent).toEqual(["bad", "good"]);
    wsFlush.close();

    // 3) ws.close() when underlying socket.close() throws
    let releasedClose = 0;
    const wsClose = new ReconnectingWebSocket("wss://test.invalid", {
      runtime: clock,
      acquireConnection: () => () => releasedClose++,
      webSocketFactory: () => {
        const s = new FakeSocket();
        s.close = () => {
          throw new Error("close failed on user close");
        };
        return s as unknown as WebSocket;
      },
    });
    await drain();
    wsClose.close();
    expect(releasedClose).toBe(1);
    expect(wsClose.terminationSignal.aborted).toBe(true);

    // 4) ws.reconnect() when underlying socket.close() throws
    let releasedReconnect = 0;
    let created = 0;
    const wsReconnect = new ReconnectingWebSocket("wss://test.invalid", {
      runtime: clock,
      acquireConnection: () => () => releasedReconnect++,
      webSocketFactory: () => {
        created++;
        const s = new FakeSocket();
        if (created === 1) {
          s.close = () => {
            throw new Error("close failed on reconnect");
          };
        }
        return s as unknown as WebSocket;
      },
    });
    await drain();
    wsReconnect.reconnect();
    await drain();
    expect(releasedReconnect).toBe(1);
    expect(created).toBe(2);
    wsReconnect.close();
  });
});

describe("websocket/_subscriptionManager.ts coverage", () => {
  test("rejects with fallback lost error when a joiner's lease is retired before an already-resolved confirmation settles", async () => {
    const socket = new MockWebSocket() as unknown as ReconnectingWebSocket & MockWebSocket;
    const events = new HyperliquidEventTarget(socket);
    const dispatcher = new WebSocketDispatcher(socket, events, 5_000);
    const manager = new WebSocketSubscriptionManager(socket, dispatcher, events, true);

    const payload = { type: "l2Book", coin: "BTC" };
    const p1 = manager.subscribe("l2Book", payload, () => {});
    socket.mockMessage(RESPONSES.subscriptionResponse("subscribe", payload));
    const sub1 = await p1;

    // subscription.promise is already resolved; aborting synchronously after calling subscribe()
    // retires handle2 via onAbort before the already-queued resolution microtask settles Promise.race.
    const ac = new AbortController();
    const p2 = manager.subscribe("l2Book", payload, () => {}, { signal: ac.signal });
    ac.abort(new Error("late cancel"));

    await expect(p2).rejects.toThrow("Subscription was lost before the confirmation completed");
    const unsub = sub1.unsubscribe();
    socket.mockMessage(RESPONSES.subscriptionResponse("unsubscribe", payload));
    await unsub;
    socket.terminate();
  });

  test("handles socket error event, rejected unsubscribe on abort, and rejected unsubscribe in catch", async () => {
    // 1) Socket error event triggers _handleClose when resubscribe is false
    {
      const socket = new MockWebSocket() as unknown as ReconnectingWebSocket & MockWebSocket;
      const events = new HyperliquidEventTarget(socket);
      const dispatcher = new WebSocketDispatcher(socket, events, 5_000);
      const manager = new WebSocketSubscriptionManager(socket, dispatcher, events, false);

      let receivedError: WebSocketRequestError | undefined;
      const payload = { type: "l2Book", coin: "ETH" };
      const p = manager.subscribe("l2Book", payload, () => {}, {
        onError: (err) => {
          receivedError = err;
        },
      });
      socket.mockMessage(RESPONSES.subscriptionResponse("subscribe", payload));
      await p;

      socket.error();
      expect(receivedError).toBeInstanceOf(WebSocketRequestError);
      socket.terminate();
    }

    // 2) onAbort wire unsubscribe rejection is absorbed cleanly (line 284)
    {
      const socket = new MockWebSocket() as unknown as ReconnectingWebSocket & MockWebSocket;
      const events = new HyperliquidEventTarget(socket);
      const dispatcher = new WebSocketDispatcher(socket, events, 5_000);
      const manager = new WebSocketSubscriptionManager(socket, dispatcher, events, true);

      const ac = new AbortController();
      const payload = { type: "l2Book", coin: "SOL" };
      const p = manager.subscribe("l2Book", payload, () => {}, { signal: ac.signal });
      ac.abort(new Error("abort pending"));
      // Reject the in-flight wire unsubscribe sent by onAbort
      socket.disconnect();
      await expect(p).rejects.toThrow("Subscription was aborted");
      await drain();
      socket.terminate();
    }

    // 3) catch-block wire unsubscribe rejection is absorbed cleanly (line 319)
    {
      const socket = new MockWebSocket() as unknown as ReconnectingWebSocket & MockWebSocket;
      const events = new HyperliquidEventTarget(socket);
      const dispatcher = new WebSocketDispatcher(socket, events, 5_000);
      const manager = new WebSocketSubscriptionManager(socket, dispatcher, events, true);

      const payload = { type: "l2Book", coin: "ARB" };
      const p0 = manager.subscribe("l2Book", payload, () => {});

      // Suppress onAbort via stopImmediatePropagation so the catch path performs the wire unsubscribe
      const ac = new AbortController();
      ac.signal.addEventListener("abort", (e) => e.stopImmediatePropagation());
      const p1 = manager.subscribe("l2Book", payload, () => {}, { signal: ac.signal });

      // When p0 observes the server rejection first (direct promise), abort ac with the exact same error
      // before p1's abort.race().finally() continuation runs.
      const p0Handled = p0.catch((err) => {
        ac.abort(err);
      });

      socket.mockMessage(RESPONSES.errorChannel('Invalid subscription {"coin":"ARB","type":"l2Book"}'));
      await p0Handled;
      await expect(p1).rejects.toThrow("Subscription was aborted");
      // Reject the wire unsubscribe sent from the catch block
      socket.disconnect();
      await drain();
      socket.terminate();
    }
  });
});
