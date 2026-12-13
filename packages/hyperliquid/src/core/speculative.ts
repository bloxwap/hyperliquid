import { type CoreBook, type PendingLevel, project, units } from "./book.ts";

/** A prediction for the next observed book. Never used to serve a confirmed read. */
export class SpeculativeBooks {
  private readonly predictions = new Map<
    string,
    { book: CoreBook; changes: PendingLevel[]; expires: number; at: number }
  >();
  private readonly transactions = new Set<string>();
  private matches = 0;
  private divergences = 0;
  private expired = 0;
  private leadMs = 0;
  constructor(
    private readonly confirmed: (coin: string) => CoreBook | undefined,
    private readonly now: () => number,
    private readonly wallTime: () => number = Date.now,
  ) {}

  /** Apply normalized mempool effects. The caller supplies order identity and cancellation resolution. */
  observe(delta: PendingLevel, ttlMs = 1000): void {
    const base = this.confirmed(delta.coin);
    if (!base || !Number.isFinite(ttlMs) || ttlMs <= 0 || !["A", "B"].includes(delta.side))
      throw new Error("Invalid prediction or missing confirmed base");
    this.book(delta.coin);
    const previous = this.predictions.get(delta.coin);
    const changes = [...(previous?.changes ?? []), { ...delta }];
    if (changes.length > 1024) throw new RangeError("Too many pending updates");
    const at = this.now();
    const book = project(base, changes);
    this.predictions.set(delta.coin, {
      book,
      changes,
      at,
      expires: Math.min(previous?.expires ?? Infinity, at + ttlMs),
    });
  }

  /** Accept a decoded [timestamp, transaction] split-client record. Ignore duplicates. */
  observeTransaction(record: unknown, symbol: (asset: number) => string | undefined): number {
    if (!Array.isArray(record) || record.length !== 2) return 0;
    const stamp = record[0];
    const time =
      typeof stamp === "number"
        ? stamp
        : typeof stamp === "string"
          ? Date.parse(/(Z|[+-]\d\d:\d\d)$/.test(stamp) ? stamp : `${stamp}Z`)
          : NaN;
    const age = this.wallTime() - time;
    if (!Number.isFinite(age) || age > 1000 || age < -1000) return 0;
    const tx = record[1] as { tx_hash?: string; signed_actions?: { action: unknown }[] };
    if (
      typeof tx?.tx_hash !== "string" ||
      !tx.tx_hash ||
      !Array.isArray(tx.signed_actions) ||
      this.transactions.has(tx.tx_hash)
    )
      return 0;
    if (this.transactions.size >= 4096) this.transactions.delete(this.transactions.values().next().value!);
    this.transactions.add(tx.tx_hash);
    let count = 0;
    for (const signed of tx.signed_actions) count += this.observeAction(signed?.action, symbol);
    return count;
  }

  /** Extract simple resting ALO orders from a decoded split-client order action. */
  observeAction(action: unknown, symbol: (asset: number) => string | undefined): number {
    const input = action as { type?: string; orders?: unknown[] };
    if (input?.type !== "order" || !Array.isArray(input.orders)) return 0;
    let applied = 0;
    for (const order of input.orders) {
      const item = order as {
        a: number;
        b: boolean;
        p: string;
        s: string;
        t?: { limit?: { tif: string } };
        r: boolean;
      };
      if (item?.t?.limit?.tif !== "Alo" || item.r || !Number.isSafeInteger(item.a) || typeof item.b !== "boolean")
        continue;
      const coin = symbol(item.a);
      if (!coin || !this.confirmed(coin)) continue;
      try {
        if (!units(item.s)) continue;
        this.observe({ coin, side: item.b ? "B" : "A", px: item.p, sizeDelta: item.s });
        applied++;
      } catch {
        /* Invalid or crossing ALO estimates cannot rest. */
      }
    }
    return applied;
  }

  book(coin: string): { confirmed: false; data: CoreBook; baseTime: number } | undefined {
    const prediction = this.predictions.get(coin);
    if (!prediction) return;
    if (this.now() >= prediction.expires || this.confirmed(coin)?.time !== prediction.book.time) {
      this.predictions.delete(coin);
      this.expired++;
      return;
    }
    return { confirmed: false as const, data: prediction.book, baseTime: prediction.book.time };
  }

  /** Compare only the predicted levels to avoid counting unrelated market movement. */
  reconcile(next: CoreBook): void {
    const prediction = this.predictions.get(next.coin);
    if (!prediction || next.time <= prediction.book.time || !this.book(next.coin)) return;
    this.predictions.delete(next.coin);
    const matches = prediction.changes.every(({ side, px }) => {
      const quantity = (book: CoreBook): bigint =>
        units(book.levels[side === "B" ? 0 : 1].find((level) => units(level.px) === units(px))?.sz ?? "0");
      return quantity(next) === quantity(prediction.book);
    });
    if (matches) this.matches++;
    else this.divergences++;
    this.leadMs += this.now() - prediction.at;
  }
  clear(): void {
    this.predictions.clear();
  }
  stats(): {
    matches: number;
    divergences: number;
    expired: number;
    accuracy: number | undefined;
    meanLeadMs: number | undefined;
  } {
    const total = this.matches + this.divergences;
    return {
      matches: this.matches,
      divergences: this.divergences,
      expired: this.expired,
      accuracy: total ? this.matches / total : undefined,
      meanLeadMs: total ? this.leadMs / total : undefined,
    };
  }
}
