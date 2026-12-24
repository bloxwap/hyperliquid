import { expect, test } from "bun:test";
import {
  FreshInfoTransport,
  HyperCoreNodeTransport,
  NodeBookFeed,
  RegionalBookRelay,
  regionalBooks,
  EventRace,
  GossipPriorityMonitor,
  type CoreBook,
} from "@bloxwap/hyperliquid/core";
import { type IRequestTransport, TransportError } from "@bloxwap/hyperliquid/transport";
import { Samples } from "../../src/core/metrics.ts";
function mock(fn: (type: string, signal?: AbortSignal) => unknown): IRequestTransport<"info"> {
  return {
    isTestnet: false,
    async request<T>(_endpoint: "info", payload: unknown, signal?: AbortSignal): Promise<T> {
      return (await fn((payload as { type: string }).type, signal)) as T;
    },
  };
}
const book = (time: number, sz = "1") => ({
  coin: "BTC",
  time,
  levels: [[{ px: "101", sz, n: 2 }], [{ px: "102", sz: "0.001", n: 1 }]] as [
    { px: string; sz: string; n: number }[],
    { px: string; sz: string; n: number }[],
  ],
});
const query = { type: "l2Book", coin: "BTC" };
test("racing compares exchange time, per-market age and monotonic watermarks", async () => {
  let time = 995;
  const transport = new FreshInfoTransport(
    [
      { name: "older", transport: mock(() => book(900)) },
      { name: "newer", transport: mock(() => book(time)) },
    ],
    { runtime: { now: () => 1000 }, hedgeDelayMs: 0, selectionWindowMs: 30, maxAgeMs: 200 },
  );
  expect(await transport.request("info", query)).toEqual(book(995));
  expect(transport.stats().find((s) => s.source === "newer")?.ageMs.p50).toBe(5);
  time = 990;
  await expect(transport.request("info", query)).rejects.toThrow("timestamp");
  expect(transport.stats().every((s) => s.stale > 0)).toBe(true);
  expect(await transport.request("info", { type: "meta" })).toEqual(book(900));
  expect(transport.stats()).toHaveLength(4);
});
test("stale or incapable providers fail over, mixed networks fail closed", async () => {
  const transport = new FreshInfoTransport(
    [
      { name: "old", transport: mock(() => book(850)) },
      {
        name: "filtered",
        infoTypes: ["meta"],
        transport: mock(() => {
          throw new Error("wrong endpoint");
        }),
      },
      { name: "fresh", transport: mock(() => book(995)) },
    ],
    { maxAgeMs: 20, runtime: { now: () => 1000 } },
  );
  expect(await transport.request("info", query)).toEqual(book(995));
  expect(transport.stats()[0].stale).toBe(1);
  expect(
    () =>
      new FreshInfoTransport([
        { name: "a", transport: mock(() => 0) },
        { name: "b", transport: { ...mock(() => 0), isTestnet: true } },
      ]),
  ).toThrow();
  expect(() => new FreshInfoTransport([])).toThrow();
});
test("bounded sampling can promote a faster source, aborted and hung requests release their arms", async () => {
  let sampled = 0;
  const transport = new FreshInfoTransport(
    [
      { name: "first", transport: mock(() => book(900)) },
      {
        name: "sample",
        transport: mock(() => {
          sampled++;
          return book(990);
        }),
      },
    ],
    { probeEvery: 1, runtime: { now: () => 1000 } },
  );
  await transport.request("info", query);
  expect(sampled).toBe(1);
  expect(await transport.request("info", query)).toEqual(book(990));
  expect(transport.stats()[1].wins).toBe(1);
  let canceled = 0;
  const hung = new FreshInfoTransport(
    [
      {
        name: "hung",
        transport: mock((_, signal) => new Promise(() => signal?.addEventListener("abort", () => canceled++))),
      },
    ],
    { timeoutMs: 10 },
  );
  const controller = new AbortController();
  const pending = hung.request("info", query, controller.signal);
  controller.abort(new Error("stop"));
  await expect(pending).rejects.toThrow("stop");
  await expect(hung.request("info", query)).rejects.toThrow("timed out");
  expect(canceled).toBe(2);
});
test("healthy node serves local info and reconstructed books, gaps invalidate and stale state falls back", async () => {
  const requests: string[] = [];
  let now = 1000;
  const books = new NodeBookFeed();
  const node = new HyperCoreNodeTransport({
    books,
    node: mock((type) => {
      requests.push(type);
      return type === "exchangeStatus" ? { time: 990 } : "node";
    }),
    fallback: mock(() => "upstream"),
    maxAgeMs: 100,
    runtime: { now: () => now },
  });
  expect(await node.request("info", { type: "openOrders" })).toBe("node");
  expect(requests).toEqual(["exchangeStatus", "openOrders"]);
  expect(await node.request("info", { type: "userFills" })).toBe("upstream");
  books.ingest({ ...book(980), height: 3 });
  expect(await node.request("info", query)).toEqual(book(980));
  expect(await node.request("info", { ...query, nSigFigs: 3 })).toBe("upstream");
  expect(() => books.ingest({ ...book(990), height: 6 })).toThrow("discontinuous");
  expect(books.book("BTC")).toBeUndefined();
  expect(await node.request("info", query)).toBe("upstream");
  now = 1200;
  expect(await node.request("info", { type: "openOrders" })).toBe("upstream");
  await expect(node.request("info", { type: "fileSnapshot" })).rejects.toThrow();
  await expect(new HyperCoreNodeTransport().request("info", query)).rejects.toThrow("Unsupported");
});
test("node streams accept fragmented NDJSON and clear exhausted replicas", async () => {
  const heights: number[] = [];
  const feed = new NodeBookFeed((frame) => heights.push(frame.height));
  const lines = [1, 2].map((height) => `${JSON.stringify({ ...book(100 + height), height })}\n`).join("");
  await feed.consume(
    (async function* () {
      yield lines.slice(0, 22);
      yield lines.slice(22);
    })(),
  );
  expect(heights).toEqual([1, 2]);
  expect(feed.book("BTC")).toBeUndefined();
  await expect(
    feed.consume(
      (async function* () {
        yield "partial";
      })(),
    ),
  ).rejects.toThrow("Truncated");
});
test("regional cold requests share the first fresh snapshot and remain subscribed", async () => {
  const relay = new RegionalBookRelay(["BTC"]);
  const first = relay.respondWhenReady("BTC");
  const second = relay.respondWhenReady("BTC");
  expect(relay.publish(book(Date.now() - 5000))).toBe(false);
  const base = book(Date.now());
  const update = book(base.time + 1, "2");
  relay.publish(base);
  const responses = await Promise.all([first, second, relay.respondWhenReady("BTC")]);
  relay.publish(update);
  relay.close();
  for (const response of responses) {
    expect(await Array.fromAsync(regionalBooks("BTC", response))).toEqual([base, update]);
  }
});

test("regional cold requests are bounded and release on timeout, cancellation or close", async () => {
  const relay = new RegionalBookRelay(["BTC"]);
  await expect(relay.respondWhenReady("BTC", { timeoutMs: -1 })).rejects.toThrow("timeout");
  expect((await relay.respondWhenReady("ETH")).status).toBe(404);
  expect((await relay.respondWhenReady("BTC", { timeoutMs: 1 })).status).toBe(503);
  const controller = new AbortController();
  const pending = relay.respondWhenReady("BTC", { signal: controller.signal });
  controller.abort();
  expect((await pending).status).toBe(503);
  expect((await relay.respondWhenReady("BTC", { signal: controller.signal })).status).toBe(503);
  const waiting = Array.from({ length: 256 }, () => relay.respondWhenReady("BTC"));
  expect((await relay.respondWhenReady("BTC")).status).toBe(503);
  relay.close();
  expect((await Promise.all(waiting)).every((r) => r.status === 503)).toBe(true);
});

test("regional binary stream supports partial chunks, changed sizes, depth changes and independent late subscribers", async () => {
  const relay = new RegionalBookRelay(["BTC"]);
  expect(relay.respond("ETH").status).toBe(404);
  expect(relay.respond("BTC").status).toBe(503);
  const time = Date.now();
  const first = book(time);
  expect(relay.publish(first)).toBe(true);
  const response = relay.respond("BTC");
  const second: CoreBook = { coin: "BTC", time: time + 1, levels: [[{ px: "101.00", sz: "0.12000001" }], []] };
  expect(relay.publish(second)).toBe(true);
  const late = relay.respond("BTC");
  expect(relay.publish(first)).toBe(false);
  const third = book(time + 2, "2");
  relay.publish(third);
  relay.close();
  const bytes = new Uint8Array(await response.arrayBuffer());
  const stream = new ReadableStream<Uint8Array>({
    start(c) {
      for (let i = 0; i < bytes.length; i += 3) c.enqueue(bytes.slice(i, i + 3));
      c.close();
    },
  });
  const frames = regionalBooks("BTC", new Response(stream, { headers: response.headers }));
  expect(await Array.fromAsync(frames)).toEqual([first, second, third]);
  expect(await Array.fromAsync(regionalBooks("BTC", late))).toEqual([second, third]);
  const truncated = new Response(bytes.slice(0, -1), { headers: response.headers });
  await expect(Array.fromAsync(regionalBooks("BTC", truncated))).rejects.toThrow("Truncated");
});
test("identical event timing and read-only auction monitoring", async () => {
  let now = 5;
  const race = new EventRace({ monotonicNow: () => now, now: () => now + 100 });
  race.record("A", "event1", 100);
  now = 17;
  race.record("A", "event1", 100);
  race.record("B", "event1", 100);
  expect(race.stats()[0].wins).toBe(1);
  expect(race.stats()[1].behindFirstMs.p50).toBe(12);
  let winners: (string | null)[] = [null];
  const monitor = new GossipPriorityMonitor(
    mock((type) => {
      expect(type).toBe("gossipPriorityAuctionStatus");
      return [winners, [{ startTimeSeconds: 1, durationSeconds: 180, currentGas: "12" }]];
    }),
    "192.0.2.1",
  );
  await monitor.refresh();
  monitor.record(1500, 1550);
  winners = ["192.0.2.1"];
  await monitor.refresh();
  monitor.record(1700, 1730);
  monitor.record(300000, 300001);
  expect(monitor.stats().windows[1].medianSavingsMs).toBe(20);
  expect(monitor.stats().windows[1].ageMs.count).toBe(1);
});

test("bounded regional consumers, disconnect cleanup, and server unavailability", async () => {
  const relay = new RegionalBookRelay(["BTC"]);
  await expect(regionalBooks("BTC", relay.respond("BTC")).next()).rejects.toThrow("503");
  const start = Date.now();
  relay.publish(book(start));
  const reader = regionalBooks("BTC", relay.respond("BTC"));
  expect((await reader.next()).value?.time).toBe(start);
  await reader.return(undefined);
  const stalled = relay.respond("BTC");
  for (let i = 1; i <= 40; i++) relay.publish(book(start + i));
  await expect(stalled.arrayBuffer()).rejects.toThrow();
  relay.close();
});

test("reject invalid options and expire state during provider selection", async () => {
  const local = mock((type) => (type === "exchangeStatus" ? { time: 1000 } : { time: 200 }));
  expect(() => new HyperCoreNodeTransport({ node: local, isTestnet: true })).toThrow();
  const node = new HyperCoreNodeTransport({ node: local, maxAgeMs: 50, runtime: { now: () => 1010 } });
  await expect(node.request("info", { type: "clearinghouseState" })).rejects.toThrow("expired");
  const providers = [
    { name: "A", transport: local },
    { name: "B", transport: mock(() => new Promise(() => {})) },
  ];
  expect(() => new FreshInfoTransport(providers, { probeEvery: -1 })).toThrow();
  let now = 1000;
  const delayed = new FreshInfoTransport(providers, {
    hedgeDelayMs: 0,
    selectionWindowMs: 15,
    runtime: { now: () => now },
    maxAgeMs: 20,
  });
  const pending = delayed.request("info", { type: "exchangeStatus" });
  await Promise.resolve();
  await Promise.resolve();
  now = 2000;
  await expect(pending).rejects.toThrow("expired");
});

test("a delayed hedge releases the hung primary as soon as a fresh backup wins", async () => {
  let aborted = false;
  const transport = new FreshInfoTransport(
    [
      {
        name: "slow",
        transport: mock(
          (_, signal) =>
            new Promise(() =>
              signal?.addEventListener("abort", () => {
                aborted = true;
              }),
            ),
        ),
      },
      { name: "backup", transport: mock(() => book(Date.now())) },
    ],
    { hedgeDelayMs: 2, timeoutMs: 500 },
  );
  const response = await transport.request<CoreBook>("info", query);
  expect(response.coin).toBe("BTC");
  expect(aborted).toBe(true);
});

test("regionalBooks rejects truncated, sparse, and NaN-timestamp binary frames with TransportError", async () => {
  const wrapFrame = (payload: Uint8Array): Response => {
    const out = new Uint8Array(2 + payload.length);
    new DataView(out.buffer).setUint16(0, payload.length);
    out.set(payload, 2);
    return new Response(out, { headers: { "content-type": "application/vnd.hypercore.book-v1" } });
  };

  // Truncated 20-byte frame (18-byte header + 1-byte slot + 1 trailing byte < 4 bytes for u32 n)
  const truncated = new Uint8Array(20);
  const v1 = new DataView(truncated.buffer);
  v1.setFloat64(0, 0);
  v1.setFloat64(8, 1000);
  truncated[16] = 1;
  truncated[17] = 0;
  truncated[18] = 0;
  await expect(Array.fromAsync(regionalBooks("BTC", wrapFrame(truncated)))).rejects.toThrow(TransportError);

  // Sparse 18-byte frame (declares bids size = 1 with 0 level entries)
  const sparse = new Uint8Array(18);
  const v2 = new DataView(sparse.buffer);
  v2.setFloat64(0, 0);
  v2.setFloat64(8, 1000);
  sparse[16] = 1;
  sparse[17] = 0;
  await expect(Array.fromAsync(regionalBooks("BTC", wrapFrame(sparse)))).rejects.toThrow(TransportError);

  // NaN-timestamp frame
  const nanTime = new Uint8Array(18);
  const v3 = new DataView(nanTime.buffer);
  v3.setFloat64(0, 0);
  v3.setFloat64(8, Number.NaN);
  await expect(Array.fromAsync(regionalBooks("BTC", wrapFrame(nanTime)))).rejects.toThrow(TransportError);
});

test("NodeBookFeed rejects null and malformed NDJSON frames with TransportError", async () => {
  const malformed = [
    "null\n",
    '{"height":1,"coin":"BTC","time":1000}\n',
    '{"height":1,"coin":"BTC","time":1000,"levels":[null,[]]}\n',
    '{"height":1,"coin":"BTC","time":1000,"levels":[[null],[]]}\n',
  ];
  for (const line of malformed) {
    const feed = new NodeBookFeed();
    await expect(
      feed.consume(
        (async function* () {
          yield line;
        })(),
      ),
    ).rejects.toThrow(TransportError);
  }
});

test("FreshInfoTransport tolerates non-string user/coin/dex fields and Samples ignores non-finite values", async () => {
  const transport = new FreshInfoTransport([{ name: "p1", transport: mock(() => ({ time: 1000 })) }], {
    runtime: { now: () => 1000 },
  });
  expect(await transport.request("info", { type: "clearinghouseState", user: 12345 })).toEqual({ time: 1000 });
  const cyclicDex: Record<string, unknown> = {};
  cyclicDex.self = cyclicDex;
  expect(await transport.request("info", { type: "meta", coin: 1n, dex: cyclicDex })).toEqual({ time: 1000 });

  const samples = new Samples();
  samples.add(10);
  samples.add(Number.NaN);
  samples.add(Number.POSITIVE_INFINITY);
  samples.add(Number.NEGATIVE_INFINITY);
  samples.add(5);
  samples.add(20);
  expect(samples.summary()).toEqual({ count: 3, p50: 10, p95: 20, p99: 20 });
});
