import type { L2Diff } from "../api/subscription/_methods/l2.ts";

/** Incremental updates omit counts. Never inherit an old count for a changed level. */
export interface CoreLevel {
  readonly px: string;
  readonly sz: string;
  readonly n?: number;
}
export interface CoreBook {
  readonly coin: string;
  readonly time: number;
  readonly levels: readonly [readonly CoreLevel[], readonly CoreLevel[]];
}

// HyperCore prices and sizes use at most eight fractional digits. Keep comparisons
// exact even at the largest prices and normalize equivalent decimal spellings.
export function units(value: string): bigint {
  if (typeof value !== "string" || !/^\d{1,32}(\.\d{1,8})?$/.test(value)) throw new Error("Invalid book decimal");
  const [whole, fraction = ""] = value.split(".");
  return BigInt(whole + fraction.padEnd(8, "0"));
}

function decimal(value: bigint): string {
  const digits = value.toString().padStart(9, "0");
  return `${digits.slice(0, -8)}.${digits.slice(-8)}`.replace(/\.?0+$/, "");
}

type Prices = [bids: bigint[], asks: bigint[]];

/** Parsed prices of validated books. Those are deeply frozen, so the prices cannot go stale. */
const PRICES = new WeakMap<CoreBook, Prices>();

/** Levels assembled in price order from a base book. Only the fresh ones still need validation. */
interface Assembled {
  prices: Prices;
  fresh: Set<CoreLevel>;
}

function checked(book: CoreBook, assembled?: Assembled): CoreBook {
  if (!Number.isSafeInteger(book.time) || book.time < 0 || book.levels.length !== 2) throw new Error("Invalid book");
  const prices: Prices = assembled?.prices ?? [[], []];
  for (const side of [0, 1]) {
    const levels = book.levels[side];
    if (!Array.isArray(levels) || levels.length > 20) throw new Error("Unexpected depth");
    let previous: bigint | undefined;
    for (const [i, level] of levels.entries()) {
      if (assembled && !assembled.fresh.has(level)) continue;
      if (level.n !== undefined && (!Number.isSafeInteger(level.n) || level.n < 1 || level.n > 0xffffffff))
        throw new Error("Invalid order count");
      const px = (prices[side][i] ??= units(level.px));
      if (!px || !units(level.sz) || (previous !== undefined && (side ? px <= previous : px >= previous)))
        throw new Error("Invalid book order");
      previous = px;
      Object.freeze(level);
    }
    Object.freeze(levels);
  }
  const [bid, ask] = prices;
  if (bid.length && ask.length && bid[0] >= ask[0]) throw new Error("Crossed book");
  Object.freeze(book.levels);
  PRICES.set(book, prices);
  return Object.freeze(book);
}

export function snapshot(book: CoreBook): CoreBook {
  if (
    !book ||
    typeof book !== "object" ||
    !Array.isArray(book.levels) ||
    book.levels.length !== 2 ||
    !Array.isArray(book.levels[0]) ||
    !Array.isArray(book.levels[1]) ||
    book.levels[0].length > 20 ||
    book.levels[1].length > 20
  ) {
    throw new Error("Invalid book");
  }
  return checked({
    coin: book.coin,
    time: book.time,
    levels: [book.levels[0].map((level) => ({ ...level })), book.levels[1].map((level) => ({ ...level }))],
  });
}

export function applyL2Diff(book: CoreBook, diff: L2Diff): CoreBook {
  if (
    !diff ||
    typeof diff !== "object" ||
    diff.c !== book.coin ||
    diff.t <= book.time ||
    !Array.isArray(diff.r) ||
    !Array.isArray(diff.l) ||
    diff.r.length !== 2 ||
    diff.l.length !== 2 ||
    !Array.isArray(diff.r[0]) ||
    !Array.isArray(diff.r[1]) ||
    !Array.isArray(diff.l[0]) ||
    !Array.isArray(diff.l[1])
  )
    throw new Error("Invalid book diff");
  const known = PRICES.get(book);
  const prices: Prices = [[], []];
  const fresh = new Set<CoreLevel>();
  const side = (index: 0 | 1): CoreLevel[] => {
    const old = book.levels[index];
    const removed = new Set(diff.r[index]);
    for (const i of removed)
      if (!Number.isInteger(i) || i < 0 || i >= old.length) throw new Error("Missing previous level");
    const levels: CoreLevel[] = [];
    const sorted = prices[index];
    // Replace the level at this price, or insert it in book order.
    const set = (px: bigint, level: CoreLevel): void => {
      let low = 0;
      let high = sorted.length;
      while (low < high) {
        const middle = (low + high) >> 1;
        if (index ? sorted[middle] < px : sorted[middle] > px) low = middle + 1;
        else high = middle;
      }
      const replaced = sorted[low] === px ? 1 : 0;
      sorted.splice(low, replaced, px);
      levels.splice(low, replaced, level);
      fresh.add(level);
    };
    old.forEach((level, i) => {
      if (removed.has(i)) return;
      if (known) {
        sorted.push(known[index][i]);
        levels.push(level);
      } else set(units(level.px), level); // A caller's own book: neither ordered nor validated yet.
    });
    for (const level of diff.l[index]) {
      if (!level || typeof level !== "object") throw new Error("Invalid book diff");
      set(units(level.p), { px: level.p, sz: level.s });
    }
    return levels;
  };
  return checked({ coin: book.coin, time: diff.t, levels: [side(0), side(1)] }, { prices, fresh });
}

/** Only a size change at one price is modeled. Positive adds size, negative removes it. */
export interface PendingLevel {
  coin: string;
  side: "A" | "B";
  px: string;
  sizeDelta: string;
}

export function project(book: CoreBook, changes: readonly PendingLevel[]): CoreBook {
  for (const delta of changes) {
    if (!delta || typeof delta !== "object" || delta.coin !== book.coin)
      throw new Error("Mismatched pending level coin");
    if (delta.side !== "A" && delta.side !== "B") throw new Error("Invalid pending level side");
    if (typeof delta.px !== "string" || typeof delta.sizeDelta !== "string")
      throw new Error("Invalid pending level values");
  }
  const side = (index: 0 | 1): CoreLevel[] => {
    const levels = new Map(book.levels[index].map((level) => [units(level.px), level]));
    for (const delta of changes) {
      if ((delta.side === "A" ? 1 : 0) !== index) continue;
      const px = units(delta.px);
      const previous = levels.get(px);
      const sz =
        units(previous?.sz ?? "0") +
        (delta.sizeDelta.startsWith("-") ? -units(delta.sizeDelta.slice(1)) : units(delta.sizeDelta));
      if (sz < 0n) throw new Error("Insufficient visible size");
      if (sz === 0n) levels.delete(px);
      else levels.set(px, { px: delta.px, sz: decimal(sz) });
    }
    return [...levels]
      .sort(([a], [b]) => (a < b ? -1 : 1) * (index ? 1 : -1))
      .slice(0, 20)
      .map(([, level]) => level);
  };
  return checked({ ...book, levels: [side(0), side(1)] });
}
