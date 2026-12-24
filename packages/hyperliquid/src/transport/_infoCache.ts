/**
 * Opt-in TTL cache for slow-changing Info API endpoints.
 *
 * {@link InfoCacheTransport} wraps any {@link IRequestTransport} — HTTP or WebSocket — and answers
 * repeated requests to a conservative allowlist of slow-changing info endpoints (`meta`, `spotMeta`,
 * `allPerpMetas`, `perpDexs`, `marginTable`, `tokenDetails`, `outcomeMeta`, `outcomeTemplates`)
 * from an in-memory cache instead of the network. Everything else — user state, order books,
 * `exchange` and `explorer` requests — passes straight through, unless in-flight coalescing is
 * enabled for it ({@linkcode InfoCacheOptions.coalesce}): then concurrent identical info requests
 * share one network round trip, and nothing is kept once it settles. The wrapper is strictly
 * opt-in: without it, behavior is byte-for-byte the default.
 *
 * ```text
 * InfoCacheTransport.request():
 *   endpoint !== "info" or type not allowlisted ─► inner transport (no cache, no overhead)
 *   allowlisted ─► key = type + sorted params
 *     ├─ fresh entry ─► cached promise (response deep-frozen once, when it arrives)
 *     └─ miss/expired ─► inner transport ─► cache promise (TTL from dispatch)
 *                        ├─ resolves ─► frozen, then served until expiry
 *                        └─ rejects ─► evicted (next call retries)
 *   coalesced type ─► key = type + sorted params
 *     ├─ identical request in flight ─► join it (own signal only detaches this caller)
 *     └─ none ─► inner transport ─► shared until it settles, then forgotten
 * ```
 *
 * @module
 */

import type { IRequestTransport } from "./_base.ts";
import { resolveRuntime, type Runtime } from "./runtime.ts";

/**
 * Info request types whose responses {@linkcode InfoCacheTransport} may cache.
 *
 * The allowlist is deliberately conservative — every type on it returns deployment- or
 * listing-driven data that changes rarely and never within seconds:
 *
 * - `meta` — perp universe and margin tables (per DEX; the `dex` param is part of the cache key).
 * - `spotMeta` — spot token/pair universe.
 * - `allPerpMetas` — perp metas across all DEXs.
 * - `perpDexs` — builder DEX registry.
 * - `marginTable` — margin tiers per table `id` (and `dex`); both params are part of the key.
 * - `tokenDetails` — genesis/deployer metadata per `tokenId`; static after deploy.
 * - `outcomeMeta` — prediction-market outcome/question metadata.
 * - `outcomeTemplates` — outcome deployer templates.
 *
 * Deliberately NOT cached: `metaAndAssetCtxs`/`spotMetaAndAssetCtxs` (asset contexts carry live
 * prices and funding), `exchangeStatus`, `validatorSummaries`, `perpDeployAuctionStatus`, and every
 * user-state or order-book endpoint — staleness there is either wrong data or a trading hazard.
 */
export type InfoCacheableRequestType =
  | "meta"
  | "spotMeta"
  | "allPerpMetas"
  | "perpDexs"
  | "marginTable"
  | "tokenDetails"
  | "outcomeMeta"
  | "outcomeTemplates";

/** Configuration options for {@linkcode InfoCacheTransport}. */
export interface InfoCacheOptions {
  /**
   * Clock overrides for expiry, which reads {@linkcode Runtime.monotonicNow}. Missing members fall
   * back to the platform; resolved once at construction.
   */
  runtime?: Partial<Runtime>;
  /**
   * Time-to-live in ms applied to every allowlisted endpoint unless overridden in
   * {@linkcode InfoCacheOptions.ttlByType}. Must be a non-negative number; `Infinity` caches
   * forever (until {@linkcode InfoCacheTransport.clear}); `0` effectively disables caching.
   *
   * Metadata changes are listing- or deployment-driven — rare, but unannounced — so the useful
   * band is seconds to minutes, not hours. As a guide: `meta`/`spotMeta`/`allPerpMetas`/
   * `outcomeMeta` sit well at 30 s – 5 min; `marginTable`, `perpDexs`, `tokenDetails` and
   * `outcomeTemplates` are near-static and tolerate 5 – 10 min or more.
   *
   * Default: `60_000` (1 minute)
   */
  ttl?: number;
  /**
   * Per-endpoint TTL overrides in ms, keyed by info request type; falls back to
   * {@linkcode InfoCacheOptions.ttl} for types not listed.
   *
   * Default: `{}` (every allowlisted endpoint uses `ttl`)
   *
   * @example
   * ```ts
   * const transport = new InfoCacheTransport(new HttpTransport(), {
   *   ttl: 30_000, // meta family refreshes often
   *   ttlByType: { marginTable: 600_000, tokenDetails: 600_000 }, // near-static tables
   * });
   * ```
   */
  ttlByType?: Partial<Record<InfoCacheableRequestType, number>>;
  /**
   * Maximum number of cached entries. Entries are keyed by request type AND params, so
   * param-distinct calls (`tokenDetails` over many token IDs, `marginTable` over many tables)
   * accumulate; beyond the limit the wrapper first drops expired entries, then the oldest ones.
   * Must be a positive integer.
   *
   * Default: `1000`
   */
  maxSize?: number;
  /**
   * Info request types whose concurrent identical requests share one in-flight network request,
   * or `true` for every info request type. Nothing is cached: the shared request is forgotten as
   * soon as it settles, so the next call always refetches. Types on the TTL allowlist
   * ({@linkcode InfoCacheableRequestType}) keep their TTL caching, which already shares in-flight
   * requests.
   *
   * Useful when several parts of a process poll the same data (`l2Book`, `allMids`,
   * `clearinghouseState`, …) independently: each duplicate that joins a request already in
   * flight saves a full round trip and the request's weight against the rate limit.
   *
   * Every caller receives the same response object, and that object is deep-frozen before
   * anyone observes it. Mutating it throws; copy it before editing. Unlike the TTL
   * cache, a caller's abort signal only detaches that caller (its promise rejects with the
   * signal's reason); the shared request itself is aborted only when every caller waiting on it
   * has aborted, and never while a caller without a signal is waiting.
   *
   * Default: `false` (no coalescing beyond the TTL allowlist)
   *
   * @example
   * ```ts
   * const transport = new InfoCacheTransport(new HttpTransport(), {
   *   coalesce: ["l2Book", "allMids", "clearinghouseState"],
   * });
   * ```
   */
  coalesce?: boolean | readonly string[];
}

/** One cached response: the in-flight or settled promise plus its expiry. */
interface CacheEntry {
  key: string;
  /** Index in the expiry heap; -1 for unindexed entries (including infinite TTLs). */
  expiryIndex: number;
  previous?: CacheEntry;
  next?: CacheEntry;
  promise: Promise<unknown>;
  expiresAt: number;
}

/** One coalesced request still in flight, shared by every identical concurrent call. */
interface InFlightEntry {
  promise: Promise<unknown>;
  /** Aborts the shared request; used only once every waiter has aborted. */
  controller: AbortController;
  /** Waiters that can still abort (they passed a signal and have not aborted yet). */
  abortable: number;
  /** Set once a waiter without a signal joins: the request must then run to completion. */
  pinned: boolean;
}

/**
 * Opt-in caching wrapper around any {@linkcode IRequestTransport}, TTL-caching the slow-changing
 * info endpoints listed in {@linkcode InfoCacheableRequestType}.
 *
 * Cache keys incorporate the full request payload (params sorted), so e.g. `marginTable` with
 * different `id`/`dex` values never collide. Concurrent identical calls share one in-flight
 * request; note that the first caller's abort signal drives that shared request, so aborting it
 * rejects every waiter and evicts the entry (the next call simply refetches). A rejected request
 * is never served from cache. Cached responses ignore later callers' signals — a hit needs no
 * network at all.
 *
 * Cached and coalesced responses are deep-frozen once, when the shared request resolves, and
 * then handed out by reference. A hit does not copy or walk the payload. `SymbolConverter`
 * reads perpetual asset ids from the array order of `meta().universe` on that shared object, so
 * an in-place sort used to remap ids for every later converter (and for `ExchangeClient`) until
 * the entry expired. Mutation now throws instead. Copy a response before sorting it for display.
 *
 * The wrapper implements only {@linkcode IRequestTransport}: wrapping a `WebSocketTransport`
 * hides its subscription interface, so pass the raw WebSocket transport to `SubscriptionClient`
 * and the wrapped one to `InfoClient`.
 *
 * Note on `SymbolConverter`: it fetches `meta` (or `allPerpMetas`)/`spotMeta`/`perpDexs`/`outcomeMeta` through
 * whatever transport it is given. If that transport is an `InfoCacheTransport`, `reload()`
 * serves cached data within the TTL — give the converter its own unwrapped transport, or call
 * {@linkcode clear} first, when a reload must see fresh listings.
 *
 * @example
 * ```ts
 * import { HttpTransport, InfoCacheTransport, InfoClient } from "@bloxwap/hyperliquid";
 *
 * const transport = new InfoCacheTransport(new HttpTransport(), {
 *   ttl: 60_000, // default; override per endpoint via ttlByType
 * });
 * const client = new InfoClient({ transport });
 *
 * await client.meta(); // hits the network
 * await client.meta(); // served from cache
 * ```
 */
export class InfoCacheTransport<E extends "info" | "exchange" | "explorer" = "info" | "exchange">
  implements IRequestTransport<E>
{
  /** The wrapped transport every uncached request is delegated to. */
  readonly inner: IRequestTransport<E>;
  /** Default TTL in ms. */
  private readonly _ttl: number;
  /** Per-type TTL overrides in ms. */
  private readonly _ttlByType: Partial<Record<InfoCacheableRequestType, number>>;
  /** Maximum number of cached entries before eviction. */
  private readonly _maxSize: number;
  /** Cached responses keyed by type + sorted params, in insertion order (oldest first). */
  private readonly _entries = new Map<string, CacheEntry>();
  /** One indexed node per finite-expiry entry; no stale/tombstone accumulation. */
  private readonly _expiry: CacheEntry[] = [];
  /** Intrusive insertion-order list avoids rescanning Map iterator tombstones on eviction. */
  private _oldest: CacheEntry | undefined;
  private _newest: CacheEntry | undefined;
  /** Info types to coalesce: `true` for all, a set for a list, `undefined` when disabled. */
  private readonly _coalesce: true | ReadonlySet<string> | undefined;
  /** Coalesced requests still in flight, keyed like {@linkcode _entries}. */
  private readonly _inFlight = new Map<string, InFlightEntry>();
  /** Clock resolved once at construction; expiry reads its monotonic time. */
  private readonly _runtime: Runtime;

  /**
   * Creates a caching wrapper around `inner`.
   *
   * @param inner The transport to delegate uncached requests and cache misses to.
   * @param options Cache configuration. See {@link InfoCacheOptions}.
   */
  constructor(inner: IRequestTransport<E>, options?: InfoCacheOptions) {
    this._runtime = resolveRuntime(options?.runtime);
    const { ttl = 60_000, ttlByType = {}, maxSize = 1000, coalesce = false } = options ?? {};
    if (
      typeof ttl !== "number" ||
      Number.isNaN(ttl) ||
      ttl < 0 ||
      Object.values(ttlByType).some((t) => t !== undefined && (typeof t !== "number" || Number.isNaN(t) || t < 0))
    ) {
      throw new RangeError("InfoCacheTransport: ttl values must be non-negative numbers");
    }
    if (!Number.isSafeInteger(maxSize) || maxSize < 1) {
      throw new RangeError(`InfoCacheTransport: maxSize must be a positive integer (got ${maxSize})`);
    }
    if (typeof coalesce !== "boolean" && !(Array.isArray(coalesce) && coalesce.every((t) => typeof t === "string"))) {
      throw new TypeError("InfoCacheTransport: coalesce must be a boolean or an array of info request types");
    }
    this.inner = inner;
    this._ttl = ttl;
    this._ttlByType = ttlByType;
    this._maxSize = maxSize;
    this._coalesce =
      coalesce === true ? true : coalesce === false || coalesce.length === 0 ? undefined : new Set(coalesce);
  }

  /** Indicates this transport uses testnet endpoint(s) — mirrors the wrapped transport. */
  get isTestnet(): boolean {
    return this.inner.isTestnet;
  }

  /**
   * Sends a request, answering allowlisted info requests from the cache while fresh.
   *
   * @param endpoint The API endpoint to send the request to.
   * @param payload The payload to send with the request.
   * @param signal {@link https://developer.mozilla.org/en-US/docs/Web/API/AbortSignal | AbortSignal} to cancel the request.
   * @return A promise that resolves with the parsed response payload.
   */
  request<T>(endpoint: E, payload: unknown, signal?: AbortSignal): Promise<T> {
    const type = endpoint === "info" ? cacheableType(payload) : undefined;
    if (type === undefined) {
      if (endpoint === "info" && this._coalesce !== undefined && this._shouldCoalesce(payload)) {
        return this._coalesced<T>(endpoint, payload as Record<string, unknown>, signal);
      }
      return this.inner.request<T>(endpoint, payload, signal);
    }

    const key = tryStableKey(payload as Record<string, unknown>);
    if (key === undefined) return this.inner.request<T>(endpoint, payload, signal);
    const now = this._runtime.monotonicNow();
    const hit = this._entries.get(key);
    if (hit !== undefined && hit.expiresAt > now) return hit.promise as Promise<T>;

    // Cache the in-flight promise itself, so concurrent identical calls share one request. The
    // TTL runs from dispatch: a response is served until `ttl` after its request started, and a
    // rejection evicts the entry (guarded against evicting a newer entry for the same key).
    // The freeze runs once, inside this promise, before any caller observes the value. Hits
    // return the promise as stored and do not walk the payload again.
    const promise = this.inner.request<T>(endpoint, payload, signal).then(freezeResponse);
    const entry: CacheEntry = { key, expiryIndex: -1, promise, expiresAt: now + (this._ttlByType[type] ?? this._ttl) };
    this._removeEntry(key); // re-insert so eviction order tracks recency
    this._evict(now);
    this._entries.set(key, entry);
    entry.previous = this._newest;
    if (this._newest !== undefined) this._newest.next = entry;
    else this._oldest = entry;
    this._newest = entry;
    this._indexExpiry(entry);
    promise.catch(() => {
      if (this._entries.get(key) === entry) this._removeEntry(key);
    });
    return promise;
  }

  /**
   * Drops every cached entry; the next call to any allowlisted endpoint refetches. Coalesced
   * requests already in flight still settle for the callers waiting on them, but later calls no
   * longer join them.
   */
  clear(): void {
    for (const entry of this._entries.values()) {
      entry.previous = entry.next = undefined;
      entry.expiryIndex = -1;
    }
    this._entries.clear();
    this._expiry.length = 0;
    this._oldest = this._newest = undefined;
    this._inFlight.clear();
  }

  /** Whether `payload` names an info request type enabled by {@linkcode InfoCacheOptions.coalesce}. */
  private _shouldCoalesce(payload: unknown): boolean {
    if (typeof payload !== "object" || payload === null) return false;
    const type = (payload as Record<string, unknown>).type;
    return typeof type === "string" && (this._coalesce === true || (this._coalesce as ReadonlySet<string>).has(type));
  }

  /** Sends `payload` once for every identical concurrent call; see {@linkcode InfoCacheOptions.coalesce}. */
  private _coalesced<T>(endpoint: E, payload: Record<string, unknown>, signal: AbortSignal | undefined): Promise<T> {
    // An already-aborted caller neither starts nor joins a request.
    if (signal?.aborted) return Promise.reject(signal.reason);

    const key = tryStableKey(payload);
    if (key === undefined) return this.inner.request<T>(endpoint, payload, signal);
    let entry = this._inFlight.get(key);
    if (entry === undefined) {
      const controller = new AbortController();
      const created: InFlightEntry = {
        promise: this.inner.request<T>(endpoint, payload, controller.signal).then(freezeResponse),
        controller,
        abortable: 0,
        pinned: false,
      };
      const forget = (): void => {
        if (this._inFlight.get(key) === created) this._inFlight.delete(key);
      };
      created.promise.then(forget, forget);
      this._inFlight.set(key, created);
      entry = created;
    }

    if (signal === undefined) {
      entry.pinned = true;
      return entry.promise as Promise<T>;
    }

    const joined = entry;
    joined.abortable++;
    return new Promise<T>((resolve, reject) => {
      const onAbort = (): void => {
        reject(signal.reason);
        joined.abortable--;
        if (!joined.pinned && joined.abortable === 0) {
          // Nobody is left waiting: abort the shared request, and stop later calls joining it.
          if (this._inFlight.get(key) === joined) this._inFlight.delete(key);
          joined.controller.abort(signal.reason);
        }
      };
      signal.addEventListener("abort", onAbort, { once: true });
      (joined.promise as Promise<T>).then(
        (value) => {
          signal.removeEventListener("abort", onAbort);
          resolve(value);
        },
        (error: unknown) => {
          signal.removeEventListener("abort", onAbort);
          reject(error);
        },
      );
    });
  }

  /** Makes room with O(log maxSize) expiry discovery, then oldest-entry fallback. */
  private _evict(now: number): void {
    while (this._entries.size >= this._maxSize) {
      const expired = this._expiry[0];
      if (expired !== undefined && expired.expiresAt <= now) this._removeEntry(expired.key);
      else {
        if (this._oldest === undefined) return;
        this._removeEntry(this._oldest.key);
      }
    }
  }

  private _indexExpiry(entry: CacheEntry): void {
    if (entry.expiresAt === Infinity) return;
    entry.expiryIndex = this._expiry.length;
    this._expiry.push(entry);
    this._riseExpiry(entry.expiryIndex);
  }

  /** Removes from both indexes, including overwrites and rejected requests. */
  private _removeEntry(key: string): void {
    const entry = this._entries.get(key);
    if (entry === undefined) return;
    this._entries.delete(key);
    if (entry.previous !== undefined) entry.previous.next = entry.next;
    else this._oldest = entry.next;
    if (entry.next !== undefined) entry.next.previous = entry.previous;
    else this._newest = entry.previous;
    entry.previous = entry.next = undefined;
    const index = entry.expiryIndex;
    if (index < 0) return;
    const last = this._expiry.pop()!;
    entry.expiryIndex = -1;
    if (last === entry) return;
    this._expiry[index] = last;
    last.expiryIndex = index;
    if (index > 0 && last.expiresAt < this._expiry[(index - 1) >> 1].expiresAt) this._riseExpiry(index);
    else this._sinkExpiry(index);
  }

  private _swapExpiry(a: number, b: number): void {
    const entry = this._expiry[a];
    this._expiry[a] = this._expiry[b];
    this._expiry[b] = entry;
    this._expiry[a].expiryIndex = a;
    entry.expiryIndex = b;
  }

  private _riseExpiry(index: number): void {
    while (index > 0) {
      const parent = (index - 1) >> 1;
      if (this._expiry[parent].expiresAt <= this._expiry[index].expiresAt) return;
      this._swapExpiry(parent, index);
      index = parent;
    }
  }

  private _sinkExpiry(index: number): void {
    const heap = this._expiry;
    while (index * 2 + 1 < heap.length) {
      let child = index * 2 + 1;
      if (child + 1 < heap.length && heap[child + 1].expiresAt < heap[child].expiresAt) child++;
      if (heap[index].expiresAt <= heap[child].expiresAt) return;
      this._swapExpiry(index, child);
      index = child;
    }
  }
}

/** Info request types eligible for caching, as a runtime set. */
const CACHEABLE_TYPES: ReadonlySet<string> = new Set([
  "meta",
  "spotMeta",
  "allPerpMetas",
  "perpDexs",
  "marginTable",
  "tokenDetails",
  "outcomeMeta",
  "outcomeTemplates",
]);

/**
 * Deep-freezes `value` in place and returns it.
 *
 * One walk per shared response, not per caller: cache hits hand back the stored promise.
 * Getters are not invoked. ArrayBuffer views (TypedArrays / DataView) are skipped because
 * ECMAScript forbids freezing TypedArrays with elements (and info payloads are JSON). Cycles
 * terminate. A frozen value is still walked so a shallow freeze cannot leave a nested `universe`
 * mutable — that array's order is the asset id.
 */
function freezeResponse<T>(value: T): T {
  if (value === null || typeof value !== "object") return value;
  const seen = new WeakSet<object>();
  const stack: object[] = [value];
  let current = stack.pop();
  while (current !== undefined) {
    if (!seen.has(current)) {
      seen.add(current);
      // TypedArrays with elements throw TypeError on Object.freeze; skip ArrayBuffer views.
      if (!ArrayBuffer.isView(current)) {
        const isArr = Array.isArray(current);
        const ownKeys = Reflect.ownKeys(current);
        for (let i = 0; i < ownKeys.length; i++) {
          const key = ownKeys[i]!;
          if (isArr && key === "length") continue;
          const desc = Object.getOwnPropertyDescriptor(current, key);
          const child = desc !== undefined && "value" in desc ? desc.value : undefined;
          if (child !== null && typeof child === "object") stack.push(child);
        }
        if (!Object.isFrozen(current)) Object.freeze(current);
      }
    }
    current = stack.pop();
  }
  return value;
}

/** The payload's `type` when it names an allowlisted info request, otherwise `undefined`. */
function cacheableType(payload: unknown): InfoCacheableRequestType | undefined {
  if (typeof payload !== "object" || payload === null) return undefined;
  const type = (payload as Record<string, unknown>).type;
  return typeof type === "string" && CACHEABLE_TYPES.has(type) ? (type as InfoCacheableRequestType) : undefined;
}

/** Computes a deterministic cache key, or `undefined` if the payload is cyclic or unserializable. */
function tryStableKey(payload: Record<string, unknown>): string | undefined {
  try {
    return stableKey(payload, undefined);
  } catch {
    return undefined;
  }
}

/** Encodes a child value, lazily initializing the ancestor cycle-set only when descending into objects. */
function stableChildKey(parent: object, child: unknown, active: Set<object> | undefined): string {
  if (typeof child !== "object" || child === null) return JSON.stringify(child) ?? "null";
  return stableKey(child, active ?? new Set<object>([parent]));
}

/**
 * Cache key for a payload: a JSON form with object keys sorted at every depth, so two payloads
 * that differ only in key insertion order (`{ id, dex }` vs `{ dex, id }`) share one entry.
 * Payloads reaching this wrapper are small plain-data records validated by the request schemas.
 */
function stableKey(value: object, active?: Set<object>): string {
  if (active?.has(value)) throw new TypeError("Circular cache key");
  if (active !== undefined) active.add(value);
  try {
    if (Array.isArray(value)) return `[${value.map((item) => stableChildKey(value, item, active)).join(",")}]`;
    const record = value as Record<string, unknown>;
    // Fast path for 0-, 1-, and 2-key info requests (`meta`, `spotMeta`, `marginTable`, `l2Book`, …)
    // without allocating and sorting an `Object.keys` array on every cache hit.
    let k0: string | undefined;
    let k1: string | undefined;
    let count = 0;
    for (const name in record) {
      if (!Object.hasOwn(record, name) || record[name] === undefined) continue;
      if (count === 0) k0 = name;
      else if (count === 1) k1 = name;
      else {
        count = 3;
        break;
      }
      count++;
    }
    if (count === 0) return "{}";
    if (count === 1) return `{${JSON.stringify(k0)}:${stableChildKey(record, record[k0!], active)}}`;
    if (count === 2) {
      const a = k0! < k1! ? k0! : k1!;
      const b = k0! < k1! ? k1! : k0!;
      return `{${JSON.stringify(a)}:${stableChildKey(record, record[a], active)},${JSON.stringify(b)}:${stableChildKey(record, record[b], active)}}`;
    }
    // Built in one pass rather than via a parts array and `join`: this runs on every cached and
    // coalesced request, including cache hits.
    let key = "{";
    for (const name of Object.keys(record).sort()) {
      const field = record[name];
      if (field === undefined) continue; // mirrors JSON.stringify dropping undefined object values
      key += `${key.length === 1 ? "" : ","}${JSON.stringify(name)}:${stableChildKey(record, field, active)}`;
    }
    return `${key}}`;
  } finally {
    active?.delete(value);
  }
}
