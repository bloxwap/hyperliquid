/**
 * Route-key churn through the real dispatch path: frames for keys nobody listens on, and
 * subscriptions that come and go, must never grow the event target's per-channel dispatch table
 * — and must never disturb the routes that are still live.
 * @module
 */

import { expect, test } from "bun:test";
import { SubscriptionClient, WebSocketQuota, WebSocketTransport } from "@bloxwap/hyperliquid";
import { HyperliquidEventTarget } from "../../../src/transport/websocket/_events.ts";
import { payloadEventType } from "../../../src/transport/websocket/_routing.ts";
import { installMockWebSocket, lastMockWebSocket, restoreWebSocket } from "../../perf/_helpers.ts";

const channels = ["userFills", "userFundings", "userHistoricalOrders"];
const user = "0xabcdefabcdefabcdefabcdefabcdefabcdefabcd";

/** The private per-channel dispatch table, read for retention assertions only. */
interface DispatchTable {
  bare: unknown;
  primary: Map<string, unknown> | undefined;
  compound: Map<string, Map<string, unknown>> | undefined;
}
function dispatchTable(target: HyperliquidEventTarget): Map<string, DispatchTable> {
  return (target as unknown as { _channels: Map<string, DispatchTable> })._channels;
}
function transportEvents(transport: WebSocketTransport): HyperliquidEventTarget {
  return (transport as unknown as { _hlEvents: HyperliquidEventTarget })._hlEvents;
}

/** An address that is never subscribed. */
function stranger(i: number): string {
  return `0x${i.toString(16).padStart(40, "0")}`;
}

/** Dispatches `count` frames per channel for users nobody listens to, through `send`. */
function churn(send: (frame: unknown) => void, count = 20_000): void {
  for (const channel of channels) {
    for (let i = 0; i < count; i++) send({ channel, data: { user: stranger(i), isSnapshot: false, fills: [] } });
  }
}

test("frames for unregistered routes never grow the dispatch table across channels", () => {
  const socket = new EventTarget() as WebSocket;
  const target = new HyperliquidEventTarget(socket);
  const send = (frame: unknown): void => {
    socket.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(frame) }));
  };
  const delivered = new Map<string, number>();
  for (const channel of channels) {
    target.addEventListener(payloadEventType(channel, { user }), () => {
      delivered.set(channel, (delivered.get(channel) ?? 0) + 1);
    });
  }

  churn(send);
  const table = dispatchTable(target);
  expect([...table.keys()].sort()).toEqual([...channels].sort());
  for (const channel of channels) expect(table.get(channel)!.primary!.size).toBe(1);
  expect(delivered.size).toBe(0); // none of the churned frames reached a keyed listener

  // Live routes are unaffected, and keys still fold address case on the frame side.
  for (const channel of channels) {
    send({ channel, data: { user, isSnapshot: false, fills: [] } });
    send({ channel, data: { user: `0x${user.slice(2).toUpperCase()}`, isSnapshot: false, fills: [] } });
    expect(delivered.get(channel)).toBe(2);
    expect(table.get(channel)!.primary!.size).toBe(1);
  }
}, 30_000);

test("subscription churn leaves only live routes on transports sharing a process", async () => {
  installMockWebSocket();
  const transports: WebSocketTransport[] = [];
  try {
    const sockets = [];
    let delivered = 0;
    for (let i = 0; i < 2; i++) {
      const transport = new WebSocketTransport({
        url: "wss://test.local/ws",
        quota: new WebSocketQuota({ maxUniqueUsers: null }),
      });
      transports.push(transport);
      await transport.ready();
      sockets.push(lastMockWebSocket());
      const client = new SubscriptionClient({ transport });
      await client.userFills({ user }, () => {
        delivered++;
      });
      // Subscribe and unsubscribe a batch of other users: their routes must not outlive them.
      const transient = await Promise.all(
        Array.from({ length: 50 }, (_, j) => client.userFills({ user: stranger(j) }, () => {})),
      );
      await Promise.all(transient.map((subscription) => subscription.unsubscribe()));
    }

    for (const socket of sockets) churn((frame) => socket.serverSend(frame), 5_000);
    for (const transport of transports) {
      expect(dispatchTable(transportEvents(transport)).get("userFills")!.primary!.size).toBe(1);
    }
    for (const socket of sockets) {
      socket.serverSend({ channel: "userFills", data: { user, isSnapshot: false, fills: [] } });
    }
    expect(delivered).toBe(2);
  } finally {
    for (const transport of transports) transport.close();
    restoreWebSocket();
  }
});

test("compound and primary routes stay bounded under secondary-key churn", () => {
  const socket = new EventTarget() as WebSocket;
  const target = new HyperliquidEventTarget(socket);
  const send = (frame: unknown): void => {
    socket.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(frame) }));
  };
  let compound = 0;
  let primary = 0;
  target.addEventListener(payloadEventType("candle", { coin: "BTC", interval: "1m" }), () => compound++);
  target.addEventListener(payloadEventType("candle", { coin: "BTC" }), () => primary++);

  for (let i = 0; i < 20_000; i++) send({ channel: "candle", data: { s: `COIN${i}`, i: "1m" } });
  for (let i = 0; i < 1_000; i++) send({ channel: "candle", data: { s: "BTC", i: `${i}m` } });

  const table = dispatchTable(target).get("candle")!;
  expect(table.compound!.size).toBe(1);
  expect(table.compound!.get("BTC")!.size).toBe(1);
  expect(table.primary!.size).toBe(1);
  expect(compound).toBe(1); // only the "1m" frame of the interval churn
  expect(primary).toBe(1_000); // the primary route sees every BTC frame

  send({ channel: "candle", data: { s: "BTC", i: "1m" } });
  expect([compound, primary]).toEqual([2, 1_001]);
});
