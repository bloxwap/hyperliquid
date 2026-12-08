import { afterEach, beforeEach, expect, test } from "bun:test";
import { type WebSocketQuotaOptions, WebSocketQuota, WebSocketTransport } from "@bloxwap/hyperliquid";
import { FakeRuntime } from "../../_fakeRuntime.ts";
import { RealCloseEvent } from "../../_noCloseEvent.ts";

class Socket extends EventTarget {
  static instances: Socket[] = [];
  static fail = false;
  readyState = 0;
  binaryType = "blob";
  bufferedAmount = 0;
  extensions = "";
  protocol = "";
  constructor(readonly url: string) {
    super();
    if (Socket.fail) throw new Error("construction failed");
    Socket.instances.push(this);
  }
  send(_data: unknown): void {}
  // Keep closing sockets alive until finishClose(), just like an asynchronous native close.
  close(): void {
    this.readyState = 2;
  }
  finishClose(): void {
    this.readyState = 3;
    this.dispatchEvent(new RealCloseEvent("close", { code: 1006 }));
  }
}
const original = globalThis.WebSocket;
// Sockets come from an injected factory and attempt windows run on a virtual clock: nothing global is patched.
let clock: FakeRuntime;
const transports: WebSocketTransport[] = [];
async function settle(): Promise<void> {
  for (let i = 0; i < 8; i++) await Promise.resolve();
}
function transport(quota: WebSocketQuota): WebSocketTransport {
  const result = new WebSocketTransport({
    url: "wss://test.local/ws",
    quota,
    reconnect: { connectionTimeout: null, reconnectionDelay: 0 },
    runtime: clock,
    webSocketFactory: (url) => new Socket(url) as unknown as WebSocket,
  });
  transports.push(result);
  return result;
}
function sharedQuota(options: WebSocketQuotaOptions): WebSocketQuota {
  return new WebSocketQuota({ ...options, runtime: clock });
}
beforeEach(() => {
  clock = new FakeRuntime();
  Socket.instances = [];
  Socket.fail = false;
});
afterEach(() => {
  for (const t of transports.splice(0)) t.close();
  for (const socket of Socket.instances) socket.finishClose();
  expect(globalThis.WebSocket).toBe(original);
});
test("shared transports queue behind the active cap, including closing sockets", async () => {
  const quota = sharedQuota({ maxConnections: 1 });
  const first = transport(quota);
  transport(quota);
  expect(Socket.instances.length).toBe(1);
  expect(quota.connections).toBe(1);
  first.close();
  await settle();
  expect(Socket.instances.length).toBe(1);
  expect(quota.connections).toBe(1);
  Socket.instances[0].finishClose();
  await settle();
  expect(Socket.instances.length).toBe(2);
  expect(quota.connections).toBe(1);
});
test("initial attempts and retry storms share a strict rolling minute", async () => {
  const quota = sharedQuota({ maxConnections: 10, maxConnectionAttemptsPerMinute: 3 });
  transport(quota);
  transport(quota);
  transport(quota);
  transport(quota);
  expect(Socket.instances.length).toBe(3);
  for (const socket of [...Socket.instances]) socket.finishClose();
  clock.advance(0);
  await settle();
  expect(quota.connections).toBe(0);
  clock.advance(59_999);
  await settle();
  expect(Socket.instances.length).toBe(3);
  clock.advance(1);
  await settle();
  expect(Socket.instances.length).toBe(6);
  expect(quota.connections).toBe(3);
});
test("cancelling queued transports never constructs a socket or spends an attempt", async () => {
  const quota = sharedQuota({ maxConnections: 1, maxConnectionAttemptsPerMinute: 2 });
  const first = transport(quota);
  const waiting = transport(quota);
  waiting.close();
  first.close();
  Socket.instances[0].finishClose();
  await settle();
  expect(Socket.instances.length).toBe(1);
  expect(quota.connections).toBe(0);
  transport(quota);
  expect(Socket.instances.length).toBe(2);
});
test("superseding a queued reconnect cancels its old waiter", async () => {
  const quota = sharedQuota({ maxConnections: 1 });
  const first = transport(quota);
  const waiting = transport(quota);
  waiting.socket.reconnect();
  waiting.socket.reconnect();
  first.close();
  Socket.instances[0].finishClose();
  await settle();
  expect(Socket.instances.length).toBe(2);
  expect(quota.connections).toBe(1);
});
test("construction failures release active reservations but count against the attempt window", async () => {
  const quota = sharedQuota({ maxConnections: 1, maxConnectionAttemptsPerMinute: 1 });
  Socket.fail = true;
  transport(quota);
  expect(quota.connections).toBe(0);
  Socket.fail = false;
  clock.advance(0);
  await settle();
  expect(Socket.instances.length).toBe(0);
  clock.advance(60_000);
  await settle();
  expect(Socket.instances.length).toBe(1);
  expect(quota.connections).toBe(1);
});
test("connection guards can be disabled and reservations release idempotently", async () => {
  const quota = sharedQuota({ maxConnections: null, maxConnectionAttemptsPerMinute: null });
  for (let i = 0; i < 40; i++) transport(quota);
  expect(Socket.instances.length).toBe(40);
  const release = await quota.acquireConnection();
  release();
  release();
  expect(quota.connections).toBe(40);
  const abort = new AbortController();
  abort.abort("cancel");
  expect(() => quota.acquireConnection(abort.signal)).toThrow();
  expect(() => sharedQuota({ maxConnections: 0 })).toThrow(TypeError);
});
test("blackholed closing sockets release their quota slot after closeTimeout and late close is idempotent", async () => {
  const quota = sharedQuota({ maxConnections: 1, maxConnectionAttemptsPerMinute: null });
  const first = transport(quota);
  transport(quota);
  expect(Socket.instances.length).toBe(1);
  expect(quota.connections).toBe(1);

  // Close without finishClose() (simulates a half-open TCP blackhole): slot stays held until closeTimeout (1_000 ms).
  first.close();
  clock.advance(999);
  await settle();
  expect(Socket.instances.length).toBe(1);
  expect(quota.connections).toBe(1);

  // At closeTimeout the abandoned slot releases and the queued transport connects immediately.
  clock.advance(1);
  await settle();
  expect(Socket.instances.length).toBe(2);
  expect(quota.connections).toBe(1);

  // A late OS TCP close event on the abandoned socket must not double-release the active transport's slot.
  Socket.instances[0].finishClose();
  await settle();
  expect(quota.connections).toBe(1);
});
test("repeated silent blackholes never exhaust maxConnections when closeTimeout bounds abandoned sockets", async () => {
  const quota = sharedQuota({ maxConnections: 10, maxConnectionAttemptsPerMinute: null });
  const active = new WebSocketTransport({
    url: "wss://test.local/ws",
    quota,
    reconnect: { connectionTimeout: null, closeTimeout: 200, reconnectionDelay: 0 },
    runtime: clock,
    webSocketFactory: (url) => new Socket(url) as unknown as WebSocket,
  });
  transports.push(active);
  expect(Socket.instances.length).toBe(1);

  // 15 consecutive blackholed reconnects (> maxConnections=10), never calling finishClose().
  for (let i = 0; i < 15; i++) {
    active.socket.reconnect();
    clock.advance(200);
    await settle();
  }
  expect(Socket.instances.length).toBe(16);
  expect(quota.connections).toBe(1);
});
test("closeTimeout: null keeps holding the slot until the underlying close event arrives", async () => {
  const quota = sharedQuota({ maxConnections: 1, maxConnectionAttemptsPerMinute: null });
  const first = new WebSocketTransport({
    url: "wss://test.local/ws",
    quota,
    reconnect: { connectionTimeout: null, closeTimeout: null, reconnectionDelay: 0 },
    runtime: clock,
    webSocketFactory: (url) => new Socket(url) as unknown as WebSocket,
  });
  transports.push(first);
  transport(quota);

  first.close();
  clock.advance(60_000);
  await settle();
  expect(Socket.instances.length).toBe(1);
  expect(quota.connections).toBe(1);

  Socket.instances[0].finishClose();
  await settle();
  expect(Socket.instances.length).toBe(2);
  expect(quota.connections).toBe(1);
});
