/**
 * Offline tests for {@linkcode fundingHistoryAll} over a mock transport (500-record pages).
 *
 * The `concurrency` option is checked against the serial walk: both read the same in-memory history
 * through a mock endpoint with the server's semantics, and must return the same records.
 *
 * @module
 */

import { describe, expect, test } from "bun:test";
import { InfoClient, ValidationError } from "@bloxwap/hyperliquid";
import { fundingHistoryAll } from "@bloxwap/hyperliquid/api/info";
import { MockInfoTransport, scriptedPages } from "./_mockInfoTransport.ts";

const PAGE = 500; // fundingHistory returns at most 500 records per response

function fundingPage(firstTime: number, count: number): { coin: string; time: number }[] {
  return Array.from({ length: count }, (_, i) => ({ coin: "ETH", time: firstTime + i }));
}

describe("fundingHistoryAll", () => {
  test("concatenates 2.5 pages keyed on the record time", async () => {
    const transport = new MockInfoTransport(
      scriptedPages([fundingPage(0, PAGE), fundingPage(PAGE, PAGE), fundingPage(2 * PAGE, 250)]),
    );

    const result = await fundingHistoryAll({ transport }, { coin: "ETH", startTime: 0 });

    expect(result).toHaveLength(1_250);
    expect(transport.calls.map((c) => (c.payload as { startTime: number }).startTime)).toEqual([0, 499, 999]);
    expect(result[1_249].time).toBe(1_249);
  });

  test("a 499-record page is short and stops the walk", async () => {
    const transport = new MockInfoTransport(scriptedPages([fundingPage(0, PAGE - 1)]));

    const result = await fundingHistoryAll({ transport }, { coin: "ETH", startTime: 0 });

    expect(result).toHaveLength(499);
    expect(transport.calls).toHaveLength(1);
  });

  test("forwards coin and endTime to every page request", async () => {
    const transport = new MockInfoTransport(scriptedPages([fundingPage(0, PAGE), fundingPage(PAGE, 1)]));

    await fundingHistoryAll({ transport }, { coin: "BTC", startTime: 0, endTime: 777 });

    for (const call of transport.calls) {
      const payload = call.payload as Record<string, unknown>;
      expect(payload.type).toBe("fundingHistory");
      expect(payload.coin).toBe("BTC");
      expect(payload.endTime).toBe(777);
    }
  });

  test("is exposed on InfoClient with identical behavior", async () => {
    const transport = new MockInfoTransport(scriptedPages([fundingPage(0, PAGE), fundingPage(PAGE, 7)]));
    const client = new InfoClient({ transport });
    const signal = new AbortController().signal;

    const result = await client.fundingHistoryAll({ coin: "ETH", startTime: 0 }, { maxPages: 5 }, signal);

    expect(result).toHaveLength(507);
    expect(transport.calls.map((c) => (c.payload as { startTime: number }).startTime)).toEqual([0, 499]);
    expect(transport.calls[0].signal).toBe(signal);
  });
});

const HOUR = 3_600_000;

/** Funding records at the given times, distinguishable even when their times are equal. */
function history(times: number[]) {
  return times.map((time, i) => ({ coin: "ETH", fundingRate: `0.${i}`, premium: "0", time }));
}

/** `count` record times, `spacing` apart. */
function every(spacing: number, count: number, from = 0): number[] {
  return Array.from({ length: count }, (_, i) => from + i * spacing);
}

/** The endpoint's semantics: inclusive bounds, the first 500 records in ascending order. */
function serve(records: ReturnType<typeof history>) {
  return new MockInfoTransport((payload) => {
    const { startTime, endTime } = payload as { startTime: number; endTime?: number | null };
    return records.filter((r) => r.time >= startTime && r.time <= (endTime ?? Infinity)).slice(0, PAGE);
  });
}

/** Reads `times` serially and concurrently, expects equal results, and returns both request counts. */
async function compare(
  times: number[],
  { maxPages, concurrency = 4, ...range }: Record<string, number | null | undefined> = {},
) {
  const records = history(times);
  const params = { coin: "ETH", startTime: 0, ...range };
  const bound = maxPages == null ? {} : { maxPages };
  const serial = serve(records);
  const concurrent = serve(records);

  const expected = await fundingHistoryAll({ transport: serial }, params, bound);
  const result = await fundingHistoryAll({ transport: concurrent }, params, {
    ...bound,
    concurrency: concurrency ?? 4,
  });

  expect(result).toEqual(expected);
  return { records: result.length, serial: serial.calls.length, concurrent: concurrent.calls.length };
}

describe("fundingHistoryAll with concurrency", () => {
  test("reads a year with the serial request count and at most `concurrency` in flight", async () => {
    const records = history(every(HOUR, 8_760));
    const source = serve(records);
    let inFlight = 0;
    let peak = 0;
    const transport = new MockInfoTransport(async (payload) => {
      peak = Math.max(peak, ++inFlight);
      await new Promise((resolve) => setTimeout(resolve, 1));
      inFlight--;
      return source.handler(payload);
    });

    const result = await fundingHistoryAll({ transport }, { coin: "ETH", startTime: 0 }, { concurrency: 4 });

    expect(result).toEqual(records);
    expect(peak).toBe(4);
    // The history ends decades before the clock: the empty windows in flight, then one serial request.
    expect(transport.calls.length).toBeLessThanOrEqual(18 + 4 + 1);

    const endTime = records[records.length - 1].time;
    expect(await compare(every(HOUR, 8_760), { endTime })).toEqual({ records: 8_760, serial: 18, concurrent: 18 });
  });

  test("sends windows that are disjoint and keeps the caller's end on the last one", async () => {
    const transport = serve(history(every(10, 1_400)));

    await fundingHistoryAll({ transport }, { coin: "ETH", startTime: 0, endTime: 13_990 }, { concurrency: 2 });

    expect(transport.calls.map((c) => c.payload)).toEqual([
      { type: "fundingHistory", coin: "ETH", startTime: 0, endTime: 13_990 },
      { type: "fundingHistory", coin: "ETH", startTime: 4_990, endTime: 9_975 },
      { type: "fundingHistory", coin: "ETH", startTime: 9_976, endTime: 13_990 },
    ]);
  });

  test("an omitted or null endTime leaves the last window open", async () => {
    const times = every(HOUR, 1_800, Date.now() - 1_700 * HOUR); // runs past the local clock
    expect((await compare(times)).records).toBe(1_800);
    expect((await compare(times, { endTime: null })).records).toBe(1_800);
  });

  test("empty and short histories take one request", async () => {
    expect(await compare([])).toEqual({ records: 0, serial: 1, concurrent: 1 });
    expect(await compare(every(HOUR, PAGE - 1))).toEqual({ records: 499, serial: 1, concurrent: 1 });
  });

  test("an exactly full history ends at the first page", async () => {
    expect((await compare(every(HOUR, PAGE), { endTime: 499 * HOUR })).records).toBe(PAGE);
  });

  test("walks windows that come back full after the spacing shrinks", async () => {
    const times = [...every(8 * HOUR, 600), ...every(HOUR, 5_000, 600 * 8 * HOUR)];
    const endTime = times[times.length - 1];
    expect((await compare(times, { endTime })).records).toBe(5_600);
  });

  test("a gap costs about `concurrency` extra requests", async () => {
    const times = [...every(HOUR, 700), ...every(HOUR, 1_200, 40_000 * HOUR)];
    const { records, serial, concurrent } = await compare(times, { endTime: 41_200 * HOUR });
    expect(records).toBe(1_900);
    expect(concurrent).toBeLessThanOrEqual(serial + 4 + 1);
  });

  test("keeps clusters of equal timestamps at page boundaries", async () => {
    const times = every(10, 2_000).flatMap((time, i) => (i % 499 > 495 ? [time, time, time] : [time]));
    expect((await compare(times, { endTime: 20_000 })).records).toBe(times.length);
  });

  test("stops where the serial walk stops on a cluster longer than a page", async () => {
    const times = [...every(10, 700), ...Array<number>(1_200).fill(7_000), ...every(10, 700, 7_010)];
    const { records } = await compare(times, { endTime: 14_010 });
    expect(records).toBeLessThan(times.length);
  });

  test("falls back to the serial walk when the first page has no usable spacing", async () => {
    const times = every(10, 600).flatMap((time) => [time, time, time]);
    const { serial, concurrent } = await compare(times, { endTime: 6_000 });
    expect(concurrent).toBe(serial);
  });

  test("truncates at the same record as the serial walk for every maxPages", async () => {
    for (let maxPages = 1; maxPages <= 8; maxPages++) {
      const { concurrent } = await compare(every(HOUR, 3_000), { maxPages, endTime: 3_000 * HOUR });
      expect(concurrent).toBeLessThanOrEqual(2 * maxPages - 1);
    }
  });

  test("stays within the request bound when every window comes back full", async () => {
    const times = [...every(1_000, 500), ...every(1, 20_000, 500_000)];
    const { concurrent } = await compare(times, { maxPages: 6, endTime: 3_000_000 });
    expect(concurrent).toBeLessThanOrEqual(11);
  });

  test("a server that ignores the requested bounds adds no duplicates", async () => {
    const records = history(every(HOUR, PAGE));
    const transport = new MockInfoTransport(() => records);
    const params = { coin: "ETH", startTime: 0, endTime: 5_000 * HOUR };

    expect(await fundingHistoryAll({ transport }, params, { concurrency: 4 })).toEqual(records);
  });

  test("the first failure rejects the call, aborts the rest and starts no new window", async () => {
    const source = serve(history(every(HOUR, 5_000)));
    const failure = new Error("window failed");
    const signals: AbortSignal[] = [];
    const transport = {
      isTestnet: true,
      async request<T>(_endpoint: string, payload: unknown, signal?: AbortSignal): Promise<T> {
        if (signal === undefined) return source.handler(payload as Record<string, unknown>) as T; // first page
        signals.push(signal);
        if (signals.length === 2) throw failure;
        // The other windows reject too, once aborted: none of them may surface as unhandled.
        return new Promise<T>((_, reject) => signal.addEventListener("abort", () => reject(signal.reason)));
      },
    };
    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown): void => void unhandled.push(reason);
    process.on("unhandledRejection", onUnhandled);

    const params = { coin: "ETH", startTime: 0, endTime: 5_000 * HOUR };
    const promise = fundingHistoryAll({ transport }, params, { concurrency: 3 });

    await expect(promise).rejects.toBe(failure);
    await new Promise((resolve) => setTimeout(resolve, 5));
    process.off("unhandledRejection", onUnhandled);
    expect(signals).toHaveLength(3);
    expect(signals.every((signal) => signal.aborted)).toBe(true);
    expect(unhandled).toEqual([]);
  });

  test("the caller's signal aborts the windows in flight with its reason", async () => {
    const source = serve(history(every(HOUR, 5_000)));
    const controller = new AbortController();
    const reason = new Error("caller gave up");
    let calls = 0;
    const transport = {
      isTestnet: true,
      async request<T>(_endpoint: string, payload: unknown, signal?: AbortSignal): Promise<T> {
        if (++calls === 1) return source.handler(payload as Record<string, unknown>) as T;
        if (calls === 3) setTimeout(() => controller.abort(reason), 1);
        return new Promise<T>((_, reject) => signal?.addEventListener("abort", () => reject(signal.reason)));
      },
    };

    const params = { coin: "ETH", startTime: 0, endTime: 5_000 * HOUR };
    const promise = fundingHistoryAll({ transport }, params, { concurrency: 2 }, { signal: controller.signal });

    await expect(promise).rejects.toBe(reason);
    expect(calls).toBe(3);
  });

  test("a signal aborted during the first page starts no window", async () => {
    const source = serve(history(every(HOUR, 5_000)));
    const controller = new AbortController();
    const transport = new MockInfoTransport((payload) => {
      if (transport.calls.length > 1) controller.signal.throwIfAborted();
      controller.abort(new Error("caller gave up"));
      return source.handler(payload);
    });

    const promise = fundingHistoryAll(
      { transport },
      { coin: "ETH", startTime: 0 },
      { concurrency: 4 },
      controller.signal,
    );

    await expect(promise).rejects.toThrow("caller gave up");
    expect(transport.calls).toHaveLength(2); // the first page, then the serial walk's own request
  });

  test("concurrency 1 sends exactly the serial requests", async () => {
    const serial = serve(history(every(HOUR, 1_800)));
    const explicit = serve(history(every(HOUR, 1_800)));

    await fundingHistoryAll({ transport: serial }, { coin: "ETH", startTime: 0 });
    await fundingHistoryAll({ transport: explicit }, { coin: "ETH", startTime: 0 }, { concurrency: 1 });

    expect(explicit.calls).toEqual(serial.calls);
  });

  test("rejects invalid concurrency before any request", async () => {
    for (const concurrency of [0, -1, NaN, Infinity, 1.5]) {
      const transport = serve([]);
      const promise = fundingHistoryAll({ transport }, { coin: "ETH", startTime: 0 }, { concurrency });
      await expect(promise).rejects.toThrow(ValidationError);
      expect(transport.calls).toHaveLength(0);
    }
  });
});
