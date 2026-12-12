/**
 * Tests for the subscription route keys: both sides of the wire must agree, and everything the
 * table does not know must stay broadcast. The frame side is exercised through the real
 * {@linkcode HyperliquidEventTarget} dispatch, so these pin what a live socket delivers.
 * @module
 */

import { describe, test } from "bun:test";
import { assert, assertEquals, assertFalse } from "@jsr/std__assert";
import { HyperliquidEventTarget } from "../../../src/transport/websocket/_events.ts";
import { KEY_SEPARATOR, payloadEventType } from "../../../src/transport/websocket/_routing.ts";

/** Whether the real event target delivers a `channel` frame carrying `data` to a listener on `eventType`. */
function delivers(channel: string, eventType: string, data: unknown): boolean {
  const socket = new EventTarget() as WebSocket;
  const target = new HyperliquidEventTarget(socket);
  let calls = 0;
  target.addEventListener(eventType, () => calls++);
  socket.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ channel, data }) }));
  return calls > 0;
}

describe("payloadEventType / frame dispatch agreement", () => {
  test("l2Book keys on the coin from both sides", () => {
    assert(delivers("l2Book", payloadEventType("l2Book", { type: "l2Book", coin: "BTC" }), { coin: "BTC" }));
  });

  test("distinct coins get distinct types", () => {
    assert(
      payloadEventType("l2Book", { type: "l2Book", coin: "BTC" }) !==
        payloadEventType("l2Book", { type: "l2Book", coin: "ETH" }),
    );
  });

  test("trades reads the coin out of the frame's first element", () => {
    assert(
      delivers("trades", payloadEventType("trades", { type: "trades", coin: "ETH" }), [
        { coin: "ETH", px: "1" },
        { coin: "ETH", px: "2" },
      ]),
    );
  });

  test("candle reads both coin and interval from the frame", () => {
    assert(
      delivers("candle", payloadEventType("candle", { type: "candle", coin: "ETH", interval: "1m" }), {
        s: "ETH",
        i: "1m",
      }),
    );
    assert(
      payloadEventType("candle", { type: "candle", coin: "ETH", interval: "1h" }) !==
        payloadEventType("candle", { type: "candle", coin: "ETH", interval: "1m" }),
    );
  });

  test("active asset data distinguishes users within a coin, case-insensitively", () => {
    const first = payloadEventType("activeAssetData", { coin: "BTC", user: "0xABCD" });
    assert(delivers("activeAssetData", first, { coin: "BTC", user: "0xabcd" }));
    assert(first !== payloadEventType("activeAssetData", { coin: "BTC", user: "0x1234" }));
  });

  test("account state routes distinguish DEXes, including the base empty string", () => {
    for (const channel of ["clearinghouseState", "openOrders", "twapStates"]) {
      const base = payloadEventType(channel, { user: "0xABCD", dex: "" });
      assert(delivers(channel, base, { user: "0xabcd", dex: "" }));
      assertFalse(delivers(channel, base, { user: "0xabcd", dex: "foo" }));
      assert(base !== payloadEventType(channel, { user: "0xabcd", dex: "foo" }));
    }
  });

  test("user channels key on the address, case-insensitively", () => {
    assert(
      delivers("userFills", payloadEventType("userFills", { type: "userFills", user: "0xAB00" }), {
        user: "0xab00",
        fills: [],
      }),
    );
  });

  test("webData3 reads the address out of the nested userState", () => {
    assert(
      delivers("webData3", payloadEventType("webData3", { type: "webData3", user: "0xab00" }), {
        userState: { user: "0xab00" },
      }),
    );
  });

  test("a coin route does not match another channel's key", () => {
    assert(
      payloadEventType("l2Book", { type: "l2Book", coin: "BTC" }) !==
        payloadEventType("bbo", { type: "bbo", coin: "BTC" }),
    );
  });
});

describe("broadcast fallback", () => {
  test("an unrouted channel keys neither side", () => {
    assertEquals(payloadEventType("allMids", { type: "allMids" }), "allMids");
    assert(delivers("allMids", "allMids", { mids: {} }));
    assertEquals(payloadEventType("l2", { type: "l2", c: "BTC" }), "l2");
    assert(delivers("l2", "l2", { c: "AAAA" }));
    assertEquals(payloadEventType("pac", { type: "pac" }), "pac");
    assert(delivers("pac", "pac", "AAAA"));
    assertEquals(payloadEventType("sac", { type: "sac" }), "sac");
    assert(delivers("sac", "sac", "AAAA"));
  });

  test("an unknown channel is left alone", () => {
    assertEquals(payloadEventType("somethingNew", { type: "somethingNew", coin: "BTC" }), "somethingNew");
    assert(delivers("somethingNew", "somethingNew", { coin: "BTC" }));
    assertFalse(delivers("somethingNew", `somethingNew${KEY_SEPARATOR}BTC`, { coin: "BTC" }));
  });

  test("a routed channel whose payload lacks the key falls back to the channel", () => {
    assertEquals(payloadEventType("l2Book", { type: "l2Book" }), "l2Book");
  });

  test("compound subscriptions missing their secondary field retain the primary route", () => {
    for (const [channel, payload, frame] of [
      ["candle", { coin: "BTC" }, { s: "BTC", i: "1m" }],
      ["activeAssetData", { coin: "BTC" }, { coin: "BTC", user: "0xabcd" }],
      ["openOrders", { user: "0xabcd" }, { user: "0xabcd", dex: "foo" }],
    ] as const) {
      const primary = payloadEventType(channel, payload);
      assert(primary.split(KEY_SEPARATOR).length === 2, primary);
      assert(delivers(channel, primary, frame));
    }
    assertFalse(delivers("candle", payloadEventType("candle", { coin: "BTC" }), null));
    // A frame missing (or with a non-string) secondary field still reaches the primary route.
    assert(delivers("candle", payloadEventType("candle", { coin: "BTC" }), { s: "BTC" }));
    assertFalse(delivers("candle", payloadEventType("candle", { coin: "BTC", interval: "1m" }), { s: "BTC" }));
    assert(
      delivers("activeAssetData", payloadEventType("activeAssetData", { coin: "BTC" }), { coin: "BTC", user: 123 }),
    );
  });

  test("a routed channel whose frame lacks the key falls back to a broadcast", () => {
    for (const [channel, payload, frame] of [
      ["l2Book", { coin: "BTC" }, { levels: [] }],
      ["l2Book", { coin: "BTC" }, null],
      ["trades", { coin: "BTC" }, []],
      ["userFills", { user: "0x2a" }, { user: 42 }],
    ] as const) {
      assertFalse(delivers(channel, payloadEventType(channel, payload), frame));
      assert(delivers(channel, channel, frame)); // still broadcast on the bare channel
    }
  });
});

describe("routed types", () => {
  test("separate channel names from routed types", () => {
    assertEquals(payloadEventType("allMids", { type: "allMids" }), "allMids");
    assert(payloadEventType("l2Book", { type: "l2Book", coin: "BTC" }).includes(KEY_SEPARATOR));
  });
});

describe("activeAssetCtx and activeSpotAssetCtx are one subscription by design", () => {
  // This pair blocked the routing change during review, on the theory that routing could deliver
  // perp context to a spot subscriber. It cannot, and this pins down why.
  //
  // Both API methods declare `type: v.literal("activeAssetCtx")`, and both call
  // `transport.subscribe(payload.type, payload, ...)` -- so the channel is "activeAssetCtx" for
  // both, the wire request is byte-identical, and both filter on `e.detail.coin === payload.coin`.
  // They are indistinguishable to the server by design; the only real difference between them is
  // the TypeScript type of the event handed back. A given coin therefore resolves to ONE
  // subscription carrying both listeners, exactly as it did before routing existed, so routing by
  // coin is behaviour-preserving here.
  test("both methods' payloads route to the same event type", () => {
    const perpPayload = { type: "activeAssetCtx", coin: "@1" };
    const spotPayload = { type: "activeAssetCtx", coin: "@1" };

    const perpType = payloadEventType("activeAssetCtx", perpPayload);
    assertEquals(perpType, payloadEventType("activeAssetCtx", spotPayload));

    // The incoming frame resolves to that same type, so both listeners are reached.
    assert(delivers("activeAssetCtx", perpType, { coin: "@1", ctx: { markPx: "1" } }));
  });

  test("a different coin routes elsewhere, which is the fan-out being removed", () => {
    const subscribed = payloadEventType("activeAssetCtx", { type: "activeAssetCtx", coin: "@1" });
    assert(
      !delivers("activeAssetCtx", subscribed, { coin: "@2", ctx: { markPx: "2" } }),
      "a frame for another coin must not reach this subscription",
    );
  });
});
