import { expect, test } from "bun:test";
import { deflateRawSync } from "node:zlib";
import {
  CoreReader,
  MultiWebSocketTransport,
  SubscriptionClient,
  applyL2Diff,
  type ISubscriptionTransport,
  type IRequestTransport,
  TransportError,
} from "@bloxwap/hyperliquid";
import { project } from "../../src/core/book.ts";
import { drain, FakeRuntime } from "../_fakeRuntime.ts";

async function waitUntil(condition: () => boolean, timeoutMs = 2_000): Promise<void> {
  const deadline = performance.now() + timeoutMs;
  while (!condition() && performance.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 1));
  }
}

class Socket implements ISubscriptionTransport {
  events = new EventTarget();
  slots = new Map<string, Set<(event: CustomEvent<unknown>) => void>>();
  async subscribe<T>(channel: string, _payload: unknown, callback: (event: CustomEvent<T>) => void) {
    const listener = callback as (event: CustomEvent<unknown>) => void;
    const slots = this.slots.get(channel) ?? new Set();
    this.slots.set(channel, slots);
    slots.add(listener);
    return {
      unsubscribe: async () => {
        slots.delete(listener);
      },
    };
  }
  send(channel: string, detail: unknown) {
    for (const fn of this.slots.get(channel) ?? []) fn(new CustomEvent(channel, { detail }));
  }
  get count() {
    return [...this.slots.values()].reduce((n, s) => n + s.size, 0);
  }
}
const zip = (data: unknown) => deflateRawSync(JSON.stringify(data)).toString("base64");
const level = (px: string, sz = "2") => ({ px, sz, n: 1 });
const book = (time: number, px = "100") => ({
  coin: "BTC",
  time,
  levels: [[level(px), level("99"), level("98")], [level("102")]] as [
    ReturnType<typeof level>[],
    ReturnType<typeof level>[],
  ],
});
const diff = (t: number) => ({
  c: "BTC",
  t,
  r: [[0, 2], []] as [number[], number[]],
  l: [
    [
      { p: "99.0", s: "1.2" },
      { p: "100.01", s: "2.2" },
    ],
    [],
  ] as [{ p: string; s: string }[], { p: string; s: string }[]],
});
const user = "0x1111111111111111111111111111111111111111";
const info = (request: (payload: unknown, signal?: AbortSignal) => unknown): IRequestTransport<"info"> => ({
  isTestnet: false,
  async request<T>(_endpoint: "info", payload: unknown, signal?: AbortSignal) {
    return (await request(payload, signal)) as T;
  },
});

test("positional removals, exact decimal price replacement, missing counts, corruption checks", () => {
  const base = book(100);
  const next = applyL2Diff(base, diff(200));
  expect(next.levels[0]).toEqual([
    { px: "100.01", sz: "2.2" },
    { px: "99.0", sz: "1.2" },
  ]);
  expect(next.levels[1][0].n).toBe(1);
  expect(base.levels[0]).toHaveLength(3);
  expect(() => applyL2Diff(base, diff(100))).toThrow();
  expect(() => applyL2Diff(base, { ...diff(200), r: [[6], []] })).toThrow();
  expect(() => applyL2Diff(base, { ...diff(200), l: [[{ p: "105", s: "2" }], []] })).toThrow();
});

test("a validated base gives the same result and errors as a caller's own book", () => {
  const own = book(100);
  const validated = applyL2Diff(own, { ...diff(150), r: [[], []], l: [[], []] });
  const { levels } = validated;
  const change = (l: [string, string][], r: number[] = []) => ({
    ...diff(200),
    r: [[], r] as [number[], number[]],
    l: [[], l.map(([p, s]) => ({ p, s }))] as ReturnType<typeof diff>["l"],
  });
  // Best, middle, last, and an equal price in another spelling, where the final entry wins.
  const added = change([
    ["103", "1"],
    ["101", "2"],
    ["102.50", "3"],
    ["102.0", "4"],
    ["102.00", "5"],
  ]);
  const next = applyL2Diff(validated, added);
  expect(next.levels[1].map(({ px, sz }) => [px, sz])).toEqual([
    ["101", "2"],
    ["102.00", "5"],
    ["102.50", "3"],
    ["103", "1"],
  ]);
  expect(next).toEqual(applyL2Diff(own, added));
  expect(next.levels[0]).not.toBe(levels[0]);
  expect(next.levels[0][1]).toBe(levels[0][1]);
  expect(Object.isFrozen(next.levels[1][0])).toBe(true);
  expect(validated.levels[1]).toHaveLength(1);
  // Neither order nor uniqueness is required of a caller's own base.
  const shuffled = { ...own, levels: [[level("98"), level("100"), level("98.0", "7")], [level("102")]] as const };
  expect(applyL2Diff(shuffled, change([])).levels[0].map(({ px, sz }) => [px, sz])).toEqual([
    ["100", "2"],
    ["98.0", "7"],
  ]);
  const deep = Array.from({ length: 20 }, (_, i): [string, string] => [`${200 + i}`, "1"]);
  for (const base of [own, validated]) {
    for (const [update, message] of [
      [change([["1e3", "1"]]), "Invalid book decimal"],
      [change([["103", "-1"]]), "Invalid book decimal"],
      [change([["103", "0"]]), "Invalid book order"],
      [change([["0", "1"]]), "Invalid book order"],
      [change([["100", "1"]]), "Crossed book"],
      [change(deep), "Unexpected depth"],
      [change([], [1]), "Missing previous level"],
      [{ ...change([]), t: 200.5 }, "Invalid book"],
    ] as const)
      expect(() => applyL2Diff(base, update)).toThrow(new Error(message));
    expect(applyL2Diff(base, change(deep, [0])).levels[1]).toHaveLength(20);
  }
});

test("reader maintains separate depth chains, merges compressed patches and retires only its own subscriptions", async () => {
  const transport = new Socket(),
    backup = new Socket();
  const other = await new SubscriptionClient({ transport }).bbo({ coin: "BTC" }, () => {});
  const reader = await CoreReader.create({
    transport,
    markets: ["BTC"],
    contexts: true,
    backups: [{ name: "other", transport: backup }],
  });
  expect(reader.book("BTC")).toBeUndefined();
  transport.send("l2", { s: book(100) });
  backup.send("l2", { s: book(101, "101") });
  transport.send("l2", { c: zip(diff(110)) });
  expect(reader.book("BTC")?.time).toBe(110);
  backup.send("l2", { u: { ...diff(120), r: [[], []], l: [[], []] } });
  expect(reader.book("BTC")?.data.levels[0][0].px).toBe("101");
  expect(reader.book("BTC")?.source).toBe("other");
  expect(Object.isFrozen(reader.book("BTC")?.data.levels[0])).toBe(true);
  transport.send("bbo", { coin: "BTC", time: 10, bbo: [null, level("102")] });
  transport.send("bbo", { coin: "BTC", time: 9, bbo: [null, null] });
  expect(reader.bbo("BTC")?.data.bbo[1]?.px).toBe("102");
  transport.send("fastAssetCtxs", zip({ BTC: { markPx: "98", midPx: "99" } }));
  transport.send("fastAssetCtxs", zip({ BTC: { midPx: null } }));
  transport.send("pac", zip([["", [{ markPx: "9", funding: "1" }, { markPx: "2" }]]]));
  transport.send("pac", zip([["", [{ funding: "2" }, {}]]]));
  transport.send("sac", zip({ "@0": { markPx: "10", midPx: "9" } }));
  transport.send("sac", zip({ "@0": { midPx: null } }));
  await waitUntil(
    () =>
      reader.midPrice("BTC") === null &&
      reader.perpContext("", 0)?.data.funding === "2" &&
      reader.spotContext("@0")?.data.midPx === null,
  );
  expect(reader.markPrice("BTC")).toBe("98");
  expect(reader.midPrice("BTC")).toBeNull();
  expect(reader.perpContext("", 0)?.data).toEqual({ markPx: "9", funding: "2" });
  expect(reader.perpContext("", 1)?.data.markPx).toBe("2");
  expect(reader.spotContext("@0")?.data).toEqual({ markPx: "10", midPx: null });
  await reader.close();
  expect(transport.count).toBe(1);
  expect(backup.count).toBe(0);
  await other.unsubscribe();
});

test("account snapshots, status changes, and bounded fill deduplication", async () => {
  const transport = new Socket();
  const reader = await CoreReader.create({ transport, users: [user], orderUpdates: true, prices: false });
  transport.send("clearinghouseState", {
    user,
    dex: "",
    clearinghouseState: { assetPositions: [{ coin: "BTC" }], time: 77 },
  });
  expect(reader.positions(user)).toHaveLength(1);
  transport.send("openOrders", { user, dex: "", orders: [{ coin: "BTC", oid: 1 }] });
  transport.send("orderUpdates", [
    { order: { coin: "BTC", oid: 1 }, status: "filled" },
    { order: { coin: "ETH", oid: 2 }, status: "open" },
  ]);
  expect(reader.openOrders(user)?.data.map((o) => o.oid)).toEqual([2]);
  const fill = { coin: "ETH", tid: 1, oid: 2, time: 78 };
  transport.send("userFills", { user, isSnapshot: true, fills: [fill] });
  transport.send("userFills", { user, fills: [fill, { ...fill, time: 79 }] });
  expect(reader.fills(user)?.data).toHaveLength(2);
  await reader.close();
  await expect(CoreReader.create({ transport, users: [], orderUpdates: true })).rejects.toThrow();
});

test("fill history replaces in place, evicts the oldest, and never changes a value already read", async () => {
  const transport = new Socket();
  const change = (detail: string) =>
    transport.events.dispatchEvent(new CustomEvent("connectionstatechange", { detail }));
  let now = 1000;
  const reader = await CoreReader.create({ transport, users: [user], prices: false, runtime: { now: () => now } });
  const fill = (tid: number, px = "1") => ({ coin: "ETH", tid, oid: 2, time: 78, px });
  const send = (fills: ReturnType<typeof fill>[], isSnapshot?: true) =>
    transport.send("userFills", { user, isSnapshot, fills });
  const ids = () => reader.fills(user)?.data.map((f) => f.tid);
  expect(reader.fills(user)).toBeUndefined();
  send(
    Array.from({ length: 2001 }, (_, i) => fill(i)),
    true,
  );
  now = 2000;
  const first = reader.fills(user)!;
  expect(first.receivedAt).toBe(1000);
  expect(Object.keys(first)).toEqual(["source", "data", "time", "receivedAt"]);
  expect(reader.fills(user)).toBe(first);
  expect([first, first.data, first.data[0]].every(Object.isFrozen)).toBe(true);
  expect([first.data.length, first.data[0].tid]).toEqual([2000, 1]);
  // Without a read in between: a replaced fill keeps its place, so it is still the next to go.
  send([fill(1, "9"), fill(2, "9")]);
  send([fill(2001)]);
  const second = reader.fills(user)!;
  expect([second.data.length, second.data[0].tid, second.data[0].px, second.data[1999].tid]).toEqual([
    2000,
    2,
    "9",
    2001,
  ]);
  expect(second.data[1]).toBe(first.data[2]);
  expect([first.data.length, first.data[0].tid, first.data[0].px, first.data[1999].tid]).toEqual([2000, 1, "1", 2000]);
  // An evicted fill is new again.
  send([fill(1)]);
  expect(ids()?.at(-1)).toBe(1);
  send([fill(5)], true);
  send([fill(6)]);
  expect(ids()).toEqual([5, 6]);
  change("reconnecting");
  expect(reader.fills(user)).toBeUndefined();
  change("connected");
  await waitUntil(() => transport.count >= 1);
  send([fill(7)]);
  expect(ids()).toEqual([7]);
  await reader.close();
  expect(reader.fills(user)).toBeUndefined();
});

test("fallback and stream compete on source time without rebasing L2 on a newer HTTP snapshot", async () => {
  const transport = new Socket();
  let requests = 0;
  const reader = await CoreReader.create({
    transport,
    markets: ["BTC"],
    runtime: { now: () => 1100 },
    info: info(() => {
      requests++;
      return book(1050, "101");
    }),
  });
  transport.send("l2", { s: book(900) });
  expect((await reader.book("BTC", { maxAgeMs: 100 })).source).toBe("info");
  expect((await reader.book("BTC", { afterTime: 900 })).time).toBe(1050);
  expect(requests).toBe(1);
  transport.send("l2", { u: diff(1000) });
  expect(reader.book("BTC")?.time).toBe(1050);
  const waiting = reader.book("BTC", { afterTime: 1050 });
  transport.send("l2", { u: { ...diff(1100), l: [[], []], r: [[], []] } });
  expect((await waiting).data.levels[0][0].px).toBe("100.01");
  await expect(reader.book("BTC", { afterTime: 1100, timeoutMs: 10 })).rejects.toThrow("deadline");
  const aborted = new AbortController();
  const pending = reader.book("BTC", { afterTime: 1100, signal: aborted.signal });
  aborted.abort(new Error("abort test"));
  await expect(pending).rejects.toThrow("abort test");
  const closed = reader.book("BTC", { afterTime: 1100 });
  await reader.close();
  await expect(closed).rejects.toBeInstanceOf(TransportError);
});

test("when a stream update is due before the request RTT, defer and cancel the hedge", async () => {
  const clock = new FakeRuntime();
  let reads = 0;
  const transport = new Socket();
  const reader = await CoreReader.create({
    transport,
    markets: ["BTC"],
    runtime: clock,
    info: info(() => {
      reads++;
    }),
  });
  transport.send("l2", { s: book(100) });
  clock.advance(500);
  transport.send("l2", { u: diff(600) });
  clock.advance(460);
  const waiting = reader.book("BTC", { afterTime: 600 });
  clock.advance(40);
  transport.send("l2", { u: { ...diff(1100), l: [[], []], r: [[], []] } });
  expect((await waiting).time).toBe(1100);
  clock.advance(60);
  expect(reads).toBe(0);
  expect(clock.pendingTimers).toBe(0);
  await reader.close();
});

test("invalid diff and reconnect invalidate state, next lease starts from its own snapshot", async () => {
  const transport = new Socket();
  const errors: unknown[] = [];
  let resume = () => {};
  const reader = await CoreReader.create({
    transport,
    markets: ["BTC"],
    onError: (e) => errors.push(e),
    runtime: {
      setTimeout(fn) {
        resume = fn;
        return 0;
      },
    },
  });
  const initialCount = transport.count;
  transport.send("l2", { s: book(100) });
  transport.send("l2", { u: { ...diff(200), r: [[100], []] } });
  expect(errors).toHaveLength(1);
  expect(reader.book("BTC")).toBeUndefined();
  await waitUntil(() => transport.count === 0);
  resume();
  await waitUntil(() => transport.count === initialCount);
  transport.send("l2", { s: book(300) });
  expect(reader.book("BTC")?.time).toBe(300);
  transport.events.dispatchEvent(new CustomEvent("connectionstatechange", { detail: "reconnecting" }));
  expect(reader.book("BTC")).toBeUndefined();
  await reader.close();
});

test("a socket reopening resumes the reader once, even if cleanup and the fallback race", async () => {
  const transport = new Socket();
  const change = (detail: string) =>
    transport.events.dispatchEvent(new CustomEvent("connectionstatechange", { detail }));
  const timers: (() => void)[] = [];
  const reader = await CoreReader.create({
    transport,
    markets: ["BTC"],
    prices: false,
    runtime: { setTimeout: (fn) => timers.push(fn), clearTimeout: () => {} },
  });
  transport.send("l2", { s: book(100) });
  change("reconnecting");
  expect(reader.book("BTC")).toBeUndefined();
  change("connected");
  change("connected");
  timers[0]();
  await waitUntil(() => transport.count === 2);
  await drain();
  expect(transport.count).toBe(2);
  transport.send("l2", { s: book(102) });
  expect(reader.book("BTC")?.time).toBe(102);
  // A custom transport can omit the open event entirely.
  change("reconnecting");
  timers[1]();
  change("connected");
  await waitUntil(() => transport.count === 2);
  await drain();
  expect(transport.count).toBe(2);
  // A second disconnect while the resume is queued supersedes the first.
  change("reconnecting");
  change("connected");
  change("disconnected");
  timers[2]();
  await drain();
  expect(transport.count).toBe(0);
  await reader.close();
});

test("first startup lets the fastest complete feed serve while the other connects", async () => {
  const gate = Promise.withResolvers<void>();
  const primary = new Socket();
  const backup = new Socket();
  const transport: ISubscriptionTransport = {
    async subscribe(channel, payload, listener) {
      if (channel === "l2") await gate.promise;
      return primary.subscribe(channel, payload, listener);
    },
  };
  const reader = await CoreReader.create({
    transport,
    markets: ["BTC"],
    prices: false,
    startup: "first",
    backups: [{ name: "backup", transport: backup }],
  });
  expect(primary.count).toBe(1);
  backup.send("l2", { s: book(100) });
  expect(reader.book("BTC")?.source).toBe("backup");
  gate.resolve();
  await waitUntil(() => primary.count === 2);
  primary.send("l2", { s: book(101) });
  expect(reader.book("BTC")?.source).toBe("primary");
  await reader.close();
  expect(primary.count + backup.count).toBe(0);
});

test("first startup rejects when the only confirmations arrive after disconnect", async () => {
  const transport = new Socket();
  const ready = CoreReader.create({ transport, markets: ["BTC"], prices: false, startup: "first" });
  transport.events.dispatchEvent(new CustomEvent("connectionstatechange", { detail: "disconnected" }));
  await expect(ready).rejects.toThrow("closed before subscriptions");
  expect(transport.count).toBe(0);
});

test("first startup handles late errors and releases pending leases when closed", async () => {
  const errors: unknown[] = [];
  const fail = Promise.withResolvers<void>();
  const late = Promise.withResolvers<void>();
  const closing = new Socket();
  const reader = await CoreReader.create({
    transport: new Socket(),
    markets: ["BTC"],
    prices: false,
    startup: "first",
    backups: [
      {
        name: "failed",
        transport: {
          async subscribe() {
            await fail.promise;
            throw new Error("failed confirmation");
          },
        },
      },
      {
        name: "closing",
        transport: {
          async subscribe(channel, payload, listener) {
            await late.promise;
            if (channel === "l2") throw new Error("closed");
            return closing.subscribe(channel, payload, listener);
          },
        },
      },
    ],
    onError: (_, source) => errors.push(source),
  });
  fail.resolve();
  await waitUntil(() => errors.length === 1);
  expect(errors).toEqual(["failed"]);
  await reader.close();
  late.resolve();
  await drain();
  expect(errors).toEqual(["failed"]);
  expect(closing.count).toBe(0);
});

test("speculative ALO estimates never mutate confirmed state and expire or reconcile on the next update", async () => {
  let now = 0;
  const transport = new Socket();
  const reader = await CoreReader.create({ transport, markets: ["BTC"], runtime: { monotonicNow: () => now } });
  transport.send("l2", { s: book(100) });
  const spec = reader.speculative;
  const order = { a: 0, b: true, p: "100", s: "0.1", r: false, t: { limit: { tif: "Alo" } } };
  expect(
    spec.observeAction({ type: "order", orders: [order, { ...order, r: true }, { ...order, p: "105" }] }, () => "BTC"),
  ).toBe(1);
  expect(spec.book("BTC")?.data.levels[0][0].sz).toBe("2.1");
  expect(reader.confirmed.book("BTC")?.data.levels[0][0].sz).toBe("2");
  now = 80;
  transport.send("l2", { u: { ...diff(200), r: [[], []], l: [[{ p: "100", s: "2.1" }], []] } });
  expect(spec.stats().matches).toBe(1);
  expect(spec.stats().meanLeadMs).toBe(80);
  expect(spec.book("BTC")).toBeUndefined();
  spec.observe({ coin: "BTC", side: "B", px: "100", sizeDelta: "-0.1" }, 10);
  now = 100;
  expect(spec.book("BTC")).toBeUndefined();
  expect(spec.stats().expired).toBe(1);
  await reader.close();
});

test("periodic reconciliation rotates reads, skips overlap, and reports errors", async () => {
  let tick = () => {};
  const errors: unknown[] = [];
  const transport = new Socket();
  let books = 0;
  const reader = await CoreReader.create({
    transport,
    markets: ["BTC"],
    users: [user],
    reconcileMs: 100,
    runtime: {
      setInterval(fn) {
        tick = fn;
        return 0;
      },
    },
    info: info((payload) => {
      const { type } = payload as { type: string };
      if (type === "openOrders") return [{ coin: "ETH", oid: 2 }];
      if (type === "clearinghouseState") return { time: 600, assetPositions: [] };
      if (books++) throw new Error("offline");
      return book(500);
    }),
    onBook: () => {
      throw new Error("listener");
    },
    onError: (error) => errors.push(error),
  });
  for (let i = 0; i < 4; i++) {
    tick();
    tick();
    await drain();
  }
  expect(books).toBe(2);
  expect(reader.book("BTC")?.time).toBe(500);
  expect(reader.account(user)?.time).toBe(600);
  expect(reader.openOrders(user)?.data[0].oid).toBe(2);
  expect(errors).toHaveLength(2);
  expect(reader.ingestBook("node", book(400))).toBe(false);
  expect(reader.ingestBook("node", book(700))).toBe(true);
  expect(reader.book("BTC")?.source).toBe("node");
  await expect(reader.book("BTC", { maxAgeMs: -1 })).rejects.toThrow();
  await reader.close();
});

test("reject duplicate or mixed feeds, and clean up partial startup", async () => {
  const transport = new Socket();
  await expect(CoreReader.create({ transport, backups: [{ transport, name: "same" }] })).rejects.toThrow("distinct");
  await expect(
    CoreReader.create({ transport: Object.assign(transport, { isTestnet: true }), info: info(() => null) }),
  ).rejects.toThrow("Mixed");
  await expect(CoreReader.create({ transport, reconcileMs: -10 })).rejects.toThrow("interval");
  await expect(CoreReader.create({ transport: new MultiWebSocketTransport([transport]) })).rejects.toThrow(
    "individual",
  );
  let released = 0;
  const lateGate = Promise.withResolvers<void>();
  const releaseDone = Promise.withResolvers<void>();
  const failed: ISubscriptionTransport = {
    async subscribe(channel) {
      if (channel === "l2") throw new Error("confirmation failed");
      await lateGate.promise;
      return {
        unsubscribe: async () => {
          released++;
          releaseDone.resolve();
        },
      };
    },
  };
  await expect(CoreReader.create({ transport: failed, markets: ["BTC"], prices: false })).rejects.toThrow(
    "confirmation",
  );
  lateGate.resolve();
  await releaseDone.promise;
  expect(released).toBe(1);
  const errors: unknown[] = [];
  let retry: (() => void) | undefined;
  const reader = await CoreReader.create({
    transport,
    markets: ["BTC"],
    prices: false,
    backups: [{ name: "broken", transport: failed }],
    runtime: {
      setTimeout(fn) {
        retry = fn;
        return 0;
      },
    },
    onError: (error) => errors.push(error),
  });
  await waitUntil(() => errors.length === 1 && retry !== undefined);
  retry!();
  await waitUntil(() => errors.length === 2);
  expect(errors).toHaveLength(2);
  transport.send("bbo", { coin: "BTC", time: -1, bbo: [null, null] });
  expect(reader.bbo("BTC")).toBeUndefined();
  expect(errors).toHaveLength(3);
  await reader.close();
});

test("a stale standby cannot move the reader back on disconnect", async () => {
  const transport = new Socket(),
    standby = new Socket();
  const reader = await CoreReader.create({
    transport,
    markets: ["BTC"],
    backups: [{ transport: standby, name: "standby" }],
  });
  transport.send("l2", { s: book(100) });
  standby.send("l2", { s: book(50) });
  transport.events.dispatchEvent(new CustomEvent("connectionstatechange", { detail: "disconnected" }));
  expect(reader.book("BTC")).toBeUndefined();
  standby.send("l2", { u: diff(200) });
  expect(reader.book("BTC")?.time).toBe(200);
  await reader.close();
});

test("mempool records are deduplicated and misses counted", async () => {
  const reader = await CoreReader.create({ transport: new Socket(), markets: ["BTC"] });
  const estimate = reader.speculative;
  expect(() => estimate.observe({ px: "100", coin: "BTC", side: "B", sizeDelta: "5" })).toThrow("missing");
  const invalid = book(100);
  invalid.levels[0][0].n = 0;
  expect(() => reader.ingestBook("node", invalid)).toThrow("count");
  expect(() => reader.ingestBook("node", book(100, "99"))).toThrow("order");
  reader.ingestBook("node", book(100));
  const tx = [
    new Date().toISOString(),
    {
      tx_hash: "0x1",
      signed_actions: [
        {
          action: {
            type: "order",
            orders: [{ a: 0, b: true, p: "100", s: "1", r: false, t: { limit: { tif: "Alo" } } }],
          },
        },
      ],
    },
  ];
  expect(estimate.observeTransaction([null, tx[1]], () => "BTC")).toBe(0);
  expect(estimate.observeTransaction([Date.now() - 5000, tx[1]], () => "BTC")).toBe(0);
  expect(estimate.observeTransaction(tx, () => "BTC")).toBe(1);
  expect(estimate.observeTransaction(tx, () => "BTC")).toBe(0);
  reader.ingestBook("node", book(150));
  expect(estimate.stats().divergences).toBe(1);
  await reader.close();
});

test("unversioned market failover switches complete views only on channel stalls", async () => {
  let now = 0;
  const transport = new Socket(),
    backup = new Socket();
  await expect(CoreReader.create({ transport, stallTimeoutMs: -1 })).rejects.toThrow("stall");
  const reader = await CoreReader.create({
    transport,
    backups: [{ name: "backup", transport: backup }],
    runtime: { monotonicNow: () => now },
  });
  transport.send("fastAssetCtxs", zip({ BTC: { markPx: "9", midPx: "7" } }));
  now = 200;
  backup.send("fastAssetCtxs", zip({ BTC: { markPx: "8", midPx: "6" } }));
  expect(reader.markPrice("BTC")).toBe("9");
  now = 3500;
  backup.send("fastAssetCtxs", zip({ BTC: { markPx: "10" } }));
  expect(reader.prices("BTC")?.source).toBe("backup");
  expect(reader.midPrice("BTC")).toBe("6");
  await reader.close();
});

test("project rejects mismatched coin and invalid side deltas", () => {
  const base = book(100);
  expect(() => project(base, [{ coin: "ETH", side: "B", px: "100", sizeDelta: "2" }])).toThrow(
    "Mismatched pending level coin",
  );
  expect(() => project(base, [{ coin: "BTC", side: "INVALID" as "B", px: "100", sizeDelta: "2" }])).toThrow(
    "Invalid pending level side",
  );
});

test("CoreReader listeners ignore null, primitive, and malformed wire events without throwing TypeError", async () => {
  const transport = new Socket();
  const reader = await CoreReader.create({
    transport,
    markets: ["BTC"],
    users: [user],
    orderUpdates: true,
    prices: false,
  });

  // Seed initial openOrders so orderUpdates exercises its inner loop guard too.
  transport.send("openOrders", { dex: "", user, orders: [] });

  const badPayloads: unknown[] = [
    null,
    undefined,
    123,
    "str",
    [],
    {},
    { dex: "", user: 123, clearinghouseState: null, orders: null },
    { dex: "", user, clearinghouseState: null, orders: null },
    { user, fills: null },
    { user, fills: [null] },
    [null, { order: null, status: "open" }],
  ];
  for (const channel of ["bbo", "clearinghouseState", "openOrders", "orderUpdates", "userFills"]) {
    for (const payload of badPayloads) {
      expect(() => transport.send(channel, payload)).not.toThrow();
    }
  }
  await reader.close();
});
