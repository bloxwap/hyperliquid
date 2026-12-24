import { expect, test } from "bun:test";
import {
  collectPages,
  collectPagesConcurrently,
  fetchPages,
} from "../../../src/api/info/_methods/_base/_pagination.ts";

test("boundary multiplicities survive partial overlap across several full pages", async () => {
  const old = { time: 0, key: "old" };
  const a = { time: 1, key: "a" };
  const b = { time: 1, key: "b" };
  const responses = [
    [old, a, a],
    [a, a, a], // one new occurrence, despite identical keys
    [a, a, b], // a partial overlap must not erase the three remembered occurrences of a
    [a, a, a], // all three occurrences were already yielded: stop here
  ];
  const starts: number[] = [];
  const yielded: (typeof responses)[number][] = [];
  for await (const page of fetchPages(
    async (start) => {
      starts.push(start);
      return responses[Math.min(starts.length - 1, responses.length - 1)];
    },
    0,
    3,
    (item) => item.time,
    (item) => item.key,
    { maxPages: 8 },
  )) {
    yielded.push(page);
  }

  expect(starts).toEqual([0, 1, 1, 1]);
  expect(yielded).toEqual([[old, a, a], [a], [b]]);
});

test("fetchPages stops cleanly on NaN timestamps and skips non-finite records without duplicating pages", async () => {
  let calls = 0;
  const nanOnly = await collectPages(
    fetchPages(
      async () => {
        calls++;
        return [
          { t: Number.NaN, id: "x" },
          { t: Number.NaN, id: "y" },
        ];
      },
      1000,
      2,
      (x) => x.t,
      (x) => x.id,
      { maxPages: 5 },
    ),
  );
  expect(calls).toBe(1);
  expect(nanOnly).toEqual([]);

  const mixed = await collectPages(
    fetchPages(
      async () => [
        { t: Number.NaN, id: "bad" },
        { t: 1000, id: "good" },
      ],
      1000,
      5,
      (x) => x.t,
      (x) => x.id,
    ),
  );
  expect(mixed).toEqual([{ t: 1000, id: "good" }]);
});

test("collectPagesConcurrently never emits inverted windows for small pageLimit or sub-ms spacing", async () => {
  // Fractional spacing (0.5) with pageLimit = 2 previously produced inverted windows and dropped records.
  const fractional = [
    { t: 1000, id: "a" },
    { t: 1000.5, id: "b" },
    { t: 1001, id: "c" },
    { t: 1001.5, id: "d" },
  ];
  const fetchFractional = async (start: number, end: number | undefined) =>
    fractional.filter((x) => x.t >= start && (end === undefined || x.t <= end)).slice(0, 2);

  const serial = await collectPages(
    fetchPages(
      (s) => fetchFractional(s, undefined),
      1000,
      2,
      (x) => x.t,
      (x) => x.id,
      { maxPages: 10 },
    ),
  );
  const concurrent = await collectPagesConcurrently(
    fetchFractional,
    1000,
    1002,
    2,
    (x) => x.t,
    (x) => x.id,
    10,
    3,
  );
  expect(concurrent).toEqual(serial);
  expect(concurrent).toEqual(fractional);

  // pageLimit = 1 with a multi-item first page also falls back cleanly instead of creating inverted windows.
  const data = [
    { t: 1000, id: "a" },
    { t: 2000, id: "b" },
    { t: 3000, id: "c" },
  ];
  const fetchLimitOne = async (start: number, end: number | undefined) =>
    data.filter((x) => x.t >= start && (end === undefined || x.t <= end)).slice(0, 2);
  const serialOne = await collectPages(
    fetchPages(
      (s) => fetchLimitOne(s, undefined),
      1000,
      1,
      (x) => x.t,
      (x) => x.id,
      { maxPages: 10 },
    ),
  );
  const concurrentOne = await collectPagesConcurrently(
    fetchLimitOne,
    1000,
    5000,
    1,
    (x) => x.t,
    (x) => x.id,
    10,
    3,
  );
  expect(concurrentOne).toEqual(serialOne);
  expect(concurrentOne).toEqual(data);
});
