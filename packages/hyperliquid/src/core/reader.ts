import { SubscriptionClient } from "../api/subscription/client.ts";
import type {
  BboEvent,
  FastAssetCtxsEvent,
  PacEvent,
  SacEvent,
  SubscriptionOptions,
  UserFillsEvent,
} from "../api/subscription/mod.ts";
import type { ClearinghouseStateResponse, L2BookResponse, OpenOrdersResponse } from "../api/info/mod.ts";
import {
  type IRequestTransport,
  type ISubscription,
  type ISubscriptionTransport,
  TransportError,
} from "../transport/_base.ts";
import { MultiWebSocketTransport } from "../transport/_multiWs.ts";
import { resolveRuntime, type Runtime, type TimerHandle } from "../transport/runtime.ts";
import { applyL2Diff, type CoreBook, snapshot } from "./book.ts";
import { EventRace } from "./metrics.ts";
import { SpeculativeBooks } from "./speculative.ts";

export interface CoreSource {
  name: string;
  transport: ISubscriptionTransport & { readonly isTestnet?: boolean; readonly events?: EventTarget };
}
export interface CoreReaderOptions {
  transport: CoreSource["transport"];
  name?: string;
  /** Each feed must be an independent socket with its own snapshot and diff history. */
  backups?: readonly CoreSource[];
  /** Wait for all feeds to settle (default) or the first fully subscribed feed. */
  startup?: "all" | "first";
  markets?: readonly string[];
  users?: readonly `0x${string}`[];
  /** Track market-wide marks and mids. Default true. */
  prices?: boolean;
  /** Also subscribe to compressed perp and spot contexts. */
  contexts?: boolean;
  /** Switch compressed market feeds to a live standby after this much channel silence. Default 3000 ms. */
  stallTimeoutMs?: number;
  /** Enable immediate order changes for a dedicated, single-user socket. */
  orderUpdates?: boolean;
  /** Optional independent fallback and snapshot verification source. */
  info?: IRequestTransport<"info">;
  /** Rotate through markets and accounts at this interval. 0 disables polling (default). */
  reconcileMs?: number;
  runtime?: Partial<Runtime>;
  onBook?: (value: BookValue) => void;
  onError?: (error: unknown, source: string) => void;
}
export interface CoreValue<T> {
  readonly data: T;
  readonly source: string;
  /** Exchange time, if supplied by the channel. */
  readonly time?: number;
  readonly receivedAt: number;
}
export interface BookReadOptions {
  /** Maximum age since exchange time, not since local receipt. */
  maxAgeMs?: number;
  /** Strict lower bound on the exchange timestamp. */
  afterTime?: number;
  timeoutMs?: number;
  signal?: AbortSignal;
}
export type BookValue = CoreValue<CoreBook> & { readonly time: number };
interface Feed {
  source: CoreSource;
  books: Map<string, CoreBook>;
  activity: Map<string, number>;
  state: Map<string, CoreValue<unknown>>;
  handles: Set<ISubscription>;
  generation: number;
  timer?: TimerHandle;
  onOpen?: () => void;
  change: EventListener;
  abort: AbortController;
}
/** Retained fills by identity, oldest first. */
type FillHistory = Map<string, UserFillsEvent["fills"][number]>;
function immutable<T>(value: T): T {
  const stack: unknown[] = [value];
  const seen = new WeakSet<object>();
  while (stack.length > 0) {
    const cur = stack.pop();
    if (!cur || typeof cur !== "object" || ArrayBuffer.isView(cur) || Object.isFrozen(cur) || seen.has(cur)) continue;
    seen.add(cur);
    for (const field of Object.values(cur)) stack.push(field);
    Object.freeze(cur);
  }
  return value;
}

/** In-process read model. The caller retains ownership of all supplied transports. */
export class CoreReader {
  readonly speculative: SpeculativeBooks;
  readonly confirmed: Pick<CoreReader, "book" | "bbo" | "markPrice" | "positions" | "openOrders" | "fills"> = this;
  readonly race: EventRace;
  private readonly clock: Runtime;
  private readonly feeds: Feed[] = [];
  private readonly markets: Set<string>;
  private readonly users: Set<`0x${string}`>;
  // Once delivered, a timestamp is a lower bound even across a source cutover.
  private readonly watermarks = new Map<string, number>();
  private readonly snapshots = new Map<string, BookValue>();
  private readonly cadence = new Map<string, { last: number; interval?: number }>();
  private readonly waiting = new Map<string, Set<() => void>>();
  private readonly lifetime = new AbortController();
  private timer?: TimerHandle;
  private rtt = 100;
  private closed = false;

  private constructor(private readonly options: CoreReaderOptions) {
    this.clock = resolveRuntime(options.runtime);
    this.race = new EventRace(this.clock);
    this.markets = new Set(options.markets);
    this.users = new Set(options.users?.map((user) => user.toLowerCase() as `0x${string}`));
    this.speculative = new SpeculativeBooks(
      (coin) => this.current(coin)?.data,
      () => this.clock.monotonicNow(),
      () => this.clock.now(),
    );
    const sources = [{ name: options.name ?? "primary", transport: options.transport }, ...(options.backups ?? [])];
    if (
      new Set(sources.map((s) => s.name)).size !== sources.length ||
      new Set(sources.map((s) => s.transport)).size !== sources.length
    )
      throw new TypeError("Expected distinct feeds");
    if (
      new Set([options.info?.isTestnet, ...sources.map((s) => s.transport.isTestnet)].filter((x) => x !== undefined))
        .size > 1
    )
      throw new TypeError("Mixed networks");
    if (options.orderUpdates && this.users.size !== 1)
      throw new TypeError("orderUpdates requires a dedicated single-user feed");
    if (
      options.stallTimeoutMs !== undefined &&
      (!Number.isFinite(options.stallTimeoutMs) || options.stallTimeoutMs < 0)
    )
      throw new RangeError("Invalid stall timeout");
    if (options.reconcileMs !== undefined && (!Number.isFinite(options.reconcileMs) || options.reconcileMs < 0))
      throw new RangeError("Invalid reconciliation interval");
    for (const source of sources) {
      if (source.transport instanceof MultiWebSocketTransport)
        throw new TypeError("Pass individual transports using backups for stateful channels");
      const feed: Feed = {
        source,
        books: new Map(),
        activity: new Map(),
        state: new Map(),
        generation: 0,
        handles: new Set(),
        abort: new AbortController(),
        change: (event: Event): void => {
          const state = (event as CustomEvent<string>).detail;
          if (state === "connected") feed.onOpen?.();
          else if (state === "reconnecting" || state === "disconnected") void this.reset(feed, state);
        },
      };
      this.feeds.push(feed);
    }
  }

  /** Resolves after subscription confirmations. Synchronous getters return undefined until data arrives. */
  static async create(options: CoreReaderOptions): Promise<CoreReader> {
    const reader = new CoreReader(options);
    try {
      const starts = reader.feeds.map((feed) => {
        feed.source.transport.events?.addEventListener("connectionstatechange", feed.change);
        return reader.start(feed);
      });
      const failed = (i: number, error: unknown): void => {
        const feed = reader.feeds[i];
        // Only the initial generation needs recovery here. Later ones have already reset.
        if (feed.generation === 0) reader.failed(feed, error);
      };
      if (options.startup === "first") {
        // Keep slower feeds alive, including their failure handlers, after the first success.
        const attempts = starts.map((start, i) =>
          start.catch((error) => {
            failed(i, error);
            throw error;
          }),
        );
        await Promise.any(attempts).catch((error: AggregateError) => {
          throw error.errors[0];
        });
      } else {
        const results = await Promise.allSettled(starts);
        if (results.every((r) => r.status === "rejected")) throw (results[0] as PromiseRejectedResult).reason;
        for (const [i, result] of results.entries()) if (result.status === "rejected") failed(i, result.reason);
      }
      reader.schedule();
      return reader;
    } catch (error) {
      await reader.close();
      throw error;
    }
  }

  private failed(feed: Feed, error: unknown): void {
    void this.reset(feed, "failure");
    this.options.onError?.(error, feed.source.name);
  }
  private async reset(feed: Feed, reason: "reconnecting" | "disconnected" | "failure"): Promise<void> {
    const generation = ++feed.generation;
    this.clock.clearTimeout(feed.timer);
    feed.onOpen = undefined;
    feed.state.clear();
    feed.activity.clear();
    feed.books.clear();
    this.speculative.clear();
    this.cadence.clear();
    feed.abort.abort();
    const handles = [...feed.handles];
    feed.handles.clear();
    const retired = Promise.allSettled(handles.map((h) => h.unsubscribe()));
    if (reason !== "disconnected") {
      const restart = (): void => {
        if (generation !== feed.generation || feed.timer === undefined) return;
        this.clock.clearTimeout(feed.timer);
        feed.timer = undefined;
        feed.onOpen = undefined;
        void retired
          .then(() => {
            if (generation === feed.generation) return this.start(feed);
          })
          .catch((error) => {
            if (generation === feed.generation) this.failed(feed, error);
          });
      };
      // The socket already backs off. Keep the timer for decoder failures and
      // transports that emit a disconnect without a subsequent open event.
      if (reason === "reconnecting") feed.onOpen = restart;
      feed.timer = this.clock.setTimeout(restart, 500);
    }
    await retired;
  }

  private async start(feed: Feed): Promise<void> {
    const { source, state, books } = feed;
    const generation = feed.generation;
    feed.abort = new AbortController();
    const live = (): boolean => !this.closed && feed.generation === generation;
    const fail = (error: unknown): void => {
      if (live()) this.failed(feed, error);
    };
    const opts: SubscriptionOptions = { signal: feed.abort.signal, onError: fail, onDecodeError: fail };
    const client = new SubscriptionClient({ transport: source.transport });
    const pending: Promise<void>[] = [];
    const subscribe = (promise: Promise<ISubscription>): void => {
      pending.push(
        promise.then(async (handle) => {
          if (live()) feed.handles.add(handle);
          else await handle.unsubscribe();
        }),
      );
    };
    const put = <T>(key: string, data: T, time?: number): void => {
      if (!live()) return;
      const prev = state.get(key);
      if (time !== undefined) {
        if (!Number.isSafeInteger(time) || time > this.clock.now() + 1000 || time < 0) {
          fail(new Error("Invalid exchange time"));
          return;
        }
        if (prev?.time !== undefined && time < prev.time) return;
        this.watermarks.set(key, Math.max(time, this.watermarks.get(key) ?? 0));
      }
      state.set(key, Object.freeze({ source: source.name, data: immutable(data), time, receivedAt: this.clock.now() }));
    };
    const merge = (key: string, delta: unknown): void => {
      if (delta && typeof delta === "object" && !Array.isArray(delta) && Object.keys(delta).length) {
        put(key, { ...(state.get(key)?.data as object), ...delta });
      }
    };
    for (const coin of this.markets) {
      subscribe(
        client.bbo(
          { coin },
          (event) => {
            if (!live() || !event || typeof event !== "object" || event.coin !== coin) return;
            this.race.record(source.name, JSON.stringify(["bbo", coin, event.time, event.bbo]), event.time);
            put(`bbo:${coin}`, structuredClone(event), event.time);
          },
          opts,
        ),
      );
      subscribe(
        client.l2(
          { c: coin },
          (event) => {
            if (!live()) return;
            try {
              const previous = books.get(coin);
              if ("u" in event && previous && event.u.t <= previous.time) return;
              if ("u" in event && !previous) throw new Error("L2 update without a snapshot");
              const book = "s" in event ? snapshot(event.s) : applyL2Diff(previous!, event.u);
              if (book.coin !== coin || (previous && book.time < previous.time)) throw new Error("Invalid L2 snapshot");
              this.race.record(source.name, JSON.stringify(["l2", coin, book.time]), book.time);
              const advanced = book.time > (this.watermarks.get(`book:${coin}`) ?? -1);
              if (advanced) {
                this.speculative.reconcile(book);
                const now = this.clock.monotonicNow();
                const last = this.cadence.get(coin);
                const interval = last ? now - last.last : undefined;
                this.cadence.set(coin, {
                  last: now,
                  interval:
                    interval === undefined
                      ? undefined
                      : last?.interval
                        ? 0.8 * last.interval + 0.2 * interval
                        : interval,
                });
              }
              books.set(coin, book);
              put(`book:${coin}`, book, book.time);
              this.notify(coin);
              if (advanced && live()) this.publish(this.current(coin)!);
            } catch (error) {
              fail(error);
            }
          },
          opts,
        ),
      );
    }
    if (this.options.prices !== false)
      subscribe(
        client.fastAssetCtxs((data) => {
          if (!live() || !data || typeof data !== "object" || Array.isArray(data)) return;
          feed.activity.set("price", this.clock.monotonicNow());
          for (const [coin, delta] of Object.entries(data)) merge(`price:${coin}`, delta);
        }, opts),
      );
    if (this.options.contexts) {
      subscribe(
        client.pac((data) => {
          if (!live() || !Array.isArray(data)) return;
          feed.activity.set("perp", this.clock.monotonicNow());
          for (const entry of data) {
            if (!Array.isArray(entry) || typeof entry[0] !== "string" || !Array.isArray(entry[1])) continue;
            entry[1].forEach((delta, index) => {
              merge(`perp:${entry[0]}:${index}`, delta);
            });
          }
        }, opts),
      );
      subscribe(
        client.sac((data) => {
          if (!live() || !data || typeof data !== "object" || Array.isArray(data)) return;
          feed.activity.set("spot", this.clock.monotonicNow());
          for (const [coin, delta] of Object.entries(data)) merge(`spot:${coin}`, delta);
        }, opts),
      );
    }
    for (const user of this.users) {
      subscribe(
        client.clearinghouseState(
          { user },
          (e) => {
            if (
              e &&
              typeof e === "object" &&
              typeof e.user === "string" &&
              e.user.toLowerCase() === user &&
              e.clearinghouseState &&
              typeof e.clearinghouseState === "object"
            )
              put(`account:${user}`, structuredClone(e.clearinghouseState), e.clearinghouseState.time);
          },
          opts,
        ),
      );
      subscribe(
        client.openOrders(
          { user },
          (e) => {
            if (
              e &&
              typeof e === "object" &&
              typeof e.user === "string" &&
              e.user.toLowerCase() === user &&
              Array.isArray(e.orders)
            )
              put(`orders:${user}`, structuredClone(e.orders));
          },
          opts,
        ),
      );
      if (this.options.orderUpdates)
        subscribe(
          client.orderUpdates(
            { user },
            (updates) => {
              const prior = state.get(`orders:${user}`)?.data as OpenOrdersResponse | undefined;
              if (!prior || !Array.isArray(updates)) return;
              const map = new Map(prior.map((order) => [order.oid, order]));
              for (const item of updates) {
                if (!item || typeof item !== "object" || !item.order || typeof item.order !== "object") continue;
                const { order, status } = item;
                if (
                  status === "open" &&
                  typeof order.coin === "string" &&
                  !order.coin.includes(":") &&
                  !order.coin.startsWith("@") &&
                  !order.coin.includes("/")
                )
                  map.set(order.oid, { ...order });
                else map.delete(order.oid);
              }
              put(`orders:${user}`, [...map.values()]);
            },
            opts,
          ),
        );
      // Owned by this feed generation, so a reset or restart begins with an empty history.
      const history: FillHistory = new Map();
      subscribe(
        client.userFills(
          { user },
          (e) => {
            if (
              !live() ||
              !e ||
              typeof e !== "object" ||
              typeof e.user !== "string" ||
              e.user.toLowerCase() !== user ||
              !Array.isArray(e.fills)
            )
              return;
            const added = structuredClone(e.fills)
              .filter((fill): fill is UserFillsEvent["fills"][number] => !!fill && typeof fill === "object")
              .map((fill) => [JSON.stringify([fill.coin, fill.time, fill.tid, fill.oid]), immutable(fill)] as const);
            if (e.isSnapshot) history.clear();
            for (const [key, fill] of added) history.set(key, fill);
            for (const key of history.keys()) {
              if (history.size <= 2000) break;
              history.delete(key);
            }
            // The array is built by the first read. See fills().
            state.set(`fills:${user}`, { source: source.name, data: history, receivedAt: this.clock.now() });
          },
          opts,
        ),
      );
    }
    await Promise.all(pending);
    if (!live()) throw new TransportError("Feed closed before subscriptions were confirmed");
  }

  private latest<T>(key: string): CoreValue<T> | undefined {
    let value: CoreValue<T> | undefined;
    let last = -Infinity;
    const channel = key.slice(0, key.indexOf(":"));
    for (const feed of this.feeds) {
      const next = feed.state.get(key) as CoreValue<T> | undefined;
      if (!next) continue;
      const at = feed.activity.get(channel) ?? -Infinity;
      if (
        !value ||
        (next.time !== undefined && next.time > (value.time ?? -Infinity)) ||
        (at > last && this.clock.monotonicNow() - last >= (this.options.stallTimeoutMs ?? 3000))
      ) {
        value = next;
        last = at;
      }
    }
    if (value?.time !== undefined && value.time < (this.watermarks.get(key) ?? 0)) return;
    return value;
  }
  private current(coin: string): BookValue | undefined {
    const ws = this.latest<CoreBook>(`book:${coin}`) as BookValue | undefined;
    const info = this.snapshots.get(coin);
    if (info && info.time >= (this.watermarks.get(`book:${coin}`) ?? 0) && (!ws || info.time >= ws.time)) return info;
    return ws;
  }
  bbo(coin: string): CoreValue<BboEvent> | undefined {
    return this.latest<BboEvent>(`bbo:${coin}`);
  }
  prices(coin: string): CoreValue<FastAssetCtxsEvent[string]> | undefined {
    return this.latest<FastAssetCtxsEvent[string]>(`price:${coin}`);
  }
  markPrice(coin: string): string | undefined {
    return this.prices(coin)?.data.markPx;
  }
  midPrice(coin: string): string | null | undefined {
    return this.prices(coin)?.data.midPx;
  }
  perpContext(dex: string, index: number): CoreValue<PacEvent[number][1][number]> | undefined {
    return this.latest<PacEvent[number][1][number]>(`perp:${dex}:${index}`);
  }
  spotContext(coin: string): CoreValue<SacEvent[string]> | undefined {
    return this.latest<SacEvent[string]>(`spot:${coin}`);
  }
  account(user: string): CoreValue<ClearinghouseStateResponse> | undefined {
    return this.latest<ClearinghouseStateResponse>(`account:${user.toLowerCase()}`);
  }
  positions(user: string): ClearinghouseStateResponse["assetPositions"] | undefined {
    return this.account(user)?.data.assetPositions;
  }
  openOrders(user: string): CoreValue<OpenOrdersResponse> | undefined {
    return this.latest<OpenOrdersResponse>(`orders:${user.toLowerCase()}`);
  }
  fills(user: string): CoreValue<UserFillsEvent["fills"]> | undefined {
    const key = `fills:${user.toLowerCase()}`;
    const value = this.latest<UserFillsEvent["fills"] | FillHistory>(key);
    if (!(value?.data instanceof Map)) return value as CoreValue<UserFillsEvent["fills"]> | undefined;
    const { source, data, receivedAt } = value;
    const published = Object.freeze({ source, data: Object.freeze([...data.values()]), time: undefined, receivedAt });
    // Repeated reads return the same value until the next event.
    this.feeds.find((feed) => feed.state.get(key) === value)!.state.set(key, published);
    return published as CoreValue<UserFillsEvent["fills"]>;
  }

  book(coin: string): BookValue | undefined;
  book(coin: string, options: BookReadOptions): Promise<BookValue>;
  book(coin: string, options?: BookReadOptions): BookValue | undefined | Promise<BookValue> {
    if (!options) return this.current(coin);
    return this.waitForBook(coin, options);
  }
  private notify(coin: string): void {
    for (const check of this.waiting.get(coin) ?? []) check();
  }

  private async refresh(coin: string, signal: AbortSignal): Promise<void> {
    const start = this.clock.monotonicNow();
    const book = await this.options.info!.request<L2BookResponse>("info", { type: "l2Book", coin }, signal);
    signal.throwIfAborted();
    this.rtt = 0.75 * this.rtt + 0.25 * (this.clock.monotonicNow() - start);
    if (!book || book.coin !== coin) throw new TransportError("Missing market snapshot");
    this.ingestBook("info", book);
  }

  private publish(value: BookValue): void {
    try {
      this.options.onBook?.(value);
    } catch (error) {
      this.options.onError?.(error, value.source);
    }
  }

  /** Feed a complete, confirmed snapshot from a trusted node or regional relay. */
  ingestBook(source: string, book: CoreBook): boolean {
    const { coin } = book;
    if (this.closed || !this.markets.has(coin) || book.time > this.clock.now() + 1000) return false;
    const key = `book:${coin}`;
    const watermark = this.watermarks.get(key) ?? -1;
    if (book.time < watermark) return false;
    const data = snapshot(book);
    this.speculative.reconcile(data);
    const value = Object.freeze({ data, source, time: data.time, receivedAt: this.clock.now() });
    this.watermarks.set(key, data.time);
    this.snapshots.set(coin, value);
    this.notify(coin);
    if (data.time > watermark) this.publish(value);
    // Never rebase an incremental chain onto a different publication.
    for (const feed of this.feeds) {
      const base = feed.books.get(coin);
      if (base?.time === data.time && source === "info") feed.books.set(coin, data);
    }
    return true;
  }

  private async waitForBook(
    coin: string,
    { signal, maxAgeMs = Infinity, afterTime = -Infinity, timeoutMs = 3000 }: BookReadOptions,
  ): Promise<BookValue> {
    signal?.throwIfAborted();
    if (this.closed || !this.markets.has(coin)) throw new TransportError("Reader closed or market not tracked");
    if (!(maxAgeMs >= 0) || Number.isNaN(afterTime) || !Number.isFinite(timeoutMs) || timeoutMs < 0)
      throw new RangeError("Invalid freshness request");
    const acceptable = (value: BookValue | undefined): value is BookValue =>
      !!value && value.time > afterTime && this.clock.now() - value.time <= maxAgeMs;
    const cached = this.current(coin);
    if (acceptable(cached)) return cached;
    return new Promise<BookValue>((resolve, reject) => {
      const controller = new AbortController();
      let hedge: TimerHandle | undefined;
      let cause: unknown;
      const listeners = this.waiting.get(coin) ?? new Set<() => void>();
      this.waiting.set(coin, listeners);
      const finish = (value?: BookValue, error?: unknown): void => {
        this.clock.clearTimeout(timer);
        this.clock.clearTimeout(hedge);
        listeners.delete(check);
        if (!listeners.size) this.waiting.delete(coin);
        signal?.removeEventListener("abort", abort);
        controller.abort();
        if (value) resolve(value);
        else reject(error);
      };
      const abort = (): void => finish(undefined, signal?.reason);
      const check = (): void => {
        const value = this.current(coin);
        if (this.closed) finish(undefined, new TransportError("Reader closed"));
        else if (acceptable(value)) finish(value);
      };
      const timer = this.clock.setTimeout(
        () => finish(undefined, new TransportError("No fresh book before deadline", { cause })),
        timeoutMs,
      );
      listeners.add(check);
      signal?.addEventListener("abort", abort, { once: true });
      if (this.options.info) {
        const cadence = this.cadence.get(coin);
        const remaining = cadence?.interval ? cadence.last + cadence.interval - this.clock.monotonicNow() : 0;
        const delay =
          remaining > 0 && remaining < this.rtt ? Math.min(remaining + 5, Math.max(0, timeoutMs - this.rtt)) : 0;
        const launch = (): void =>
          void this.refresh(coin, controller.signal).catch((error) => {
            cause = error;
          });
        if (delay) hedge = this.clock.setTimeout(launch, delay);
        else launch();
      }
    });
  }

  private schedule(): void {
    const { info, reconcileMs } = this.options;
    if (!info || !reconcileMs) return;
    const signal = this.lifetime.signal;
    const tasks: Array<() => Promise<void>> = Array.from(
      this.markets,
      (coin) => (): Promise<void> => this.refresh(coin, signal),
    );
    for (const user of this.users) {
      tasks.push(
        async () => {
          const feed = this.feeds[0];
          const generation = feed.generation;
          const account = await info.request<ClearinghouseStateResponse>(
            "info",
            { type: "clearinghouseState", user },
            signal,
          );
          if (
            !this.closed &&
            generation === feed.generation &&
            Number.isSafeInteger(account.time) &&
            account.time <= this.clock.now() + 1000 &&
            account.time > (this.watermarks.get(`account:${user}`) ?? 0)
          ) {
            this.watermarks.set(`account:${user}`, account.time);
            feed.state.set(
              `account:${user}`,
              immutable({
                source: "info",
                data: structuredClone(account),
                time: account.time,
                receivedAt: this.clock.now(),
              }),
            );
          }
        },
        async () => {
          const feed = this.feeds[0];
          const previous = feed.state.get(`orders:${user}`);
          const generation = feed.generation;
          const orders = await info.request<OpenOrdersResponse>("info", { type: "openOrders", user }, signal);
          if (!this.closed && generation === feed.generation && previous === feed.state.get(`orders:${user}`)) {
            feed.state.set(
              `orders:${user}`,
              immutable({ source: "info", data: structuredClone(orders), receivedAt: this.clock.now() }),
            );
          }
        },
      );
    }
    let cursor = 0;
    let busy = false;
    if (tasks.length)
      this.timer = this.clock.setInterval(() => {
        if (busy || this.closed) return;
        busy = true;
        void tasks[cursor++ % tasks.length]()
          .catch((error) => {
            if (!this.closed) this.options.onError?.(error, "info");
          })
          .finally(() => {
            busy = false;
          });
      }, reconcileMs);
  }
  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    this.lifetime.abort();
    this.clock.clearInterval(this.timer);
    this.snapshots.clear();
    for (const coin of this.waiting.keys()) this.notify(coin);
    await Promise.all(
      this.feeds.map((feed) => {
        feed.source.transport.events?.removeEventListener("connectionstatechange", feed.change);
        return this.reset(feed, "disconnected");
      }),
    );
  }
}
