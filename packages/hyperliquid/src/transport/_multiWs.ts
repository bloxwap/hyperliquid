/**
 * Multi-upstream WebSocket subscription transport with active-active racing and zero-gap
 * hot-standby failover.
 *
 * {@link MultiWebSocketTransport} subscribes across two or more {@link ISubscriptionTransport}
 * instances simultaneously (for example, an edge fan-out relay or commercial provider alongside
 * native `wss://api.hyperliquid.xyz/ws`):
 *
 * - On monotonic / uniquely keyed channels (`l2Book`, `bbo`, `trades`, `orderUpdates`, `userFills`,
 *   or any channel with a custom `dedup` extractor), it runs **active-active racing**: whichever
 *   upstream delivers first wins, and slower duplicates or stale updates are dropped.
 * - On unversioned state snapshots (`allMids`, `fastAssetCtxs`, `assetCtxs`, etc.), it runs
 *   **hot-standby**: every upstream stays subscribed and warm, only the active upstream delivers
 *   (so a lagging backup never overwrites newer prices), and cutover to a live backup takes 0 ms
 *   on error or stall.
 *
 * @module
 */

import { type ISubscription, type ISubscriptionTransport, TransportError } from "./_base.ts";
import { resolveRuntime, type Runtime } from "./runtime.ts";

/** Named subscription upstream entry for {@linkcode MultiWebSocketTransport}. */
export interface MultiWebSocketUpstream {
  /** Human-readable identifier surfaced in {@linkcode MultiWebSocketTransport.stats}. */
  name: string;
  /** Underlying subscription transport. */
  transport: ISubscriptionTransport;
}

/** Custom deduplication token returned by {@linkcode MultiWebSocketTransportOptions.dedup}. */
export type FrameDedupToken =
  { readonly kind: "monotonic"; readonly value: number } | { readonly kind: "id"; readonly value: string | number };

/** Configuration options for {@linkcode MultiWebSocketTransport}. */
export interface MultiWebSocketTransportOptions {
  /** Clock source used for standby stall detection (defaults to the platform runtime). */
  runtime?: Partial<Runtime>;
  /**
   * Delivery strategy across upstreams:
   * - `"auto"` (default): `"race"` on keyed/monotonic channels (`l2Book`, `bbo`, `trades`,
   *   `orderUpdates`, `userFills`, or when `dedup` is provided); `"standby"` on unversioned
   *   snapshot channels (`allMids`, `fastAssetCtxs`, `assetCtxs`, etc.).
   * - `"race"`: active-active racing on every channel.
   * - `"standby"`: hot-standby with instant cutover on every channel.
   */
  mode?: "auto" | "race" | "standby";
  /**
   * Milliseconds of silence from the active upstream in `"standby"` mode before a fresh frame from
   * a backup upstream triggers an immediate cutover. Set to `null` to cut over only on errors.
   *
   * Default: `3_000`
   */
  stallTimeoutMs?: number | null;
  /** Maximum unique event IDs retained per subscription for `trades`/`orderUpdates`/`userFills`. Default: `2_048`. */
  dedupCacheSize?: number;
  /**
   * Optional deduplication extractor for custom or future channels in `"auto"` / `"race"` mode.
   * Return a monotonic number or unique ID, or `undefined` to fall back to default handling.
   */
  dedup?: (channel: string, detail: unknown) => FrameDedupToken | undefined;
}

/** Point-in-time telemetry snapshot for one upstream inside {@linkcode MultiWebSocketTransport}. */
export interface MultiWebSocketUpstreamStats {
  /** Upstream name. */
  name: string;
  /** Total inbound frames received from this upstream. */
  framesReceived: number;
  /** Frames from this upstream delivered to downstream listeners. */
  framesDelivered: number;
  /** Frames from this upstream dropped as slower duplicates or standby backups. */
  duplicatesDropped: number;
  /** Number of times standby subscriptions cut over to this upstream. */
  cutoversTo: number;
  /** Number of currently active upstream subscriptions. */
  activeSubscriptions: number;
  /** Total upstream subscription failures observed. */
  errors: number;
}

interface UpstreamMetric {
  readonly name: string;
  readonly transport: ISubscriptionTransport;
  framesReceived: number;
  framesDelivered: number;
  duplicatesDropped: number;
  cutoversTo: number;
  activeSubscriptions: number;
  errors: number;
}

const BUILTIN_RACE_CHANNELS: ReadonlySet<string> = new Set(["l2Book", "bbo", "trades", "orderUpdates", "userFills"]);
/** Maximum permitted future clock skew for `l2Book`/`bbo` monotonic timestamps (ms). */
const MAX_FUTURE_SKEW_MS = 1_000;

/**
 * Active-active / hot-standby multi-upstream WebSocket subscription transport.
 *
 * @example Race an edge relay against native `wss://api.hyperliquid.xyz/ws`
 * ```ts
 * import { MultiWebSocketTransport, SubscriptionClient, WebSocketTransport } from "@bloxwap/hyperliquid";
 *
 * const multi = new MultiWebSocketTransport([
 *   { name: "edge", transport: new WebSocketTransport({ url: "wss://edge-relay.example.com/ws" }) },
 *   { name: "native", transport: new WebSocketTransport() },
 * ]);
 * const client = new SubscriptionClient({ transport: multi });
 * ```
 */
export class MultiWebSocketTransport implements ISubscriptionTransport {
  private readonly _upstreams: readonly UpstreamMetric[];
  private readonly _runtime: Runtime;
  private readonly _mode: "auto" | "race" | "standby";
  private readonly _stallTimeoutMs: number | null;
  private readonly _dedupCacheSize: number;
  private readonly _dedup: ((channel: string, detail: unknown) => FrameDedupToken | undefined) | undefined;

  constructor(
    upstreams: readonly (MultiWebSocketUpstream | ISubscriptionTransport)[],
    options?: MultiWebSocketTransportOptions,
  ) {
    if (upstreams.length === 0) {
      throw new TypeError("MultiWebSocketTransport requires at least one upstream");
    }
    this._upstreams = upstreams.map((entry, index) => {
      const config = isMultiWsConfig(entry) ? entry : { name: `ws-${index}`, transport: entry };
      if (!config.transport || typeof config.transport.subscribe !== "function") {
        throw new TypeError("MultiWebSocketTransport: each upstream must provide a valid transport");
      }
      return {
        name: config.name,
        transport: config.transport,
        framesReceived: 0,
        framesDelivered: 0,
        duplicatesDropped: 0,
        cutoversTo: 0,
        activeSubscriptions: 0,
        errors: 0,
      };
    });
    this._runtime = resolveRuntime(options?.runtime);
    this._mode = options?.mode ?? "auto";
    this._stallTimeoutMs = options?.stallTimeoutMs === undefined ? 3_000 : options.stallTimeoutMs;
    this._dedupCacheSize = options?.dedupCacheSize ?? 2_048;
    this._dedup = options?.dedup;
    if (!Number.isSafeInteger(this._dedupCacheSize) || this._dedupCacheSize < 1 || this._dedupCacheSize > 1_000_000) {
      throw new RangeError("MultiWebSocketTransport: dedupCacheSize must be an integer in [1, 1000000]");
    }
    if (this._stallTimeoutMs !== null && (!Number.isFinite(this._stallTimeoutMs) || this._stallTimeoutMs < 0)) {
      throw new RangeError("MultiWebSocketTransport: stallTimeoutMs must be null or a non-negative finite number");
    }
  }

  /** Returns a point-in-time delivery, deduplication, and cutover snapshot for every upstream. */
  stats(): MultiWebSocketUpstreamStats[] {
    return this._upstreams.map((u) => ({
      name: u.name,
      framesReceived: u.framesReceived,
      framesDelivered: u.framesDelivered,
      duplicatesDropped: u.duplicatesDropped,
      cutoversTo: u.cutoversTo,
      activeSubscriptions: u.activeSubscriptions,
      errors: u.errors,
    }));
  }

  /**
   * Subscribes across all configured upstreams in parallel and resolves as soon as the first
   * upstream confirms. Fails only if every upstream fails.
   */
  subscribe<T>(
    channel: string,
    payload: unknown,
    listener: (data: CustomEvent<T>) => void,
    options?: {
      signal?: AbortSignal;
      onError?: (error: TransportError) => void;
    },
  ): Promise<ISubscription> {
    if (options?.signal?.aborted) {
      return Promise.reject(new TransportError("Subscription aborted", { cause: options.signal.reason }));
    }

    const useRace =
      this._mode === "race" ||
      (this._mode === "auto" && (BUILTIN_RACE_CHANNELS.has(channel) || this._dedup !== undefined));
    const filter = useRace ? createRaceFilter<T>(channel, this._dedupCacheSize, this._dedup, this._runtime) : undefined;
    const count = this._upstreams.length;
    const handles: (ISubscription | undefined)[] = new Array(count);
    const live: boolean[] = new Array(count).fill(false);
    const lastFrameAt: number[] = new Array(count).fill(0);
    const failureController = new AbortController();

    let closed = false;
    let resolved = false;
    let pendingCount = count;
    let activeIndex = -1;
    let lastError: unknown;
    let unsubscribePromise: Promise<void> | undefined;

    const unsubscribe = (): Promise<void> => {
      if (unsubscribePromise !== undefined) return unsubscribePromise;
      closed = true;
      const tasks: Promise<void>[] = [];
      for (let i = 0; i < count; i++) {
        if (live[i]) {
          live[i] = false;
          this._upstreams[i]!.activeSubscriptions--;
        }
        const handle = handles[i];
        handles[i] = undefined;
        if (handle !== undefined) tasks.push(handle.unsubscribe());
      }
      unsubscribePromise = Promise.allSettled(tasks).then(() => {});
      return unsubscribePromise;
    };

    return new Promise<ISubscription>((resolve, reject) => {
      const failAll = (error: TransportError): void => {
        if (closed) return;
        closed = true;
        failureController.abort(error);
        options?.onError?.(error);
      };

      const checkAllDead = (error: unknown): void => {
        if (pendingCount > 0 || live.some(Boolean)) return;
        const transportError =
          error instanceof TransportError
            ? error
            : new TransportError("All WebSocket upstreams failed", { cause: error });
        if (!resolved) {
          closed = true;
          reject(transportError);
        } else {
          failAll(transportError);
        }
      };

      for (let i = 0; i < count; i++) {
        const upstream = this._upstreams[i]!;
        const onEvent = (event: CustomEvent<T>): void => {
          if (closed) return;
          upstream.framesReceived++;
          const now = this._runtime.monotonicNow();
          lastFrameAt[i] = now;

          if (filter !== undefined) {
            const out = filter(event);
            if (out === undefined) {
              upstream.duplicatesDropped++;
              return;
            }
            upstream.framesDelivered++;
            listener(out);
            return;
          }

          if (activeIndex === -1) {
            activeIndex = i;
          } else if (activeIndex !== i) {
            const activeAlive = live[activeIndex] === true;
            const activeStalled =
              this._stallTimeoutMs !== null && now - lastFrameAt[activeIndex]! >= this._stallTimeoutMs;
            if (!activeAlive || activeStalled) {
              activeIndex = i;
              upstream.cutoversTo++;
            } else {
              upstream.duplicatesDropped++;
              return;
            }
          }
          upstream.framesDelivered++;
          listener(event);
        };

        const onUpstreamError = (error: TransportError): void => {
          if (live[i]) {
            live[i] = false;
            upstream.activeSubscriptions--;
          }
          handles[i] = undefined;
          upstream.errors++;
          if (closed) return;
          if (filter === undefined && activeIndex === i) {
            const next = live.indexOf(true);
            if (next !== -1) {
              activeIndex = next;
              this._upstreams[next]!.cutoversTo++;
            }
          }
          checkAllDead(error);
        };

        upstream.transport
          .subscribe<T>(channel, payload, onEvent, { signal: options?.signal, onError: onUpstreamError })
          .then(
            (handle) => {
              pendingCount--;
              if (closed) {
                void handle.unsubscribe().catch(() => {});
                return;
              }
              handles[i] = handle;
              live[i] = true;
              upstream.activeSubscriptions++;
              if (activeIndex === -1) {
                activeIndex = i;
                lastFrameAt[i] = this._runtime.monotonicNow();
              }
              if (!resolved) {
                resolved = true;
                resolve({ failureSignal: failureController.signal, unsubscribe });
              }
            },
            (error: unknown) => {
              pendingCount--;
              upstream.errors++;
              lastError = error;
              if (!closed) checkAllDead(lastError);
            },
          );
      }
    });
  }
}

/** Fixed-capacity O(1) FIFO ring set for bounded event-ID deduplication. */
class BoundedIdSet {
  private readonly _set: Set<string | number> = new Set();
  private readonly _ring: (string | number | undefined)[];
  private _cursor = 0;

  constructor(capacity: number) {
    this._ring = new Array(capacity);
  }

  has(id: string | number): boolean {
    return this._set.has(id);
  }

  /** Inserts `id` and returns `true` if it was unseen; evicts the oldest entry when full. */
  add(id: string | number): boolean {
    if (this._set.has(id)) return false;
    const evicted = this._ring[this._cursor];
    if (evicted !== undefined) this._set.delete(evicted);
    this._ring[this._cursor] = id;
    this._cursor = (this._cursor + 1) % this._ring.length;
    this._set.add(id);
    return true;
  }
}

/** Creates a stateful per-subscription race filter for active-active deduplication. */
function createRaceFilter<T>(
  channel: string,
  cacheSize: number,
  customDedup: ((channel: string, detail: unknown) => FrameDedupToken | undefined) | undefined,
  runtime: Runtime,
): (event: CustomEvent<T>) => CustomEvent<T> | undefined {
  let lastMonotonic = Number.NEGATIVE_INFINITY;
  let seenIds: BoundedIdSet | undefined;
  let snapshotDelivered = false;
  const ids = (): BoundedIdSet => (seenIds ??= new BoundedIdSet(cacheSize));

  return (event: CustomEvent<T>): CustomEvent<T> | undefined => {
    const detail: unknown = event.detail;
    if (customDedup !== undefined) {
      const token = customDedup(channel, detail);
      if (token !== undefined) {
        if (token.kind === "monotonic") {
          if (!Number.isFinite(token.value) || token.value <= lastMonotonic) return undefined;
          lastMonotonic = token.value;
          return event;
        }
        return ids().add(token.value) ? event : undefined;
      }
    }

    if (channel === "l2Book" || channel === "bbo") {
      if (typeof detail === "object" && detail !== null && "time" in detail) {
        const time = (detail as { time?: unknown }).time;
        if (
          typeof time !== "number" ||
          !Number.isSafeInteger(time) ||
          time < 0 ||
          time > runtime.now() + MAX_FUTURE_SKEW_MS ||
          time <= lastMonotonic
        ) {
          return undefined;
        }
        lastMonotonic = time;
      }
      return event;
    }

    if (channel === "trades" && Array.isArray(detail)) {
      return filterArrayByKey(event, channel, detail, ids(), (item) =>
        typeof item === "object" && item !== null && typeof (item as { tid?: unknown }).tid === "number"
          ? (item as { tid: number }).tid
          : undefined,
      );
    }

    if (channel === "orderUpdates" && Array.isArray(detail)) {
      return filterArrayByKey(event, channel, detail, ids(), (item) => {
        if (typeof item !== "object" || item === null) return undefined;
        const entry = item as { order?: { oid?: unknown }; status?: unknown; statusTimestamp?: unknown };
        if (typeof entry.order?.oid !== "number" || typeof entry.status !== "string") return undefined;
        return `${entry.order.oid}:${entry.status}:${String(entry.statusTimestamp ?? "")}`;
      });
    }

    if (channel === "userFills" && typeof detail === "object" && detail !== null) {
      const fillsEvent = detail as { isSnapshot?: boolean; fills?: unknown };
      if (!Array.isArray(fillsEvent.fills)) return event;
      if (fillsEvent.isSnapshot) {
        if (snapshotDelivered) return undefined;
        snapshotDelivered = true;
        const set = ids();
        for (const fill of fillsEvent.fills) {
          if (typeof fill === "object" && fill !== null && typeof (fill as { tid?: unknown }).tid === "number") {
            set.add((fill as { tid: number }).tid);
          }
        }
        return event;
      }
      const filtered = filterItems(fillsEvent.fills, ids(), (fill) =>
        typeof fill === "object" && fill !== null && typeof (fill as { tid?: unknown }).tid === "number"
          ? (fill as { tid: number }).tid
          : undefined,
      );
      if (filtered === undefined) return undefined;
      if (filtered === fillsEvent.fills) return event;
      return new CustomEvent(channel, { detail: { ...fillsEvent, fills: filtered } as T });
    }

    return event;
  };
}

/**
 * Zero-copy fast-path array deduplicator: returns the original `event` when all items are unseen,
 * `undefined` when all items are already seen, and allocates a filtered event only on partial
 * batch overlap between upstreams.
 */
function filterArrayByKey<T>(
  event: CustomEvent<T>,
  channel: string,
  items: unknown[],
  seen: BoundedIdSet,
  keyOf: (item: unknown) => string | number | undefined,
): CustomEvent<T> | undefined {
  const filtered = filterItems(items, seen, keyOf);
  if (filtered === undefined) return undefined;
  if (filtered === items) return event;
  return new CustomEvent(channel, { detail: filtered as T });
}

function filterItems(
  items: unknown[],
  seen: BoundedIdSet,
  keyOf: (item: unknown) => string | number | undefined,
): unknown[] | undefined {
  let unseenCount = 0;
  for (let i = 0; i < items.length; i++) {
    const key = keyOf(items[i]);
    if (key === undefined || !seen.has(key)) unseenCount++;
  }
  if (unseenCount === 0) return undefined;
  if (unseenCount === items.length) {
    for (let i = 0; i < items.length; i++) {
      const key = keyOf(items[i]);
      if (key !== undefined) seen.add(key);
    }
    return items;
  }
  const out: unknown[] = [];
  for (let i = 0; i < items.length; i++) {
    const item = items[i];
    const key = keyOf(item);
    if (key === undefined || seen.add(key)) out.push(item);
  }
  return out;
}

function isMultiWsConfig(entry: MultiWebSocketUpstream | ISubscriptionTransport): entry is MultiWebSocketUpstream {
  return typeof entry === "object" && entry !== null && "transport" in entry;
}
