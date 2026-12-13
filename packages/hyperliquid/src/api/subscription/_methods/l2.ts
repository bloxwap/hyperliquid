import * as v from "valibot";

// ============================================================
// API Schemas
// ============================================================

/**
 * Subscription to L2 order book snapshot and incremental diff events for a specific asset.
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export const L2Request = /* @__PURE__ */ (() => {
  return v.object({
    /** Type of subscription. */
    type: v.literal("l2"),
    /** Asset symbol (e.g., BTC). */
    c: v.string(),
    /** Number of significant figures. */
    s: v.nullish(v.picklist([2, 3, 4, 5])),
    /** Mantissa for aggregation (if `s` is 5). */
    m: v.nullish(v.picklist([2, 5])),
  });
})();
export type L2Request = v.InferOutput<typeof L2Request>;

type L2SnapshotLevel = {
  /**
   * Price.
   * @pattern ^[0-9]+(\.[0-9]+)?$
   */
  px: string;
  /**
   * Total size.
   * @pattern ^[0-9]+(\.[0-9]+)?$
   */
  sz: string;
  /** Number of individual orders. */
  n: number;
};

/**
 * Initial L2 order book snapshot (up to 20 levels per side).
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export type L2Snapshot = {
  /** Asset symbol (e.g., BTC). */
  coin: string;
  /** Timestamp of the snapshot (in ms since epoch). */
  time: number;
  /** Bid and ask levels (index 0 = bids, index 1 = asks). */
  levels: [
    /** Bid levels. */
    bids: L2SnapshotLevel[],
    /** Ask levels. */
    asks: L2SnapshotLevel[],
  ];
  /**
   * Spread (only present when `s` is non-null).
   * @pattern ^[0-9]+(\.[0-9]+)?$
   */
  spread?: string;
};

/**
 * Added or updated price level in an L2 order book diff.
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export type L2LevelUpdate = {
  /**
   * Price.
   * @pattern ^[0-9]+(\.[0-9]+)?$
   */
  p: string;
  /**
   * Total size.
   * @pattern ^[0-9]+(\.[0-9]+)?$
   */
  s: string;
};

/**
 * Incremental L2 order book diff.
 *
 * Apply by removing the levels at the indexes in `r` (positions in the previous book), then adding
 * or replacing the levels in `l` by price. Diffs omit the per-level order count `n`.
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export type L2Diff = {
  /** Asset symbol (e.g., BTC). */
  c: string;
  /** Timestamp of the diff (in ms since epoch). */
  t: number;
  /** Added or changed bid and ask levels (index 0 = bids, index 1 = asks). */
  l: [
    /** Added or changed bid levels. */
    bids: L2LevelUpdate[],
    /** Added or changed ask levels. */
    asks: L2LevelUpdate[],
  ];
  /** Indexes of removed bid and ask levels in the previous book (index 0 = bids, index 1 = asks). */
  r: [
    /** Indexes of removed bid levels. */
    bids: number[],
    /** Indexes of removed ask levels. */
    asks: number[],
  ];
  /**
   * Spread (only present when `s` is non-null).
   * @pattern ^[0-9]+(\.[0-9]+)?$
   */
  s?: string;
};

/**
 * Event of an L2 order book stream: an initial snapshot (`s`) followed by incremental diffs (`u`).
 *
 * Compressed diffs (`{ c: string }`) are decompressed transparently and delivered in the `{ u: L2Diff }` form.
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export type L2Event =
  | {
      /** Initial order book snapshot (up to 20 levels per side). */
      s: L2Snapshot;
    }
  | {
      /** Incremental order book diff (decompressed transparently when sent compressed). */
      u: L2Diff;
    };

// ============================================================
// Execution Logic
// ============================================================

import { parse } from "../../../_base.ts";
import type { ISubscription, ISubscriptionTransport, TransportError } from "../../../transport/mod.ts";
import { canDecompressSync, decompressJson, decompressJsonSync } from "./_base/_decompress.ts";
import { ON_TRACKED_UNSUBSCRIBE, subscriptionTransportIdentity } from "./_base/_identity.ts";
import type { SubscriptionConfig, SubscriptionOptions } from "./_base/mod.ts";

/** Request parameters for the {@linkcode l2} function. */
export type L2Parameters = Omit<v.InferInput<typeof L2Request>, "type">;

/**
 * Subscribe to L2 order book snapshot and incremental diff updates for a specific asset.
 *
 * @param config General configuration for Subscription API subscriptions.
 * @param params Parameters specific to the API subscription.
 * @param listener A callback function to be called when the event is received.
 * @param options Options to control the subscription lifecycle.
 * @return A request-promise that resolves with a {@link ISubscription} object to manage the subscription lifecycle.
 *
 * @throws {ValidationError} When the request parameters fail validation (before sending).
 * @throws {TransportError} When the transport layer throws an error.
 *
 * @example
 * ```ts
 * import { WebSocketTransport } from "@bloxwap/hyperliquid";
 * import { l2 } from "@bloxwap/hyperliquid/api/subscription";
 *
 * const transport = new WebSocketTransport();
 *
 * const sub = await l2(
 *   { transport },
 *   { c: "ETH" },
 *   (data) => console.log(data),
 * );
 * ```
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export function l2(
  config: SubscriptionConfig,
  params: L2Parameters,
  listener: (data: L2Event) => void,
  options?: SubscriptionOptions,
): Promise<ISubscription> {
  const payload = parse(L2Request, {
    type: "l2",
    ...params,
    s: params.s ?? null,
    m: params.m ?? null,
  });
  const identity = subscriptionTransportIdentity(config.transport);
  let decoder = DECODERS.get(identity);
  if (decoder === undefined) {
    decoder = createTransportDecoder();
    DECODERS.set(identity, decoder);
  }
  const slotKey = JSON.stringify([payload.c, payload.s, payload.m]);
  const slot = decoder.acquireSlot(slotKey, payload.c);
  const recipient: Recipient = { listener, active: true, onDecodeError: options?.onDecodeError };
  slot.add(recipient);

  let failureSignal: AbortSignal | undefined;
  const retire = (): void => {
    if (!recipient.active) return;
    recipient.active = false;
    slot.delete(recipient);
    options?.signal?.removeEventListener("abort", retire);
    failureSignal?.removeEventListener("abort", retire);
  };
  options?.signal?.addEventListener("abort", retire, { once: true });
  if (options?.signal?.aborted) retire();

  const subscribeOptions = {
    ...options,
    [ON_TRACKED_UNSUBSCRIBE]: retire,
    onError: (error: TransportError): void => {
      retire();
      options?.onError?.(error);
    },
  };
  try {
    // Each distinct (c, s, m) subscription owns one listener identity on the transport so
    // unsubscribing one coin never detaches another coin's listener, while callers sharing the
    // same subscription share one event registration and sibling coins share compressed decoding.
    return config.transport.subscribe<RawL2Frame>(payload.type, payload, slot.onFrame, subscribeOptions).then(
      (subscription) => {
        failureSignal = subscription.failureSignal;
        failureSignal?.addEventListener("abort", retire, { once: true });
        if (failureSignal?.aborted) retire();
        return {
          failureSignal,
          unsubscribe: (): Promise<void> => {
            retire();
            return subscription.unsubscribe();
          },
        };
      },
      (error) => {
        retire();
        throw error;
      },
    );
  } catch (error) {
    retire();
    throw error;
  }
}

/** Raw wire frame delivered on the `l2` channel. */
type RawL2Frame = { s: L2Snapshot } | { u: L2Diff } | { c: string };

/** A local caller whose lease is independent of the shared decode queue. */
interface Recipient {
  onDecodeError?: (error: unknown) => void;
  listener: (data: L2Event) => void;
  active: boolean;
}

type DecodedCompressed = { ok: true; diff: L2Diff; coin: string } | { ok: false; error: unknown };

/** Lazy per-frame decode state shared across all `l2` slots on one transport seeing the same frame. */
interface CompressedEntry {
  readonly data: string;
  result?: DecodedCompressed;
  promise?: Promise<DecodedCompressed>;
}

type QueuedItem =
  | { kind: "c"; entry: CompressedEntry; targets: Recipient | Recipient[] }
  | { kind: "s"; event: { s: L2Snapshot }; targets: Recipient | Recipient[] }
  | { kind: "u"; event: { u: L2Diff }; targets: Recipient | Recipient[] };

interface SubscriptionSlot {
  add(recipient: Recipient): void;
  delete(recipient: Recipient): void;
  onFrame: (event: CustomEvent<RawL2Frame>) => void;
}

interface TransportDecoder {
  acquireSlot(key: string, coin: string): SubscriptionSlot;
}

/** Weak transport ownership: decoders never retain unrelated or discarded transports. */
const DECODERS = new WeakMap<ISubscriptionTransport, TransportDecoder>();
/** Logged for a nonterminal corrupt frame or throwing listener. */
const DELIVERY_FAILED = "l2: failed to deliver an event, continuing with the next one:";

function createTransportDecoder(): TransportDecoder {
  const slots = new Map<string, SubscriptionSlot>();
  /** Number of active `(c, s, m)` slots per coin; >1 forces cloning so sibling slots stay isolated. */
  const coinSlots = new Map<string, number>();

  // Single-frame memo so compressed `{ c: string }` frames broadcast across N coin slots on the
  // same transport are decompressed once instead of N times. Tracking which slots have already seen
  // `memoRaw` lets a test re-emit the same object reference without hitting a stale cache entry.
  let memoRaw: object | undefined;
  let memoEntry: CompressedEntry | undefined;
  let memoFirstSlot: SubscriptionSlot | undefined;
  let memoOtherSlots: Set<SubscriptionSlot> | undefined;

  const entryFor = (raw: { c: string }, slot: SubscriptionSlot): CompressedEntry => {
    if (raw === memoRaw && memoEntry !== undefined && memoFirstSlot !== slot && !memoOtherSlots?.has(slot)) {
      (memoOtherSlots ??= new Set()).add(slot);
      return memoEntry;
    }
    memoRaw = raw;
    memoFirstSlot = slot;
    memoOtherSlots = undefined;
    memoEntry = { data: raw.c };
    return memoEntry;
  };

  const releaseSlot = (key: string, coin: string, slot: SubscriptionSlot): void => {
    slots.delete(key);
    const remaining = coinSlots.get(coin)! - 1;
    if (remaining === 0) coinSlots.delete(coin);
    else coinSlots.set(coin, remaining);
    memoOtherSlots?.delete(slot);
    if (slots.size === 0) {
      memoRaw = undefined;
      memoEntry = undefined;
      memoFirstSlot = undefined;
      memoOtherSlots = undefined;
    }
  };

  const isSharedCoin = (coin: string): boolean => (coinSlots.get(coin) ?? 0) > 1;

  const deliverCompressed = (decoded: DecodedCompressed, coin: string, targets: Recipient | Recipient[]): void => {
    if (!decoded.ok) {
      notifyDecodeError(targets, decoded.error);
      return;
    }
    if (decoded.coin !== coin) return;
    fanOut({ u: decoded.diff }, targets, isSharedCoin(coin));
  };

  return {
    acquireSlot(key: string, coin: string): SubscriptionSlot {
      const existing = slots.get(key);
      if (existing !== undefined) return existing;

      const recipients = new Set<Recipient>();
      let sole: Recipient | undefined;
      // Flat FIFO drained by a single async loop so interleaved snapshots, uncompressed diffs,
      // and async-decompressed diffs stay strictly in arrival order per subscription.
      const pending: (QueuedItem | undefined)[] = [];
      let head = 0;
      let draining = false;

      const drain = async (): Promise<void> => {
        try {
          while (head < pending.length) {
            const item = pending[head]!;
            pending[head++] = undefined;
            if (head === pending.length) {
              pending.length = 0;
              head = 0;
            } else if (head >= 64) {
              pending.splice(0, head);
              head = 0;
            }
            // Retired leases must not spend decompression/parse work ahead of live queued frames.
            if (!hasActiveRecipient(item.targets)) continue;
            if (item.kind === "c") {
              deliverCompressed(await decodeAsyncEntry(item.entry), coin, item.targets);
            } else {
              fanOut(item.event, item.targets, isSharedCoin(coin));
            }
          }
        } finally {
          draining = false;
        }
      };

      const slot: SubscriptionSlot = {
        add(recipient: Recipient): void {
          recipients.add(recipient);
          sole = recipients.size === 1 ? recipient : undefined;
        },
        delete(recipient: Recipient): void {
          recipients.delete(recipient);
          sole = recipients.size === 1 ? recipients.values().next().value : undefined;
          if (recipients.size === 0) {
            pending.length = 0;
            head = 0;
            releaseSlot(key, coin, slot);
          }
        },
        onFrame: (event: CustomEvent<RawL2Frame>): void => {
          // Capture the recycled shell and current leases synchronously. Later subscribers must
          // not receive old queued frames, and retiring a lease suppresses its pending delivery.
          const count = recipients.size;
          if (count === 0) return;
          const raw = event.detail;
          if (typeof raw !== "object" || raw === null) return;
          const targets = count === 1 ? sole! : [...recipients];

          if ("c" in raw && typeof raw.c === "string") {
            const entry = entryFor(raw, slot);
            if (canDecompressSync() && !draining) {
              deliverCompressed(decodeSyncEntry(entry), coin, targets);
              return;
            }
            pending.push({ kind: "c", entry, targets });
          } else if ("s" in raw && typeof raw.s === "object" && raw.s !== null) {
            if (raw.s.coin !== coin) return;
            if (!draining) {
              fanOut(raw, targets, isSharedCoin(coin));
              return;
            }
            pending.push({ kind: "s", event: raw, targets });
          } else if ("u" in raw && typeof raw.u === "object" && raw.u !== null) {
            if (raw.u.c !== coin) return;
            if (!draining) {
              fanOut(raw, targets, isSharedCoin(coin));
              return;
            }
            pending.push({ kind: "u", event: raw, targets });
          } else {
            return;
          }

          if (!draining) {
            draining = true;
            // Defer the first pop by one microtask so same-turn unsubscribe/abort/close retires
            // queued frames before decompression starts.
            queueMicrotask(() => void drain());
          }
        },
      };

      slots.set(key, slot);
      coinSlots.set(coin, (coinSlots.get(coin) ?? 0) + 1);
      return slot;
    },
  };
}

function parseL2Diff(value: unknown): L2Diff {
  if (typeof value !== "object" || value === null || typeof (value as { c?: unknown }).c !== "string") {
    throw new Error("Invalid l2 diff payload");
  }
  return value as L2Diff;
}

function decodeSyncEntry(entry: CompressedEntry): DecodedCompressed {
  if (entry.result !== undefined) return entry.result;
  try {
    const diff = parseL2Diff(decompressJsonSync<unknown>(entry.data));
    return (entry.result = { ok: true, diff, coin: diff.c });
  } catch (error) {
    console.error(DELIVERY_FAILED, error);
    return (entry.result = { ok: false, error });
  }
}

function decodeAsyncEntry(entry: CompressedEntry): Promise<DecodedCompressed> {
  return (entry.promise ??= decompressJson<unknown>(entry.data)
    .then((parsed): DecodedCompressed => {
      const diff = parseL2Diff(parsed);
      return { ok: true, diff, coin: diff.c };
    })
    .catch((error): DecodedCompressed => {
      console.error(DELIVERY_FAILED, error);
      return { ok: false, error };
    }));
}

function cloneSnapshot(s: L2Snapshot): L2Snapshot {
  const bids = s.levels[0];
  const asks = s.levels[1];
  const bidsCopy = new Array<L2SnapshotLevel>(bids.length);
  for (let i = 0; i < bids.length; i++) {
    const lvl = bids[i]!;
    bidsCopy[i] = { px: lvl.px, sz: lvl.sz, n: lvl.n };
  }
  const asksCopy = new Array<L2SnapshotLevel>(asks.length);
  for (let i = 0; i < asks.length; i++) {
    const lvl = asks[i]!;
    asksCopy[i] = { px: lvl.px, sz: lvl.sz, n: lvl.n };
  }
  return s.spread === undefined
    ? { coin: s.coin, time: s.time, levels: [bidsCopy, asksCopy] }
    : { coin: s.coin, time: s.time, levels: [bidsCopy, asksCopy], spread: s.spread };
}

function cloneDiff(d: L2Diff): L2Diff {
  const bids = d.l[0];
  const asks = d.l[1];
  const bidsCopy = new Array<L2LevelUpdate>(bids.length);
  for (let i = 0; i < bids.length; i++) {
    const lvl = bids[i]!;
    bidsCopy[i] = { p: lvl.p, s: lvl.s };
  }
  const asksCopy = new Array<L2LevelUpdate>(asks.length);
  for (let i = 0; i < asks.length; i++) {
    const lvl = asks[i]!;
    asksCopy[i] = { p: lvl.p, s: lvl.s };
  }
  const rBids = d.r[0].slice();
  const rAsks = d.r[1].slice();
  return d.s === undefined
    ? { c: d.c, t: d.t, l: [bidsCopy, asksCopy], r: [rBids, rAsks] }
    : { c: d.c, t: d.t, l: [bidsCopy, asksCopy], r: [rBids, rAsks], s: d.s };
}

function cloneEvent(event: L2Event): L2Event {
  return "s" in event ? { s: cloneSnapshot(event.s) } : { u: cloneDiff(event.u) };
}

/**
 * Deliver an event once per recipient, retaining mutable isolation: multiple callers (or
 * sibling subscriptions on the same coin) receive independent copies, while a sole caller uses
 * the parsed object directly.
 */
function fanOut(event: L2Event, targets: Recipient | Recipient[], cloneAll: boolean): void {
  if (!Array.isArray(targets)) {
    if (!targets.active) return;
    invoke(targets, cloneAll ? cloneEvent(event) : event);
    return;
  }
  let last = targets.length - 1;
  for (let index = 0; index <= last; index++) {
    while (last > index && !targets[last]!.active) last--;
    const recipient = targets[index]!;
    if (!recipient.active) continue;
    if (index === last && !cloneAll) {
      invoke(recipient, event);
      break;
    }
    invoke(recipient, cloneEvent(event));
  }
}

/** Whether a captured delivery still has a live lease before queued decoding begins. */
function hasActiveRecipient(targets: Recipient | Recipient[]): boolean {
  if (!Array.isArray(targets)) return targets.active;
  for (const recipient of targets) if (recipient.active) return true;
  return false;
}

function invoke(recipient: Recipient, data: L2Event): void {
  try {
    recipient.listener(data);
  } catch (error) {
    console.error(DELIVERY_FAILED, error);
  }
}

function notifyDecodeError(targets: Recipient | Recipient[], error: unknown): void {
  for (const target of Array.isArray(targets) ? targets : [targets]) {
    if (target.active) {
      try {
        target.onDecodeError?.(error);
      } catch (cause) {
        console.error(DELIVERY_FAILED, cause);
      }
    }
  }
}
