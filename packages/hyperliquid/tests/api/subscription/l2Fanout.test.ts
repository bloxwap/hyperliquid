import { expect, spyOn, test } from "bun:test";
import { deflateRawSync } from "node:zlib";
import { SubscriptionClient, WebSocketQuota, WebSocketTransport } from "@bloxwap/hyperliquid";
import type { L2Diff, L2Event, L2Snapshot } from "@bloxwap/hyperliquid/api/subscription";
import type { ISubscription, ISubscriptionTransport } from "@bloxwap/hyperliquid/transport";
import { _setForceStreamDecompressForTests } from "../../../src/api/subscription/_methods/_base/_decompress.ts";
import { SubscriptionTracker, trackerFor } from "../../../src/api/subscription/_methods/_base/_tracking.ts";
import { l2 } from "../../../src/api/subscription/_methods/l2.ts";
import { installMockWebSocket, lastMockWebSocket, restoreWebSocket } from "../../perf/_helpers.ts";

function makeSnapshot(coin: string, time: number, spread?: string): { s: L2Snapshot } {
  const s: L2Snapshot = {
    coin,
    time,
    levels: [[{ px: "100", sz: "1", n: 2 }], [{ px: "101", sz: "3", n: 4 }]],
    ...(spread === undefined ? {} : { spread }),
  };
  return { s };
}

function makeDiff(coin: string, t: number, spread?: string): L2Diff {
  return {
    c: coin,
    t,
    l: [[{ p: "100", s: String(t) }], [{ p: "101", s: String(t + 1) }]],
    r: [[0], [1]],
    ...(spread === undefined ? {} : { s: spread }),
  };
}

function compressed(diff: unknown): { c: string } {
  return { c: Buffer.from(deflateRawSync(Buffer.from(JSON.stringify(diff)))).toString("base64") };
}

function createTransport(): WebSocketTransport {
  return new WebSocketTransport({ url: "wss://test.local/ws", quota: new WebSocketQuota() });
}

async function flush(): Promise<void> {
  for (let i = 0; i < 4; i++) await new Promise((resolve) => setTimeout(resolve, 0));
}

async function waitUntil(condition: () => boolean, timeoutMs = 2_000): Promise<void> {
  const deadline = performance.now() + timeoutMs;
  while (!condition() && performance.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 1));
  }
}

for (const stream of [false, true]) {
  test(`l2 fan-out decodes once per frame across same-coin and sibling-coin listeners (${stream ? "stream" : "native"})`, async () => {
    installMockWebSocket();
    _setForceStreamDecompressForTests(stream);
    const transport = createTransport();
    const parse = JSON.parse;
    let decodes = 0;
    const spy = spyOn(JSON, "parse").mockImplementation((text: string, ...args: unknown[]) => {
      if (text.startsWith('{"c":')) decodes++;
      return parse(text, ...(args as []));
    });
    try {
      await transport.ready();
      const client = new SubscriptionClient({ transport });
      const btcEvents: L2Event[] = [];
      const ethEvents: L2Event[] = [];
      const solEvents: L2Event[] = [];

      // Multiple listeners on BTC + sibling coins ETH & SOL on the same transport.
      await client.l2({ c: "BTC" }, (event) => {
        btcEvents.push(event);
        if ("s" in event) {
          event.s.levels[0][0]!.px = "mutated";
          event.s.levels[1].push({ px: "999", sz: "9", n: 1 });
        } else {
          event.u.l[0][0]!.p = "mutated";
          event.u.r[0].push(99);
        }
      });
      for (let i = 0; i < 3; i++) {
        await client.l2({ c: "BTC" }, (event) => {
          if ("s" in event) {
            expect(event.s.levels[0][0]!.px).toBe("100");
            expect(event.s.levels[1]).toHaveLength(1);
          } else {
            expect(event.u.l[0][0]!.p).toBe("100");
            expect(event.u.r[0]).toEqual([0]);
          }
          btcEvents.push(event);
        });
      }
      const ethSub = await client.l2({ c: "ETH" }, (event) => ethEvents.push(event));
      await client.l2({ c: "SOL" }, (event) => solEvents.push(event));

      const socket = lastMockWebSocket();
      socket.serverSend({ channel: "l2", data: makeSnapshot("BTC", 1) });
      socket.serverSend({ channel: "l2", data: makeSnapshot("BTC", 2, "0.5") });
      socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 3)) });
      socket.serverSend({ channel: "l2", data: compressed(makeDiff("ETH", 4, "0.2")) });
      socket.serverSend({ channel: "l2", data: { u: makeDiff("SOL", 5) } });
      await waitUntil(() => btcEvents.length >= 12 && ethEvents.length >= 1 && solEvents.length >= 1);
      expect(decodes).toBe(2);
      expect(btcEvents).toHaveLength(12);
      expect(new Set(btcEvents).size).toBe(12);
      expect(ethEvents).toEqual([{ u: makeDiff("ETH", 4, "0.2") }]);
      expect(solEvents).toEqual([{ u: makeDiff("SOL", 5) }]);

      // Unsubscribing ETH must not detach BTC or SOL listeners.
      await ethSub.unsubscribe();
      socket.serverSend({ channel: "l2", data: compressed(makeDiff("ETH", 6)) });
      socket.serverSend({ channel: "l2", data: compressed(makeDiff("SOL", 7)) });
      await waitUntil(() => solEvents.length >= 2 && decodes >= 4);
      expect(decodes).toBe(4);
      expect(ethEvents).toHaveLength(1);
      expect(solEvents).toEqual([{ u: makeDiff("SOL", 5) }, { u: makeDiff("SOL", 7) }]);
    } finally {
      spy.mockRestore();
      transport.close();
      _setForceStreamDecompressForTests(false);
      restoreWebSocket();
    }
  });

  test(`sibling subscriptions on the same coin (different s/m) stay mutation-isolated (${stream ? "stream" : "native"})`, async () => {
    installMockWebSocket();
    _setForceStreamDecompressForTests(stream);
    const transport = createTransport();
    const parse = JSON.parse;
    let decodes = 0;
    const spy = spyOn(JSON, "parse").mockImplementation((text: string, ...args: unknown[]) => {
      if (text.startsWith('{"c":')) decodes++;
      return parse(text, ...(args as []));
    });
    try {
      await transport.ready();
      const client = new SubscriptionClient({ transport });
      const firstObserved: L2Event[] = [];
      const secondObserved: L2Event[] = [];

      const sub1 = await client.l2({ c: "BTC" }, (event) => {
        firstObserved.push(event);
        if ("s" in event) event.s.levels[0][0]!.sz = "mutated";
        else event.u.l[0][0]!.s = "mutated";
      });
      const sub2 = await client.l2({ c: "BTC", s: 4 }, (event) => {
        secondObserved.push(event);
        if ("s" in event) expect(event.s.levels[0][0]!.sz).toBe("1");
        else expect(event.u.l[0][0]!.s).toBe("10");
      });

      const socket = lastMockWebSocket();
      socket.serverSend({ channel: "l2", data: makeSnapshot("BTC", 1, "1.0") });
      socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 10, "1.0")) });
      await waitUntil(() => firstObserved.length >= 2 && secondObserved.length >= 2);
      expect(decodes).toBe(1);
      expect(firstObserved).toHaveLength(2);
      expect(secondObserved).toHaveLength(2);

      // Releasing one slot drops coinSlots from 2 -> 1 without disturbing the remaining slot.
      await sub1.unsubscribe();
      socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 10)) });
      await waitUntil(() => secondObserved.length >= 3);
      expect(secondObserved).toHaveLength(3);
      await sub2.unsubscribe();
    } finally {
      spy.mockRestore();
      transport.close();
      _setForceStreamDecompressForTests(false);
      restoreWebSocket();
    }
  });
}

test("stream mode preserves strict arrival order across interleaved compressed diffs, uncompressed diffs, and snapshots", async () => {
  installMockWebSocket();
  _setForceStreamDecompressForTests(true);
  const transport = createTransport();
  try {
    await transport.ready();
    const client = new SubscriptionClient({ transport });
    const sequence: string[] = [];
    await client.l2({ c: "ETH" }, (event) => {
      if ("s" in event) sequence.push(`s:${event.s.time}`);
      else sequence.push(`u:${event.u.t}`);
    });
    const socket = lastMockWebSocket();
    socket.serverSend({ channel: "l2", data: makeSnapshot("ETH", 1) });
    socket.serverSend({ channel: "l2", data: compressed(makeDiff("ETH", 2)) });
    // Arrives while compressed diff 2 is queued/inflating: must queue behind it rather than overtake.
    socket.serverSend({ channel: "l2", data: { u: makeDiff("ETH", 3) } });
    socket.serverSend({ channel: "l2", data: makeSnapshot("ETH", 4) });
    socket.serverSend({ channel: "l2", data: compressed(makeDiff("ETH", 5)) });
    await waitUntil(() => sequence.length >= 5);

    expect(sequence).toEqual(["s:1", "u:2", "u:3", "s:4", "u:5"]);
  } finally {
    transport.close();
    _setForceStreamDecompressForTests(false);
    restoreWebSocket();
  }
});

test("stream fan-out keeps arrival order through corrupt frames and throwing listeners", async () => {
  installMockWebSocket();
  _setForceStreamDecompressForTests(true);
  const transport = createTransport();
  const error = spyOn(console, "error").mockImplementation(() => {});
  try {
    await transport.ready();
    const client = new SubscriptionClient({ transport });
    const observed: number[] = [];
    await client.l2({ c: "BTC" }, () => {
      throw new Error("listener failed");
    });
    await client.l2({ c: "BTC" }, (event) => {
      if ("u" in event) observed.push(event.u.t);
    });
    // Sibling coin verifies corrupt compressed frame is logged once, not once per coin.
    await client.l2({ c: "ETH" }, () => {});

    const socket = lastMockWebSocket();
    socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 1)) });
    socket.serverSend({ channel: "l2", data: { c: "invalid" } });
    socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 2)) });
    socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 3)) });
    await waitUntil(() => observed.length >= 3 && error.mock.calls.length >= 4);

    expect(observed).toEqual([1, 2, 3]);
    // 3 throws from the first BTC listener + 1 logged decode failure for `{ c: "invalid" }`.
    expect(error.mock.calls.length).toBe(4);
  } finally {
    error.mockRestore();
    transport.close();
    _setForceStreamDecompressForTests(false);
    restoreWebSocket();
  }
});

test("sync mode logs a corrupt compressed frame once across multiple sibling coins", async () => {
  installMockWebSocket();
  const transport = createTransport();
  const error = spyOn(console, "error").mockImplementation(() => {});
  try {
    await transport.ready();
    const client = new SubscriptionClient({ transport });
    const observed: number[] = [];
    await client.l2({ c: "BTC" }, (event) => {
      if ("u" in event) observed.push(event.u.t);
    });
    await client.l2({ c: "ETH" }, () => {});
    const socket = lastMockWebSocket();
    socket.serverSend({ channel: "l2", data: { c: "invalid" } });
    socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 9)) });
    expect(observed).toEqual([9]);
    expect(error).toHaveBeenCalledTimes(1);
  } finally {
    error.mockRestore();
    transport.close();
    restoreWebSocket();
  }
});

test("re-emitting the same compressed frame object to a single subscription decodes fresh each time", async () => {
  let listener: ((event: CustomEvent<unknown>) => void) | undefined;
  const transport: ISubscriptionTransport = {
    subscribe: <T>(_channel: string, _payload: unknown, cb: (event: CustomEvent<T>) => void) => {
      listener = cb as (event: CustomEvent<unknown>) => void;
      return Promise.resolve({ unsubscribe: async () => {} });
    },
  };
  const observed: string[] = [];
  await l2({ transport }, { c: "BTC" }, (event) => {
    if ("u" in event) {
      observed.push(event.u.l[0][0]!.s);
      event.u.l[0][0]!.s = "mutated";
    }
  });
  const sharedFrame = compressed(makeDiff("BTC", 1));
  listener!(new CustomEvent("l2", { detail: sharedFrame }));
  listener!(new CustomEvent("l2", { detail: sharedFrame }));
  expect(observed).toEqual(["1", "1"]);
});

test("fan-out gives the original event to the final remaining recipient and skips retired tail recipients", async () => {
  for (const stream of [false, true]) {
    installMockWebSocket();
    _setForceStreamDecompressForTests(stream);
    const transport = createTransport();
    const parse = JSON.parse;
    let originalDiff: L2Diff | undefined;
    const spy = spyOn(JSON, "parse").mockImplementation((text: string) => {
      const parsed = parse(text);
      if (text.startsWith('{"c":')) originalDiff = parsed;
      return parsed;
    });
    try {
      await transport.ready();
      const client = new SubscriptionClient({ transport });
      const retireMiddle = new AbortController();
      const retireLast = new AbortController();
      let first: L2Event | undefined;
      let middle: L2Event | undefined;
      let retiredCalls = 0;

      await client.l2({ c: "BTC" }, (event) => {
        first = event;
        if ("u" in event) event.u.l[0][0]!.s = "changed";
        retireMiddle.abort();
        retireLast.abort();
      });
      await client.l2({ c: "BTC" }, () => retiredCalls++, { signal: retireMiddle.signal });
      await client.l2({ c: "BTC" }, (event) => {
        middle = event;
      });
      await client.l2({ c: "BTC" }, () => retiredCalls++, { signal: retireLast.signal });

      lastMockWebSocket().serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 7)) });
      await waitUntil(() => first !== undefined && middle !== undefined);

      expect(first).toBeDefined();
      expect(middle).toBeDefined();
      expect(originalDiff).toBeDefined();
      if (!first || !("u" in first) || !middle || !("u" in middle)) {
        throw new Error("Expected diff events");
      }
      expect(first.u).not.toBe(originalDiff!);
      expect(middle.u).toBe(originalDiff!);
      expect(middle.u.l[0][0]!.s).toBe("7");
      expect(retiredCalls).toBe(0);
    } finally {
      spy.mockRestore();
      transport.close();
      _setForceStreamDecompressForTests(false);
      restoreWebSocket();
    }
  }
});

test("sole recipient retiring mid-async-inflate suppresses delivery", async () => {
  _setForceStreamDecompressForTests(true);
  const RealDS = globalThis.DecompressionStream;
  let releaseRead!: () => void;
  globalThis.DecompressionStream = class {
    readable: ReadableStream<Uint8Array>;
    writable: WritableStream<BufferSource>;
    constructor() {
      this.writable = new WritableStream({ write() {}, close() {} });
      let done = false;
      this.readable = new ReadableStream({
        async pull(controller) {
          if (done) {
            controller.close();
            return;
          }
          done = true;
          await new Promise<void>((r) => {
            releaseRead = r;
          });
          controller.enqueue(new TextEncoder().encode(JSON.stringify(makeDiff("BTC", 42))));
        },
      });
    }
  } as unknown as typeof DecompressionStream;

  let onFrame: ((event: CustomEvent<unknown>) => void) | undefined;
  const transport: ISubscriptionTransport = {
    subscribe: <T>(_channel: string, _payload: unknown, cb: (event: CustomEvent<T>) => void) => {
      onFrame = cb as (event: CustomEvent<unknown>) => void;
      return Promise.resolve({ unsubscribe: async () => {} });
    },
  };
  try {
    const received: L2Event[] = [];
    const sub = await l2({ transport }, { c: "BTC" }, (event) => received.push(event));
    onFrame!(new CustomEvent("l2", { detail: { c: "AAAA" } }));
    // Let microtask start drain() and enter await read().
    await waitUntil(() => releaseRead !== undefined);
    await sub.unsubscribe();
    releaseRead();
    await flush();
    expect(received).toEqual([]);
  } finally {
    _setForceStreamDecompressForTests(false);
    globalThis.DecompressionStream = RealDS;
  }
});

test("queued frames respect unsubscribe, cancellation and late joining", async () => {
  installMockWebSocket();
  _setForceStreamDecompressForTests(true);
  const transport = createTransport();
  try {
    await transport.ready();
    const client = new SubscriptionClient({ transport });
    const abort = new AbortController();
    const stopped: number[] = [];
    const cancelled: number[] = [];
    const current: number[] = [];
    const joined: number[] = [];
    const sub = await client.l2({ c: "BTC" }, (event) => {
      if ("u" in event) stopped.push(event.u.t);
    });
    await client.l2(
      { c: "BTC" },
      (event) => {
        if ("u" in event) cancelled.push(event.u.t);
      },
      { signal: abort.signal },
    );
    await client.l2({ c: "BTC" }, (event) => {
      if ("u" in event) current.push(event.u.t);
    });
    const socket = lastMockWebSocket();
    socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 1)) });
    const removed = sub.unsubscribe();
    abort.abort();
    await client.l2({ c: "BTC" }, (event) => {
      if ("u" in event) joined.push(event.u.t);
    });
    await removed;
    await waitUntil(() => current.length >= 1);

    expect(stopped).toEqual([]);
    expect(cancelled).toEqual([]);
    expect(current).toEqual([1]);
    expect(joined).toEqual([]);

    socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 2)) });
    await waitUntil(() => current.length >= 2 && joined.length >= 1);
    expect(current).toEqual([1, 2]);
    expect(joined).toEqual([2]);
  } finally {
    transport.close();
    _setForceStreamDecompressForTests(false);
    restoreWebSocket();
  }
});

test("reconnects retain local leases and separate transports keep separate decoders", async () => {
  installMockWebSocket();
  const first = createTransport();
  let second: WebSocketTransport | undefined;
  try {
    await first.ready();
    const firstSocket = lastMockWebSocket();
    const firstClient = new SubscriptionClient({ transport: first });
    const a: number[] = [];
    const b: number[] = [];
    const c: number[] = [];
    await firstClient.l2({ c: "BTC" }, (x) => {
      if ("u" in x) a.push(x.u.t);
    });
    await firstClient.l2({ c: "BTC" }, (x) => {
      if ("u" in x) b.push(x.u.t);
    });
    second = createTransport();
    await second.ready();
    const secondSocket = lastMockWebSocket();
    await new SubscriptionClient({ transport: second }).l2({ c: "BTC" }, (x) => {
      if ("u" in x) c.push(x.u.t);
    });

    firstSocket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 1)) });
    secondSocket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 2)) });
    expect(a).toEqual([1]);
    expect(b).toEqual([1]);
    expect(c).toEqual([2]);

    first.socket.reconnect();
    await first.ready();
    await flush();
    lastMockWebSocket().serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 3)) });
    expect(a).toEqual([1, 3]);
    expect(b).toEqual([1, 3]);
    expect(c).toEqual([2]);
  } finally {
    first.close();
    second?.close();
    restoreWebSocket();
  }
});

test("terminal failures retire queued callbacks and notify each lease once", async () => {
  installMockWebSocket();
  _setForceStreamDecompressForTests(true);
  const transport = createTransport();
  try {
    await transport.ready();
    const client = new SubscriptionClient({ transport });
    let deliveries = 0;
    let errors = 0;
    const handles = [];
    for (let i = 0; i < 2; i++) {
      handles.push(
        await client.l2(
          { c: "BTC" },
          () => {
            deliveries++;
          },
          {
            onError: () => {
              errors++;
            },
          },
        ),
      );
    }
    lastMockWebSocket().serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 1)) });
    transport.close();
    await waitUntil(() => errors >= 2);
    await flush();
    expect(deliveries).toBe(0);
    expect(errors).toBe(2);
    for (const handle of handles) expect(handle.failureSignal.aborted).toBe(true);
  } finally {
    transport.close();
    _setForceStreamDecompressForTests(false);
    restoreWebSocket();
  }
});

for (const stream of [false, true]) {
  test(`mixed function/client subscriptions share decoding and retain independent leases (${stream ? "stream" : "native"})`, async () => {
    installMockWebSocket();
    _setForceStreamDecompressForTests(stream);
    const transport = createTransport();
    const parse = JSON.parse;
    let decodes = 0;
    const spy = spyOn(JSON, "parse").mockImplementation((text: string) => {
      if (text.startsWith('{"c":')) decodes++;
      return parse(text);
    });
    try {
      await transport.ready();
      const client = new SubscriptionClient({ transport });
      const secondClient = new SubscriptionClient({ transport });
      const raw: number[] = [];
      const tracked: number[] = [];
      const other: number[] = [];
      const rawHandle = await l2({ transport }, { c: "BTC" }, (event) => {
        if ("u" in event) {
          raw.push(event.u.t);
          event.u.l[0][0]!.s = "changed";
        }
      });
      await client.l2({ c: "BTC" }, (event) => {
        if ("u" in event) tracked.push(event.u.t);
      });
      await secondClient.l2({ c: "BTC" }, (event) => {
        if ("u" in event) other.push(event.u.t);
      });
      const socket = lastMockWebSocket();
      socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 1)) });
      await waitUntil(() => raw.length >= 1 && tracked.length >= 1 && other.length >= 1);
      expect(decodes).toBe(1);
      expect(raw).toEqual([1]);
      expect(tracked).toEqual([1]);
      expect(other).toEqual([1]);

      await client.unsubscribeAll();
      socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 2)) });
      await waitUntil(() => raw.length >= 2);
      expect(decodes).toBe(2);
      expect(raw).toEqual([1, 2]);
      expect(tracked).toEqual([1]);
      expect(other).toEqual([1]);
      await rawHandle.unsubscribe();
      socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 3)) });
      await flush();
      expect(decodes).toBe(2);
    } finally {
      spy.mockRestore();
      transport.close();
      _setForceStreamDecompressForTests(false);
      restoreWebSocket();
    }
  });
}

for (const retirement of ["unsubscribe", "abort", "failure", "unsubscribeAll"] as const) {
  test(`queued stream frames skip decoding after ${retirement}`, async () => {
    installMockWebSocket();
    _setForceStreamDecompressForTests(true);
    const transport = createTransport();
    const parse = JSON.parse;
    let decodes = 0;
    let deliveries = 0;
    const spy = spyOn(JSON, "parse").mockImplementation((text: string) => {
      if (text.startsWith('{"c":')) decodes++;
      return parse(text);
    });
    const error = spyOn(console, "error").mockImplementation(() => {});
    try {
      await transport.ready();
      const client = new SubscriptionClient({ transport });
      const abort = new AbortController();
      const handle = await client.l2({ c: "BTC" }, () => deliveries++, { signal: abort.signal });
      const socket = lastMockWebSocket();
      for (let seq = 0; seq < 20; seq++) {
        socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", seq)) });
      }
      socket.serverSend({ channel: "l2", data: { c: "invalid" } });
      let stopped: Promise<void> | undefined;
      if (retirement === "unsubscribe") stopped = handle.unsubscribe();
      else if (retirement === "abort") abort.abort();
      else if (retirement === "failure") transport.close();
      else stopped = client.unsubscribeAll();
      await stopped;
      await flush();
      expect(decodes).toBe(0);
      expect(deliveries).toBe(0);
      expect(error.mock.calls.length).toBe(0);
      if (retirement !== "failure") {
        const current: number[] = [];
        await client.l2({ c: "BTC" }, (event) => {
          if ("u" in event) current.push(event.u.t);
        });
        socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 21)) });
        await waitUntil(() => current.length >= 1);
        expect(decodes).toBe(1);
        expect(current).toEqual([21]);
        expect(deliveries).toBe(0);
      }
    } finally {
      spy.mockRestore();
      error.mockRestore();
      transport.close();
      _setForceStreamDecompressForTests(false);
      restoreWebSocket();
    }
  });
}

test("stream FIFO compacts cleanly across >64 queued frames while preserving arrival order", async () => {
  installMockWebSocket();
  _setForceStreamDecompressForTests(true);
  const transport = createTransport();
  try {
    await transport.ready();
    const client = new SubscriptionClient({ transport });
    const observed: number[] = [];
    await client.l2({ c: "BTC" }, (event) => {
      if ("u" in event) observed.push(event.u.t);
    });
    const socket = lastMockWebSocket();
    const total = 75;
    for (let i = 0; i < total; i++) {
      socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", i)) });
    }
    const deadline = performance.now() + 5_000;
    while (observed.length < total && performance.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    expect(observed).toEqual(Array.from({ length: total }, (_, i) => i));
  } finally {
    transport.close();
    _setForceStreamDecompressForTests(false);
    restoreWebSocket();
  }
});

test("queued multi-recipient frame skips decoding when all captured leases retire while a late lease remains", async () => {
  installMockWebSocket();
  _setForceStreamDecompressForTests(true);
  const transport = createTransport();
  const parse = JSON.parse;
  let decodes = 0;
  const spy = spyOn(JSON, "parse").mockImplementation((text: string) => {
    if (text.startsWith('{"c":')) decodes++;
    return parse(text);
  });
  try {
    await transport.ready();
    const client = new SubscriptionClient({ transport });
    const abort1 = new AbortController();
    const abort2 = new AbortController();
    const retired: number[] = [];
    const late: number[] = [];
    await client.l2(
      { c: "BTC" },
      (event) => {
        if ("u" in event) retired.push(event.u.t);
      },
      { signal: abort1.signal },
    );
    await client.l2(
      { c: "BTC" },
      (event) => {
        if ("u" in event) retired.push(event.u.t);
      },
      { signal: abort2.signal },
    );

    const socket = lastMockWebSocket();
    socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 1)) });
    const lateSub = client.l2({ c: "BTC" }, (event) => {
      if ("u" in event) late.push(event.u.t);
    });
    abort1.abort();
    abort2.abort();
    await lateSub;
    await flush();

    expect(decodes).toBe(0);
    expect(retired).toEqual([]);
    expect(late).toEqual([]);

    socket.serverSend({ channel: "l2", data: compressed(makeDiff("BTC", 2)) });
    await waitUntil(() => late.length >= 1);
    expect(decodes).toBe(1);
    expect(late).toEqual([2]);
  } finally {
    spy.mockRestore();
    transport.close();
    _setForceStreamDecompressForTests(false);
    restoreWebSocket();
  }
});

test("unsubscribeAll retires pending l2 feeds, layered trackers forward retirement, and error/abort paths clean up", async () => {
  // 1. Stale epoch retirement on unsubscribeAll
  const pending = Promise.withResolvers<ISubscription>();
  let onFrame: ((event: CustomEvent<unknown>) => void) | undefined;
  let unsubscriptions = 0;
  let deliveries = 0;
  const staleTransport: ISubscriptionTransport = {
    subscribe: <T>(_channel: string, _payload: unknown, listener: (event: CustomEvent<T>) => void) => {
      onFrame = listener as (event: CustomEvent<unknown>) => void;
      return pending.promise;
    },
  };
  const client = new SubscriptionClient({ transport: staleTransport });
  const handle = client.l2({ c: "BTC" }, () => deliveries++);
  await client.unsubscribeAll();
  pending.resolve({
    unsubscribe: async () => {
      unsubscriptions++;
    },
  });
  await handle;
  onFrame!(new CustomEvent("l2", { detail: compressed(makeDiff("BTC", 1)) }));
  await flush();
  expect(unsubscriptions).toBe(1);
  expect(deliveries).toBe(0);

  // 2. Layered SDK SubscriptionTracker forwards method retirement
  const callbacks = new Set<(event: CustomEvent<unknown>) => void>();
  const layeredTransport: ISubscriptionTransport = {
    subscribe: <T>(_channel: string, _payload: unknown, listener: (event: CustomEvent<T>) => void) => {
      callbacks.add(listener as (event: CustomEvent<unknown>) => void);
      return Promise.resolve({ unsubscribe: async () => {} });
    },
  };
  const inner = trackerFor(layeredTransport);
  const outer = new SubscriptionTracker(inner);
  const observed: string[] = [];
  await l2({ transport: layeredTransport }, { c: "BTC" }, () => observed.push("raw"));
  await new SubscriptionClient({ transport: outer }).l2({ c: "BTC" }, () => observed.push("client"));
  await inner.unsubscribeAll();
  for (const callback of callbacks) callback(new CustomEvent("l2", { detail: compressed(makeDiff("BTC", 1)) }));
  expect(observed).toEqual(["raw"]);

  // 3. Pre-aborted signal, pre-aborted failureSignal, async rejection, and sync throw
  const preAborted = new AbortController();
  preAborted.abort();
  const abortingTransport: ISubscriptionTransport = {
    subscribe: () => Promise.reject(new Error("aborted")),
  };
  await expect(
    l2({ transport: abortingTransport }, { c: "BTC" }, () => {}, { signal: preAborted.signal }),
  ).rejects.toThrow("aborted");

  const failedController = new AbortController();
  failedController.abort(new Error("already failed"));
  let failedDeliveries = 0;
  let failedListener: ((event: CustomEvent<unknown>) => void) | undefined;
  const failedSignalTransport: ISubscriptionTransport = {
    subscribe: <T>(_channel: string, _payload: unknown, cb: (event: CustomEvent<T>) => void) => {
      failedListener = cb as (event: CustomEvent<unknown>) => void;
      return Promise.resolve({ failureSignal: failedController.signal, unsubscribe: async () => {} });
    },
  };
  await l2({ transport: failedSignalTransport }, { c: "BTC" }, () => failedDeliveries++);
  failedListener!(new CustomEvent("l2", { detail: compressed(makeDiff("BTC", 1)) }));
  expect(failedDeliveries).toBe(0);

  const rejectingTransport: ISubscriptionTransport = {
    subscribe: () => Promise.reject(new Error("async l2 failure")),
  };
  await expect(l2({ transport: rejectingTransport }, { c: "BTC" }, () => {})).rejects.toThrow("async l2 failure");

  const throwingTransport: ISubscriptionTransport = {
    subscribe: () => {
      throw new Error("sync l2 failure");
    },
  };
  expect(() => l2({ transport: throwingTransport }, { c: "BTC" }, () => {})).toThrow("sync l2 failure");
});
