import { type IRequestTransport, TransportError } from "../transport/_base.ts";
import { resolveRuntime, type Runtime, type TimerHandle } from "../transport/runtime.ts";
import { Samples, type SampleSummary } from "./metrics.ts";

export interface ReadProvider {
  name: string;
  transport: IRequestTransport<"info">;
  infoTypes?: readonly string[];
}

export interface FreshInfoOptions {
  /** Applies to timestamped state only. Default 2000 ms. */
  maxAgeMs?: number;
  /** Launch one backup after this delay, default 75 ms. */
  hedgeDelayMs?: number;
  /** Every Nth read also measures one rotating alternative, even after a winner. 0 disables sampling. */
  probeEvery?: number;
  /** Wait up to this long for a fresher already-running arm. Default 0. */
  selectionWindowMs?: number;
  /** Minimum time between probes across all routes, default 1 second. */
  probeIntervalMs?: number;
  timeoutMs?: number;
  runtime?: Partial<Runtime>;
}

class Route {
  readonly rtt = new Samples();
  readonly age = new Samples();
  wins = 0;
  stale = 0;
  errors = 0;
  score?: number;
  update(score: number): void {
    this.score = this.score === undefined ? score : 0.75 * this.score + 0.25 * score;
  }
}

/** Rank reads by observed state age at delivery, falling back to elapsed time for unversioned results. */
export class FreshInfoTransport implements IRequestTransport<"info"> {
  readonly isTestnet: boolean;
  private readonly clock: Runtime;
  private readonly options: Required<Omit<FreshInfoOptions, "runtime">>;
  private readonly routes = new Map<string, Map<string, Route>>();
  private readonly latest = new Map<string, number>();
  private counter = 0;
  private cursor = 0;
  private lastProbe = -Infinity;
  constructor(
    private readonly providers: readonly ReadProvider[],
    options: FreshInfoOptions = {},
  ) {
    if (!providers.length || new Set(providers.map((p) => p.name)).size !== providers.length)
      throw new TypeError("Expected distinct providers");
    this.isTestnet = providers[0].transport.isTestnet;
    if (providers.some((p) => p.transport.isTestnet !== this.isTestnet)) throw new TypeError("Mixed networks");
    this.clock = resolveRuntime(options.runtime);
    this.options = {
      maxAgeMs: options.maxAgeMs ?? 2000,
      hedgeDelayMs: options.hedgeDelayMs ?? 75,
      probeEvery: options.probeEvery ?? 0,
      selectionWindowMs: options.selectionWindowMs ?? 0,
      probeIntervalMs: options.probeIntervalMs ?? 1000,
      timeoutMs: options.timeoutMs ?? 5000,
    };
    if (
      Object.values(this.options).some((v) => !Number.isFinite(v) || v < 0) ||
      !Number.isInteger(this.options.probeEvery)
    )
      throw new RangeError("Invalid routing options");
  }
  stats(): Array<{
    route: string;
    source: string;
    rttMs: SampleSummary;
    ageMs: SampleSummary;
    wins: number;
    errors: number;
    stale: number;
  }> {
    return Array.from(this.routes, ([route, providers]) =>
      Array.from(providers, ([source, s]) => ({
        route,
        source,
        rttMs: s.rtt.summary(),
        ageMs: s.age.summary(),
        wins: s.wins,
        errors: s.errors,
        stale: s.stale,
      })),
    ).flat();
  }
  async request<T>(endpoint: "info", payload: unknown, signal?: AbortSignal): Promise<T> {
    signal?.throwIfAborted();
    const query = payload as { type?: unknown; coin?: unknown; dex?: unknown; user?: unknown } | null;
    if (endpoint !== "info" || typeof query?.type !== "string") throw new TypeError("Expected an info read");
    const type = query.type;
    const coin = typeof query.coin === "string" ? query.coin : undefined;
    const dex = typeof query.dex === "string" ? query.dex : undefined;
    const user = typeof query.user === "string" ? query.user.toLowerCase() : undefined;
    const route = JSON.stringify([type, coin, dex]);
    const key = JSON.stringify([route, user]);
    let entries = this.routes.get(route);
    if (!entries) {
      if (this.routes.size >= 1024) this.routes.delete(this.routes.keys().next().value!);
      entries = new Map();
      this.routes.set(route, entries);
    }
    const candidates = this.providers
      .filter((p) => !p.infoTypes || p.infoTypes.includes(type))
      .map((provider) => {
        const stats = entries.get(provider.name) ?? new Route();
        entries.set(provider.name, stats);
        return { provider, stats };
      })
      .sort((a, b) => (a.stats.score ?? Infinity) - (b.stats.score ?? Infinity));
    if (!candidates.length) throw new TransportError("No capable provider");
    const { maxAgeMs, hedgeDelayMs, probeEvery, probeIntervalMs, timeoutMs } = this.options;
    const now = this.clock.monotonicNow();
    const probe =
      candidates.length > 1 &&
      probeEvery > 0 &&
      ++this.counter % probeEvery === 0 &&
      now - this.lastProbe >= probeIntervalMs;
    if (probe) {
      this.lastProbe = now;
      candidates.splice(1, 0, ...candidates.splice(1 + (this.cursor++ % (candidates.length - 1)), 1));
    }
    const versioned = ["l2Book", "clearinghouseState", "exchangeStatus"].includes(type);
    return new Promise<T>((resolve, reject) => {
      const controller = new AbortController();
      let settled = false,
        active = 0,
        index = 0,
        hedge: TimerHandle | undefined;
      let chosen: { result: T; time: number | undefined; stats: Route } | undefined;
      let selection: TimerHandle | undefined;
      const stop = (reason?: unknown): void => {
        this.clock.clearTimeout(selection);
        this.clock.clearTimeout(hedge);
        this.clock.clearTimeout(deadline);
        signal?.removeEventListener("abort", abort);
        if (!settled) {
          settled = true;
          reject(reason);
        }
        controller.abort();
      };
      const commit = (): void => {
        if (settled || !chosen) return;
        const { result, time, stats } = chosen;
        if (time !== undefined) {
          if (time < (this.latest.get(key) ?? 0) || this.clock.now() - time > maxAgeMs) {
            stop(new TransportError("Selected response expired"));
            return;
          }
          if (this.latest.size >= 4096 && !this.latest.has(key)) this.latest.delete(this.latest.keys().next().value!);
          this.latest.set(key, time);
        }
        stats.wins++;
        settled = true;
        this.clock.clearTimeout(selection);
        this.clock.clearTimeout(hedge);
        resolve(result);
        if (!probe || !active) stop();
      };
      const abort = (): void => stop(signal?.reason);
      const deadline = this.clock.setTimeout(() => {
        if (chosen) commit();
        stop(new TransportError("Read timed out"));
      }, timeoutMs);
      signal?.addEventListener("abort", abort, { once: true });
      const launch = async (): Promise<void> => {
        if (settled || index >= candidates.length) return;
        const { provider, stats } = candidates[index++];
        active++;
        const start = this.clock.monotonicNow();
        try {
          const result = await provider.transport.request<T>("info", payload, controller.signal);
          if (controller.signal.aborted) return;
          const rtt = this.clock.monotonicNow() - start;
          stats.rtt.add(rtt);
          const time = versioned ? (result as { time?: number } | null)?.time : undefined;
          const nullBook = type === "l2Book" && result === null && !this.latest.has(key);
          if (versioned && !nullBook) {
            const age = this.clock.now() - (time ?? NaN);
            if (Number.isFinite(age)) stats.age.add(age);
            if (
              !Number.isSafeInteger(time) ||
              age > maxAgeMs ||
              age < -1000 ||
              time! < (this.latest.get(key) ?? 0) ||
              (type === "l2Book" && (result as { coin?: string }).coin !== coin)
            ) {
              stats.stale++;
              throw new TransportError("Unusable provider timestamp or market");
            }
            stats.update(Math.max(0, age));
          } else stats.update(rtt);
          if (!settled) {
            if (!chosen || (time ?? -Infinity) > (chosen.time ?? -Infinity)) chosen = { result, time, stats };
            if (!versioned || !this.options.selectionWindowMs || active === 1) commit();
            else if (selection === undefined) selection = this.clock.setTimeout(commit, this.options.selectionWindowMs);
          }
        } catch (error) {
          if (controller.signal.aborted) return;
          stats.errors++;
          stats.update(timeoutMs);
          if (!settled && active === 1) {
            this.clock.clearTimeout(hedge);
            if (chosen) commit();
            else if (index < candidates.length) void launch();
            else stop(error);
          }
        } finally {
          active--;
          if (settled && !active) stop();
        }
      };
      void launch();
      if (candidates.length > 1 && !settled) {
        if (probe || hedgeDelayMs === 0) void launch();
        else hedge = this.clock.setTimeout(() => void launch(), hedgeDelayMs);
      }
    });
  }
}
