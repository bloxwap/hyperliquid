/**
 * Explicit invariant tests for transport rate limiting, WebSocket quota & keep-alive
 * validation, HyperliquidEventTarget re-entrancy & `{ once: true }` removal,
 * pagination large-page stack safety, and floatToWire safe-integer / carry edge cases.
 * @module
 */

import { describe, expect, test } from "bun:test";
import { collectPages } from "../../src/api/info/_methods/_base/_pagination.ts";
import { TokenBucketRateLimiter } from "../../src/transport/_rateLimiter.ts";
import { HyperliquidEventTarget } from "../../src/transport/websocket/_events.ts";
import { WebSocketKeepAlive } from "../../src/transport/websocket/_keepAlive.ts";
import { WebSocketQuota } from "../../src/transport/websocket/_quota.ts";
import { floatToWire } from "../../src/utils/_format.ts";
import { FakeRuntime } from "../_fakeRuntime.ts";
import { FakeSocket } from "../_fakeSocket.ts";

describe("Transport, Pagination & Utils Invariants", () => {
  describe("TokenBucketRateLimiter weight validation", () => {
    test("rejects NaN, negative, and Infinity weights on acquire, tryAcquire, and charge", async () => {
      const time = new FakeRuntime();
      const limiter = new TokenBucketRateLimiter(10, 60, time);

      for (const bad of [Number.NaN, -1, -0.001, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY]) {
        await expect(limiter.acquire(bad)).rejects.toThrow(RangeError);
        expect(() => limiter.tryAcquire(bad)).toThrow(RangeError);
        expect(() => limiter.charge(bad)).toThrow(RangeError);
      }
      // Bucket remains healthy and unpoisoned after rejected calls
      expect(limiter.tryAcquire(5)).toBe(true);
      expect(limiter.tryAcquire(5)).toBe(true);
      expect(limiter.tryAcquire(1)).toBe(false);
    });
  });

  describe("WebSocketQuota constructor validation", () => {
    test("rejects negative, NaN, Infinity, or non-integer maxSubscriptions and maxUniqueUsers", () => {
      for (const bad of [-1, 1.5, Number.NaN, Number.POSITIVE_INFINITY, Number.MAX_SAFE_INTEGER + 1]) {
        expect(() => new WebSocketQuota({ maxSubscriptions: bad })).toThrow(TypeError);
        expect(() => new WebSocketQuota({ maxUniqueUsers: bad })).toThrow(TypeError);
      }
      // Valid edge values (0 and null) succeed
      const zero = new WebSocketQuota({ maxSubscriptions: 0, maxUniqueUsers: 0 });
      expect(zero.reserveSubscription("0xabc")).toBe("subscriptions");
      const disabled = new WebSocketQuota({ maxSubscriptions: null, maxUniqueUsers: null });
      expect(disabled.reserveSubscription("0xabc")).toBeUndefined();
    });
  });

  describe("WebSocketKeepAlive constructor validation", () => {
    test("rejects non-positive, non-finite, or >2^31-1 interval and timeout", () => {
      const socket = new FakeSocket();
      const events = new HyperliquidEventTarget(socket as unknown as WebSocket);
      for (const bad of [0, -100, Number.NaN, Number.POSITIVE_INFINITY, 2_147_483_648]) {
        expect(() => new WebSocketKeepAlive(socket as unknown as never, events, { interval: bad })).toThrow(RangeError);
        expect(() => new WebSocketKeepAlive(socket as unknown as never, events, { timeout: bad })).toThrow(RangeError);
      }
    });
  });

  describe("HyperliquidEventTarget invariants", () => {
    test("preserves event.type and event.detail on re-entrant frame dispatch", () => {
      const socket = new FakeSocket();
      const events = new HyperliquidEventTarget(socket as unknown as WebSocket);
      const observed: { phase: string; type: string; coin: string }[] = [];

      events.addEventListener("l2Book\0BTC", (e: CustomEvent<{ coin: string }>) => {
        observed.push({ phase: "outer-before", type: e.type, coin: e.detail.coin });
        // Trigger a synchronous nested frame while outer listener is still active
        socket.dispatchEvent(
          new MessageEvent("message", {
            data: JSON.stringify({ channel: "l2Book", data: { coin: "ETH" } }),
          }),
        );
        // Outer event shell must NOT have been overwritten by nested dispatch
        observed.push({ phase: "outer-after", type: e.type, coin: e.detail.coin });
      });
      events.addEventListener("l2Book\0ETH", (e: CustomEvent<{ coin: string }>) => {
        observed.push({ phase: "inner", type: e.type, coin: e.detail.coin });
      });

      socket.dispatchEvent(
        new MessageEvent("message", {
          data: JSON.stringify({ channel: "l2Book", data: { coin: "BTC" } }),
        }),
      );

      expect(observed).toEqual([
        { phase: "outer-before", type: "l2Book\0BTC", coin: "BTC" },
        { phase: "inner", type: "l2Book\0ETH", coin: "ETH" },
        { phase: "outer-after", type: "l2Book\0BTC", coin: "BTC" },
      ]);
    });

    test("removeEventListener detaches an unfired { once: true } listener by original callback", () => {
      const socket = new FakeSocket();
      const events = new HyperliquidEventTarget(socket as unknown as WebSocket);
      let calls = 0;
      const listener = (): void => {
        calls++;
      };

      events.addEventListener("l2Book\0BTC", listener, { once: true });
      events.removeEventListener("l2Book\0BTC", listener);

      socket.dispatchEvent(
        new MessageEvent("message", {
          data: JSON.stringify({ channel: "l2Book", data: { coin: "BTC" } }),
        }),
      );
      expect(calls).toBe(0);
    });
  });

  describe("collectPages large-page stack safety", () => {
    test("handles pages with >150,000 items without exceeding call stack size", async () => {
      const largePage = new Array<number>(150_000);
      for (let i = 0; i < largePage.length; i++) largePage[i] = i;
      async function* gen(): AsyncGenerator<number[]> {
        yield largePage;
        yield [150_000];
      }
      const collected = await collectPages(gen());
      expect(collected.length).toBe(150_001);
      expect(collected[0]).toBe(0);
      expect(collected[150_000]).toBe(150_000);
    });
  });

  describe("floatToWire safe-integer and carry edge cases", () => {
    test("handles safe integers, negative zero, and rounding carries accurately", () => {
      expect(floatToWire(0)).toBe("0");
      expect(floatToWire(-0)).toBe("0");
      expect(floatToWire(42)).toBe("42");
      expect(floatToWire(-9007199254740991)).toBe("-9007199254740991");
      expect(floatToWire(9007199254740991)).toBe("9007199254740991");
      expect(floatToWire(0.9999999999999)).toBe("1");
      expect(floatToWire(-0.9999999999999)).toBe("-1");
      expect(floatToWire(9.9999999999999)).toBe("10");
      expect(floatToWire(-9.9999999999999)).toBe("-10");
      expect(floatToWire(1.2399999999999)).toBe("1.24");
      expect(floatToWire(-1e-13)).toBe("0");
    });
  });
});
