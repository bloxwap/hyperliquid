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

function checked(book: CoreBook): CoreBook {
  if (!Number.isSafeInteger(book.time) || book.time < 0 || book.levels.length !== 2) throw new Error("Invalid book");
  for (const side of [0, 1]) {
    const levels = book.levels[side];
    if (!Array.isArray(levels) || levels.length > 20) throw new Error("Unexpected depth");
    let previous: bigint | undefined;
    for (const level of levels) {
      if (level.n !== undefined && (!Number.isSafeInteger(level.n) || level.n < 1 || level.n > 0xffffffff))
        throw new Error("Invalid order count");
      const px = units(level.px);
      if (!px || !units(level.sz) || (previous !== undefined && (side ? px <= previous : px >= previous)))
        throw new Error("Invalid book order");
      previous = px;
      Object.freeze(level);
    }
    Object.freeze(levels);
  }
  const [bid, ask] = book.levels;
  if (bid.length && ask.length && units(bid[0].px) >= units(ask[0].px)) throw new Error("Crossed book");
  Object.freeze(book.levels);
  return Object.freeze(book);
}

export function snapshot(book: CoreBook): CoreBook {
  return checked({
    coin: book.coin,
    time: book.time,
    levels: [book.levels[0].map((level) => ({ ...level })), book.levels[1].map((level) => ({ ...level }))],
  });
}

export function applyL2Diff(book: CoreBook, diff: L2Diff): CoreBook {
  if (diff.c !== book.coin || diff.t <= book.time || diff.r.length !== 2 || diff.l.length !== 2)
    throw new Error("Invalid book diff");
  const side = (index: 0 | 1): CoreLevel[] => {
    const old = book.levels[index];
    const removed = new Set(diff.r[index]);
    for (const i of removed)
      if (!Number.isInteger(i) || i < 0 || i >= old.length) throw new Error("Missing previous level");
    const levels = new Map<bigint, CoreLevel>();
    old.forEach((level, i) => {
      if (!removed.has(i)) levels.set(units(level.px), level);
    });
    for (const { p, s } of diff.l[index]) levels.set(units(p), { px: p, sz: s });
    return [...levels].sort(([a], [b]) => (a < b ? -1 : 1) * (index ? 1 : -1)).map(([, level]) => level);
  };
  return checked({ coin: book.coin, time: diff.t, levels: [side(0), side(1)] });
}

/** Only a size change at one price is modeled. Positive adds size, negative removes it. */
export interface PendingLevel {
  coin: string;
  side: "A" | "B";
  px: string;
  sizeDelta: string;
}

export function project(book: CoreBook, changes: readonly PendingLevel[]): CoreBook {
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
