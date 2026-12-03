/**
 * Tests for the typed event target: routing of Hyperliquid envelopes and
 * explorer pushes, and tolerance to malformed frames.
 * @module
 */

import { describe, test } from "bun:test";
import { assert, assertEquals, assertFalse } from "@jsr/std__assert";
import { HyperliquidEventTarget } from "../../../src/transport/websocket/_events.ts";
import { payloadEventType } from "../../../src/transport/websocket/_routing.ts";

// =============================================================================
// Helpers
// =============================================================================

/** Creates a fake WebSocket for testing. */
function createFakeSocket(): WebSocket {
  return new EventTarget() as WebSocket;
}

/** Dispatches a message event to the socket. */
function dispatchMessage(socket: WebSocket, data: string): void {
  socket.dispatchEvent(new MessageEvent("message", { data }));
}

// =============================================================================
// Test Data
// =============================================================================

const MESSAGES = {
  hyperliquidEvent: {
    channel: "testChannel",
    data: { foo: "bar" },
  },
  explorerBlock: [
    {
      blockTime: 1678900000,
      hash: "0x0000000000000000000000000000000000000000000000000000000000000000",
      height: 123,
      numTxs: 42,
      proposer: "0x0000000000000000000000000000000000000000",
    },
  ],
  explorerTxs: [
    {
      action: { type: "someAction" },
      block: 234,
      error: null,
      hash: "0x0000000000000000000000000000000000000000000000000000000000000000",
      time: 1678900001,
      user: "0x0000000000000000000000000000000000000000",
    },
  ],
} as const;

// =============================================================================
// Tests
// =============================================================================

describe("HyperliquidEventTarget", () => {
  describe("message parsing", () => {
    test("HyperliquidEvent dispatches to channel name", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      let received: unknown;
      target.addEventListener(MESSAGES.hyperliquidEvent.channel, (e) => {
        received = e.detail;
      });

      dispatchMessage(socket, JSON.stringify(MESSAGES.hyperliquidEvent));
      assertEquals(received, MESSAGES.hyperliquidEvent.data);
    });

    test("ExplorerBlock dispatches to explorerBlock_", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      let received: unknown;
      target.addEventListener("explorerBlock_", (e) => {
        received = e.detail;
      });

      dispatchMessage(socket, JSON.stringify(MESSAGES.explorerBlock));
      assertEquals(received, MESSAGES.explorerBlock);
    });

    test("ExplorerTxs dispatches to explorerTxs_", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      let received: unknown;
      target.addEventListener("explorerTxs_", (e) => {
        received = e.detail;
      });

      dispatchMessage(socket, JSON.stringify(MESSAGES.explorerTxs));
      assertEquals(received, MESSAGES.explorerTxs);
    });

    test("pong dispatches to pong channel", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      let received = false;
      target.addEventListener("pong", () => {
        received = true;
      });

      dispatchMessage(socket, '{"channel":"pong"}');
      assert(received);
    });
  });

  describe("unlistened-channel frames", () => {
    /** Runs `fn` while counting JSON.parse calls. */
    function countParses(fn: () => void): number {
      const original = JSON.parse;
      let parses = 0;
      JSON.parse = ((text: string, reviver?: (this: unknown, key: string, value: unknown) => unknown) => {
        parses++;
        return original(text, reviver);
      }) as typeof JSON.parse;
      try {
        fn();
      } finally {
        JSON.parse = original;
      }
      return parses;
    }

    test("a frame on a channel nobody listens to is not parsed", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      target.addEventListener("testChannel", () => {});

      const parses = countParses(() => {
        dispatchMessage(socket, '{"channel":"l2Book","data":{"coin":"BTC","levels":[[],[]]}}');
        dispatchMessage(socket, '{"channel":"pong"}');
      });
      assertEquals(parses, 0);
    });

    test("frames on listened channels are still parsed and delivered", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      const received: unknown[] = [];
      target.addEventListener("testChannel", (e) => received.push(e.detail));
      target.addEventListener("pong", () => received.push("pong"));

      const parses = countParses(() => {
        dispatchMessage(socket, '{"channel":"testChannel","data":{"foo":"bar"}}');
        dispatchMessage(socket, '{"channel":"pong"}');
      });
      assertEquals(parses, 2);
      assertEquals(received, [{ foo: "bar" }, "pong"]);
    });

    test("the last listened channel's cached prefix never admits a longer name or a stale channel", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      let calls = 0;
      const listener = (): void => {
        calls++;
      };
      target.addEventListener("chan", listener);
      const parses = countParses(() => {
        dispatchMessage(socket, '{"channel":"chan","data":1}'); // parsed, primes the cache
        dispatchMessage(socket, '{"channel":"chanX","data":2}'); // shares the prefix text, unlistened
        target.removeEventListener("chan", listener);
        dispatchMessage(socket, '{"channel":"chan","data":3}'); // cached, but no longer listened
      });
      assertEquals([parses, calls], [1, 1]);
    });

    test("a listener added later sees the channel's next frame", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      const frame = '{"channel":"testChannel","data":1}';
      dispatchMessage(socket, frame); // skipped: nobody listening yet
      const received: unknown[] = [];
      const listener = (e: CustomEvent<unknown>): void => {
        received.push(e.detail);
      };
      target.addEventListener("testChannel", listener);
      dispatchMessage(socket, frame);
      target.removeEventListener("testChannel", listener);
      dispatchMessage(socket, frame); // skipped again once the last listener left
      assertEquals(received, [1]);
    });

    test("ambiguous raw text falls back to the full parse and keeps delivery exact", () => {
      // Every frame below names `testChannel` only after decoding or as a later duplicate key,
      // so a peek that trusted the leading `{"channel":"...` would wrongly drop it.
      const frames = [
        '{"channel":"other","data":1,"channel":"testChannel"}', // duplicate key: the last wins
        '{"channel":"other","data":2,"\\u0063hannel":"testChannel"}', // escaped duplicate key
        '{"channel":"test\\u0043hannel","data":3}', // escaped channel value
        '{ "channel":"testChannel","data":4}', // not compact
        '{"data":5,"channel":"testChannel"}', // channel not the first key
      ];
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      const received: unknown[] = [];
      target.addEventListener("testChannel", (e) => received.push(e.detail));
      for (const frame of frames) dispatchMessage(socket, frame);
      assertEquals(received, [1, 2, 3, 4, 5]);
    });

    test("explorer arrays and non-JSON frames are unaffected", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      let blocks = 0;
      target.addEventListener("explorerBlock_", () => blocks++);
      dispatchMessage(socket, '{"channel":"unterminated');
      dispatchMessage(socket, "not json");
      dispatchMessage(socket, JSON.stringify(MESSAGES.explorerBlock));
      assertEquals(blocks, 1);
    });
  });

  describe("routed dispatch", () => {
    test("a routed frame reaches only the matching route", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      const seen: string[] = [];
      for (const coin of ["BTC", "ETH"]) {
        target.addEventListener(payloadEventType("l2Book", { type: "l2Book", coin }), () => seen.push(coin));
      }

      dispatchMessage(socket, JSON.stringify({ channel: "l2Book", data: { coin: "ETH", levels: [] } }));
      assertEquals(seen, ["ETH"]);
    });

    test("one candle interval frame reaches only its interval plus primary and channel fallbacks", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      const intervals = ["1m", "3m", "5m", "15m", "30m", "1h", "2h", "4h", "8h", "12h", "1d", "3d", "1w", "1M"];
      const seen: string[] = [];
      for (const interval of intervals) {
        target.addEventListener(payloadEventType("candle", { coin: "BTC", interval }), () => seen.push(interval));
      }
      target.addEventListener(payloadEventType("candle", { coin: "BTC" }), () => seen.push("primary"));
      target.addEventListener("candle", () => seen.push("channel"));
      dispatchMessage(socket, JSON.stringify({ channel: "candle", data: { s: "BTC", i: "1m" } }));
      assertEquals(seen, ["1m", "primary", "channel"]);
      seen.length = 0;
      dispatchMessage(socket, JSON.stringify({ channel: "candle", data: { s: "BTC" } }));
      assertEquals(seen, ["primary", "channel"]);
    });

    test("compound listener mutations do not change the captured primary fallback route", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      const seen: string[] = [];
      target.addEventListener(payloadEventType("candle", { coin: "BTC", interval: "1m" }), (event) => {
        seen.push("interval");
        event.detail.s = "ETH";
      });
      target.addEventListener(payloadEventType("candle", { coin: "BTC" }), () => seen.push("primary"));
      target.addEventListener(payloadEventType("candle", { coin: "ETH" }), () => seen.push("wrong"));
      dispatchMessage(socket, JSON.stringify({ channel: "candle", data: { s: "BTC", i: "1m" } }));
      assertEquals(seen, ["interval", "primary"]);
    });

    test("compound asset and account routes invoke only the requested user and DEX", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      const seen: string[] = [];
      for (const user of ["0x1111", "0x2222"]) {
        target.addEventListener(payloadEventType("activeAssetData", { coin: "BTC", user }), () => seen.push(user));
      }
      for (const channel of ["clearinghouseState", "openOrders", "twapStates"]) {
        for (const dex of ["", "foo", "bar"]) {
          target.addEventListener(payloadEventType(channel, { user: "0xABCD", dex }), () =>
            seen.push(`${channel}:${dex}`),
          );
        }
        target.addEventListener(payloadEventType(channel, { user: "0xabcd" }), () => seen.push(`${channel}:primary`));
        dispatchMessage(socket, JSON.stringify({ channel, data: { user: "0xabcd", dex: "foo" } }));
      }
      dispatchMessage(socket, JSON.stringify({ channel: "activeAssetData", data: { coin: "BTC", user: "0x2222" } }));
      assertEquals(seen, [
        "clearinghouseState:foo",
        "clearinghouseState:primary",
        "openOrders:foo",
        "openOrders:primary",
        "twapStates:foo",
        "twapStates:primary",
        "0x2222",
      ]);
    });

    test("a listener on the bare channel still receives routed frames", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      let broadcast = 0;
      let routed = 0;
      target.addEventListener("l2Book", () => broadcast++);
      target.addEventListener(payloadEventType("l2Book", { type: "l2Book", coin: "BTC" }), () => routed++);

      dispatchMessage(socket, JSON.stringify({ channel: "l2Book", data: { coin: "BTC", levels: [] } }));
      assertEquals(broadcast, 1);
      assertEquals(routed, 1);
    });

    test("a frame without a route key still reaches the bare channel", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      // A coinless l2Book frame cannot be keyed: it goes out on the channel only, which is where
      // every subscription that could not be keyed listens.
      let broadcast = 0;
      let routed = 0;
      target.addEventListener("l2Book", () => broadcast++);
      target.addEventListener(payloadEventType("l2Book", { type: "l2Book", coin: "BTC" }), () => routed++);

      dispatchMessage(socket, JSON.stringify({ channel: "l2Book", data: { levels: [] } }));
      assertEquals(broadcast, 1);
      assertEquals(routed, 0);
    });

    test("an unrouted channel keeps broadcast semantics", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      let calls = 0;
      target.addEventListener("allMids", () => calls++);
      target.addEventListener("allMids", () => calls++); // a second, distinct listener

      dispatchMessage(socket, JSON.stringify({ channel: "allMids", data: { mids: {} } }));
      assertEquals(calls, 2);
    });
  });

  describe("error handling", () => {
    test("invalid JSON does not crash", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      let triggered = false;
      target.addEventListener("anything", () => {
        triggered = true;
      });

      dispatchMessage(socket, "{ invalid json ...");
      assertFalse(triggered);
    });

    test("unrecognized message shape is ignored", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      let triggered = false;
      target.addEventListener("someChannel", () => {
        triggered = true;
      });

      dispatchMessage(socket, '{"foo":"bar"}');
      assertFalse(triggered);
    });

    test("garbage frames never throw out of the handler and leave listeners intact", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      let received = 0;
      target.addEventListener("l2Book", () => received++);

      const garbage = [
        "not json",
        "12345",
        '"just a string"',
        "null",
        "true",
        "{}",
        "[]",
        "[1,2,3]",
        '[{"blockTime":1}]', // partial explorer block
        '{"channel":123,"data":{}}', // channel not a string
        '{"channel":["l2Book"],"data":{}}', // channel not a string
        '{"channel":"error","data":1e1000}', // huge number (Infinity)
        "   ", // whitespace only
        "", // empty frame
      ];
      for (const frame of garbage) {
        dispatchMessage(socket, frame); // must not throw
      }
      assertEquals(received, 0);

      // Subsequent valid frames still dispatch.
      dispatchMessage(socket, JSON.stringify({ channel: "l2Book", data: { coin: "BTC", levels: [] } }));
      assertEquals(received, 1);
    });

    test("a throwing listener neither kills the handler nor starves the other listeners", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      // Bun and Node raise a listener's synchronous throw as an uncaught error, which would
      // kill the process and skip the remaining listeners; the guard contains it instead.
      let survived = 0;
      target.addEventListener("testChannel", () => {
        throw new Error("bug in a listener");
      });
      target.addEventListener("testChannel", () => survived++);

      dispatchMessage(socket, JSON.stringify({ channel: "testChannel", data: {} }));
      assertEquals(survived, 1);

      // The throwing listener stays registered and contained on later frames too.
      dispatchMessage(socket, JSON.stringify({ channel: "testChannel", data: {} }));
      assertEquals(survived, 2);
    });

    test("a removed listener stays removed despite the guard wrapper", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      let calls = 0;
      const listener = (): void => {
        calls++;
      };
      target.addEventListener("testChannel", listener);
      dispatchMessage(socket, JSON.stringify({ channel: "testChannel", data: {} }));

      target.removeEventListener("testChannel", listener);
      dispatchMessage(socket, JSON.stringify({ channel: "testChannel", data: {} }));

      assertEquals(calls, 1);
    });

    test("addEventListener({ once: true }) fires once then detaches (function listener)", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      let calls = 0;
      target.addEventListener("testChannel", () => calls++, { once: true });

      dispatchMessage(socket, JSON.stringify({ channel: "testChannel", data: { n: 1 } }));
      dispatchMessage(socket, JSON.stringify({ channel: "testChannel", data: { n: 2 } }));
      assertEquals(calls, 1);
    });

    test("addEventListener({ once: true }) fires once then detaches (EventListenerObject)", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      let calls = 0;
      const listener: EventListenerObject = {
        handleEvent() {
          calls++;
        },
      };
      target.addEventListener("testChannel", listener, { once: true });

      dispatchMessage(socket, JSON.stringify({ channel: "testChannel", data: {} }));
      dispatchMessage(socket, JSON.stringify({ channel: "testChannel", data: {} }));
      assertEquals(calls, 1);
    });

    test("addEventListener with an already-aborted signal never delivers", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      const signal = AbortSignal.abort();

      let calls = 0;
      target.addEventListener("testChannel", () => calls++, { signal });
      dispatchMessage(socket, JSON.stringify({ channel: "testChannel", data: {} }));
      assertEquals(calls, 0);
    });

    test("re-adding a registered listener with an already-aborted signal leaves it registered", () => {
      // DOM semantics: an aborted signal makes the add a no-op, so the existing
      // registration (plain or once) must survive — matching a native EventTarget.
      for (const once of [false, true]) {
        const socket = createFakeSocket();
        const target = new HyperliquidEventTarget(socket);
        const native = new EventTarget();
        let calls = 0;
        let nativeCalls = 0;
        const listener = (): void => {
          calls++;
        };
        const nativeListener = (): void => {
          nativeCalls++;
        };

        target.addEventListener("testChannel", listener, { once });
        target.addEventListener("testChannel", listener, { signal: AbortSignal.abort() });
        native.addEventListener("testChannel", nativeListener, { once });
        native.addEventListener("testChannel", nativeListener, { signal: AbortSignal.abort() });

        dispatchMessage(socket, JSON.stringify({ channel: "testChannel", data: {} }));
        native.dispatchEvent(new Event("testChannel"));
        assertEquals(calls, 1, `once=${once}`);
        assertEquals(calls, nativeCalls, `once=${once}`);
      }
    });

    test("addEventListener signal abort detaches a live listener", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      const controller = new AbortController();

      let calls = 0;
      target.addEventListener("testChannel", () => calls++, { signal: controller.signal });
      dispatchMessage(socket, JSON.stringify({ channel: "testChannel", data: {} }));
      assertEquals(calls, 1);

      controller.abort();
      dispatchMessage(socket, JSON.stringify({ channel: "testChannel", data: {} }));
      assertEquals(calls, 1);
    });

    test("null listener is a no-op for add and remove", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      target.addEventListener("testChannel", null);
      target.removeEventListener("testChannel", null);
      // No throw, and no listener to fire.
      dispatchMessage(socket, JSON.stringify({ channel: "testChannel", data: {} }));
    });

    test("EventListenerObject is invoked via handleEvent on single- and multi-listener channels", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      let a = 0;
      let b = 0;
      target.addEventListener("solo", {
        handleEvent() {
          a++;
        },
      });
      target.addEventListener("multi", {
        handleEvent() {
          b++;
        },
      });
      target.addEventListener("multi", () => b++);

      dispatchMessage(socket, JSON.stringify({ channel: "solo", data: {} }));
      dispatchMessage(socket, JSON.stringify({ channel: "multi", data: {} }));
      assertEquals(a, 1);
      assertEquals(b, 2);
    });
  });

  describe("listener registry", () => {
    /** Dispatches on `channel` and returns the labels the listeners recorded. */
    function emit(socket: WebSocket, channel: string): void {
      dispatchMessage(socket, JSON.stringify({ channel, data: {} }));
    }

    test("fan-out follows registration order", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      const seen: string[] = [];
      for (const name of ["a", "b", "c"]) target.addEventListener("chan", () => seen.push(name));

      emit(socket, "chan");
      assertEquals(seen, ["a", "b", "c"]);
    });

    test("registering the same listener twice fires it once", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      let calls = 0;
      const listener = (): void => {
        calls++;
      };
      target.addEventListener("chan", listener);
      target.addEventListener("chan", listener);

      emit(socket, "chan");
      assertEquals(calls, 1);
    });

    test("a listener unsubscribed by an earlier listener does not receive the in-flight frame", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      const seen: string[] = [];
      const second = (): void => {
        seen.push("second");
      };
      target.addEventListener("chan", () => {
        seen.push("first");
        target.removeEventListener("chan", second);
      });
      target.addEventListener("chan", second);

      emit(socket, "chan");
      // Matches EventTarget: removal during dispatch takes effect immediately.
      assertEquals(seen, ["first"]);
    });

    test("a listener added during dispatch skips the in-flight frame and runs on the next", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      const seen: string[] = [];
      let added = false;
      target.addEventListener("chan", () => {
        seen.push("first");
        if (added) return;
        added = true;
        target.addEventListener("chan", () => seen.push("late"));
      });

      emit(socket, "chan");
      assertEquals(seen, ["first"]);
      emit(socket, "chan");
      assertEquals(seen, ["first", "first", "late"]);
    });

    test("a listener that removes itself stops receiving frames", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      let calls = 0;
      const self = (): void => {
        calls++;
        target.removeEventListener("chan", self);
      };
      target.addEventListener("chan", self);

      emit(socket, "chan");
      emit(socket, "chan");
      assertEquals(calls, 1);
    });

    test("removing listeners down to one and back up keeps the right set live", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      const seen: string[] = [];
      const a = (): void => void seen.push("a");
      const b = (): void => void seen.push("b");
      const c = (): void => void seen.push("c");

      target.addEventListener("chan", a);
      target.addEventListener("chan", b);
      target.addEventListener("chan", c);
      target.removeEventListener("chan", b); // 3 listeners -> 2
      emit(socket, "chan");
      target.removeEventListener("chan", a); // 2 -> 1, back to the unboxed form
      emit(socket, "chan");
      target.removeEventListener("chan", c); // 1 -> 0, entry dropped
      emit(socket, "chan");
      target.addEventListener("chan", a); // re-registering from empty
      emit(socket, "chan");

      assertEquals(seen, ["a", "c", "c", "a"]);
    });

    test("removing a listener that was never registered leaves the live one alone", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      const seen: string[] = [];
      const live = (): void => void seen.push("live");
      target.addEventListener("chan", live);

      target.removeEventListener("chan", () => {});
      target.removeEventListener("otherChan", live);

      emit(socket, "chan");
      assertEquals(seen, ["live"]);
    });

    test("`once` fires exactly one frame", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);
      let calls = 0;
      target.addEventListener("chan", () => calls++, { once: true });

      emit(socket, "chan");
      emit(socket, "chan");
      assertEquals(calls, 1);
    });

    test("an AbortSignal detaches the listener, and an already-aborted one never attaches", () => {
      const socket = createFakeSocket();
      const target = new HyperliquidEventTarget(socket);

      const controller = new AbortController();
      let live = 0;
      target.addEventListener("chan", () => live++, { signal: controller.signal });
      emit(socket, "chan");
      controller.abort();
      emit(socket, "chan");
      assertEquals(live, 1);

      let never = 0;
      target.addEventListener("chan", () => never++, { signal: AbortSignal.abort() });
      emit(socket, "chan");
      assertEquals(never, 0);
    });
  });
});
