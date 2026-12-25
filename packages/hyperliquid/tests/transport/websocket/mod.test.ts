/**
 * Integration tests for WebSocketTransport against a local WebSocket server
 * speaking the happy-path Hyperliquid protocol.
 * @module
 */

import { afterAll, beforeAll, describe, test } from "bun:test";
import { getEventListeners } from "node:events";
import type { Server, ServerWebSocket } from "bun";
import { assert, assertEquals, assertRejects } from "@jsr/std__assert";
import { WebSocketRequestError, WebSocketTransport } from "@bloxwap/hyperliquid";

// =============================================================================
// Helpers
// =============================================================================

/** The test server carries no per-socket state. */
type TestServer = Server<undefined>;

/** WebSocketTransport that closes itself at the end of an `await using` block. */
class DisposeWebSocketTransport extends WebSocketTransport {
  [Symbol.asyncDispose](): Promise<void> {
    this.close();
    return Promise.resolve();
  }
}

/** Creates a transport connected to the test server (fail-fast reconnect unless overridden). */
function createTransport(
  url: string,
  reconnect: NonNullable<ConstructorParameters<typeof WebSocketTransport>[0]>["reconnect"] = { maxRetries: 0 },
): DisposeWebSocketTransport {
  return new DisposeWebSocketTransport({ url, reconnect });
}

// =============================================================================
// Test Server
// =============================================================================

/** Serves the happy-path Hyperliquid protocol on an ephemeral port. */
function createTestServer(): TestServer {
  return Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request, server): Response | undefined {
      // `upgrade()` returning true means the response is owned by the WebSocket handler below.
      if (server.upgrade(request)) return undefined;
      return new Response(null, { status: 501 });
    },
    websocket: {
      message(socket: ServerWebSocket, message: string | Buffer): void {
        const send = (payload: unknown) => socket.send(JSON.stringify(payload));
        const data = JSON.parse(message.toString());

        if (data.method === "post") {
          // A `fail` marker in the wrapped payload makes the server reject the request.
          if (data.request.payload?.fail) {
            send({ channel: "post", data: { id: data.id, response: { type: "error", payload: "rejected" } } });
            return;
          }
          send({
            channel: "post",
            data: { id: data.id, response: { type: "info", payload: { data: `response:${data.request.type}` } } },
          });
        } else if (data.method === "ping") {
          send({ channel: "pong" });
        } else if (data.method === "drop") {
          socket.close();
        } else if (data.method === "subscribe") {
          send({
            channel: "subscriptionResponse",
            data: { method: "subscribe", subscription: data.subscription },
          });

          const eventChannel = (data.subscription && data.subscription.channel) || "test-channel";
          send({ channel: eventChannel, data: { update: "subscription update" } });
        } else if (data.method === "unsubscribe") {
          send({
            channel: "subscriptionResponse",
            data: { method: "unsubscribe", subscription: data.subscription },
          });
        }
      },
    },
  });
}

// =============================================================================
// Tests
// =============================================================================

describe("WebSocketTransport", () => {
  let server: TestServer;
  let url: string;

  beforeAll(() => {
    server = createTestServer();
    url = `ws://127.0.0.1:${server.port}`;
  });

  afterAll(async () => {
    await server.stop(true);
  });

  test("request() sends request and receives response", async () => {
    await using transport = createTransport(url);
    await transport.ready();

    const result = await transport.request("info", { key: "value" });
    assertEquals(result, "response:info");
  });

  test("request() wraps the exchange endpoint as an action envelope", async () => {
    await using transport = createTransport(url);
    await transport.ready();

    const result = await transport.request("exchange", { key: "value" });
    assertEquals(result, "response:action");
  });

  test("request() error redacts signatures recursively in the public error object", async () => {
    await using transport = createTransport(url);
    await transport.ready();

    const realR = `0x${"a".repeat(64)}`;
    const realS = `0x${"b".repeat(64)}`;
    const payload = {
      fail: true, // makes the test server reject the post
      action: {
        type: "multiSig",
        signatures: [{ r: realR, s: realS, v: 27 }],
        payload: { multiSigUser: "0x111", outerSigner: "0x222", action: { type: "order", orders: [] } },
      },
      signature: { r: realR, s: realS, v: 27 },
      nonce: 999,
    };

    const error = await assertRejects(() => transport.request("exchange", payload), WebSocketRequestError);

    // The transport wraps the payload as { type: "action", payload }, so the signature sits one
    // level down — no real signature hex may appear anywhere in the serialized public error.
    const serialized = JSON.stringify(error.request);
    assert(!serialized.includes("a".repeat(64)), "real r leaked into error.request");
    assert(!serialized.includes("b".repeat(64)), "real s leaked into error.request");
    assert(serialized.includes('"signature":"0x<redacted>"'));
    assert(serialized.includes('"signatures":["0x<redacted>"]'));
    assert(serialized.includes("multiSigUser")); // action content remains
    assertEquals(payload.signature.r, realR); // the caller's object was never mutated
  });

  test("subscription() subscribes, receives event, unsubscribes", async () => {
    await using transport = createTransport(url);
    await transport.ready();

    const channel = "test-channel";
    const payload = { channel, foo: "bar" };

    let received: unknown;
    const { promise: eventPromise, resolve } = Promise.withResolvers<void>();
    const subscription = await transport.subscribe(channel, payload, (e) => {
      received = e.detail;
      resolve();
    });
    await eventPromise;

    assertEquals(received, { update: "subscription update" });

    await subscription.unsubscribe();
  });

  test("resubscribe and timeout accessors proxy to the subscription manager and dispatcher", async () => {
    await using transport = createTransport(url);

    assertEquals(transport.resubscribe, true); // default
    transport.resubscribe = false;
    assertEquals(transport.resubscribe, false);
    transport.resubscribe = true;
    assertEquals(transport.resubscribe, true);

    assertEquals(transport.timeout, 10_000); // default
    transport.timeout = 5_000;
    assertEquals(transport.timeout, 5_000);
    transport.timeout = null; // disabled
    assertEquals(transport.timeout, null);
  });

  describe("ready()", () => {
    test("resolves immediately if already open", async () => {
      await using transport = createTransport(url);
      await transport.ready();

      let macrotaskRan = false;
      const timer = setTimeout(() => {
        macrotaskRan = true;
      }, 0);
      try {
        await transport.ready();
        assertEquals(macrotaskRan, false);
      } finally {
        clearTimeout(timer);
      }
    });

    test("rejects if already aborted", async () => {
      await using transport = createTransport(url);

      const signal = AbortSignal.abort(new Error("Already aborted"));
      const error = await assertRejects(
        () => transport.ready(signal),
        WebSocketRequestError,
        "Waiting for the connection was aborted",
      );
      assertEquals(error.cause, signal.reason);
    });

    test("rejects if aborted later", async () => {
      await using transport = createTransport(url);

      const controller = new AbortController();
      const promise = transport.ready(controller.signal);
      controller.abort(new Error("Aborted later"));

      const error = await assertRejects(() => promise, WebSocketRequestError, "Waiting for the connection was aborted");
      assertEquals(error.cause, controller.signal.reason);
    });

    test("rejects if connection is closed", async () => {
      await using transport = createTransport(url);
      transport.close();

      const error = await assertRejects(
        () => transport.ready(),
        WebSocketRequestError,
        "Failed to establish WebSocket connection",
      );
      assertEquals(error.cause, transport.socket.terminationSignal.reason);
    });

    test("detaches its listeners once settled", async () => {
      await using transport = createTransport(url);

      const terminationBaseline = getEventListeners(transport.socket.terminationSignal, "abort").length;
      const openBaseline = getEventListeners(transport.socket, "open").length;

      const controller = new AbortController();
      await Promise.all(Array.from({ length: 100 }, () => transport.ready(controller.signal)));

      assertEquals(getEventListeners(transport.socket.terminationSignal, "abort").length, terminationBaseline);
      assertEquals(getEventListeners(transport.socket, "open").length, openBaseline);
    });
  });

  describe("connection state", () => {
    test("reports connecting, then connected once the connection is open", async () => {
      await using transport = createTransport(url);
      const states: string[] = [];
      transport.events.addEventListener("connectionstatechange", (event) => states.push(event.detail));

      assertEquals(transport.connectionState, "connecting");
      await transport.ready();

      assertEquals(transport.connectionState, "connected");
      assertEquals(states, ["connected"]);
    });

    test("reports reconnecting after a drop, then connected again", async () => {
      await using transport = createTransport(url, { maxRetries: 1, reconnectionDelay: 10 });
      const states: string[] = [];
      transport.events.addEventListener("connectionstatechange", (event) => states.push(event.detail));
      await transport.ready();

      const { promise: reconnected, resolve } = Promise.withResolvers<void>();
      transport.events.addEventListener("connectionstatechange", (event) => {
        if (event.detail === "connected") resolve();
      });

      transport.socket.send('{"method":"drop"}'); // the server closes the connection
      await reconnected;

      assertEquals(transport.connectionState, "connected");
      assertEquals(states, ["connected", "reconnecting", "connected"]);
    });

    test("close() reports disconnected", async () => {
      await using transport = createTransport(url);
      await transport.ready();

      const { promise: disconnected, resolve } = Promise.withResolvers<void>();
      transport.events.addEventListener("connectionstatechange", (event) => {
        if (event.detail === "disconnected") resolve();
      });

      transport.close();
      await disconnected;
      assertEquals(transport.connectionState, "disconnected");
    });
  });

  describe("close()", () => {
    test("is idempotent", async () => {
      await using transport = createTransport(url);
      await transport.ready();

      transport.close();
      transport.close();
      assert(transport.socket.terminationSignal.aborted);
    });

    test("terminates when called from a close listener", async () => {
      await using transport = createTransport(url, { maxRetries: 1, reconnectionDelay: 10 });
      await transport.ready();

      const { promise: dropped, resolve } = Promise.withResolvers<void>();
      transport.socket.addEventListener(
        "close",
        () => {
          transport.close();
          resolve();
        },
        { once: true },
      );

      transport.socket.send('{"method":"drop"}');
      await dropped;
      assert(transport.socket.terminationSignal.aborted);
    });
  });
});
