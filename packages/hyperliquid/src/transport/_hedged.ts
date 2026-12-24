/**
 * Adaptive multi-upstream request transport with EWMA latency routing, circuit breaking, and
 * tail-latency hedging.
 *
 * {@link HedgedTransport} wraps two or more {@link IRequestTransport} instances (for example, an
 * edge relay, a commercial HyperCore provider, a pre-warmed {@link WebSocketTransport}, and the
 * native `api.hyperliquid.xyz` fallback) so reads automatically track the fastest healthy upstream
 * and hedge slow tail spikes without overloading backups.
 *
 * @module
 */

import { type IRequestTransport, TransportError } from "./_base.ts";
import { resolveRuntime, type Runtime, type TimerHandle } from "./runtime.ts";

/** Request endpoint families supported by Hyperliquid transports. */
export type RequestEndpoint = "info" | "exchange" | "explorer";

/** Named upstream entry with optional endpoint and `info`-type capability scoping. */
export interface HedgedUpstream<E extends RequestEndpoint = RequestEndpoint> {
  /** Human-readable identifier surfaced in {@linkcode HedgedTransport.stats}. */
  name: string;
  /** Underlying request transport. */
  transport: IRequestTransport<E>;
  /**
   * Endpoints this upstream can serve. Requests to unlisted endpoints skip this upstream.
   *
   * Default: `["info", "exchange", "explorer"]`
   */
  endpoints?: readonly RequestEndpoint[];
  /**
   * Optional allowlist of `info` request `type`s this upstream supports (for partial providers or
   * edge caches). Unlisted `info` types skip this upstream automatically.
   */
  infoTypes?: readonly string[];
}

/** Configuration options for {@linkcode HedgedTransport}. */
export interface HedgedTransportOptions {
  /** Clock and timer overrides (defaults to the platform runtime). */
  runtime?: Partial<Runtime>;
  /**
   * Delay in ms before firing a hedged backup request on read (`info` / `explorer`) endpoints.
   *
   * - `"adaptive"` (default): `clamp(minHedgeDelayMs, primaryEwmaMs * hedgeFactor, maxHedgeDelayMs)`
   *   once the primary has a recorded RTT sample, or `initialHedgeDelayMs` before its first sample.
   * - `number`: fixed delay in ms (`0` races concurrently immediately).
   * - `null`: disables hedging (pure latency-ranked failover on errors only).
   *
   * Default: `"adaptive"`
   */
  hedgeDelayMs?: number | "adaptive" | null;
  /** Initial adaptive hedge delay in ms before an upstream has a measured RTT. Default: `75`. */
  initialHedgeDelayMs?: number;
  /** Minimum adaptive hedge delay in ms. Default: `20`. */
  minHedgeDelayMs?: number;
  /** Maximum adaptive hedge delay in ms. Default: `250`. */
  maxHedgeDelayMs?: number;
  /** Multiplier applied to the primary's EWMA RTT in adaptive mode. Default: `1.5`. */
  hedgeFactor?: number;
  /**
   * Maximum number of concurrent hedged backup requests launched alongside the primary.
   *
   * Default: `1`
   */
  maxHedges?: number;
  /**
   * Policy for `exchange` write requests:
   * - `"primary"` (default): sends strictly to the single highest-ranked healthy exchange-capable
   *   upstream. Never retries or duplicates a write once sent.
   * - `"race"`: submits the same pre-signed payload concurrently to up to `1 + maxHedges`
   *   exchange-capable upstreams, returning the first non-duplicate-nonce response and aborting
   *   slower arms. Safe only when `payload` carries a single fixed nonce/signature (the standard
   *   shape produced by `ExchangeClient`).
   */
  exchangePolicy?: "primary" | "race";
  /** EWMA smoothing weight in `(0, 1]` applied to each measured RTT sample. Default: `0.25`. */
  ewmaAlpha?: number;
  /** Consecutive non-abort failures before opening an upstream's circuit breaker. Default: `3`. */
  failureThreshold?: number;
  /** Milliseconds an open circuit breaker cools down before allowing a probe. Default: `5_000`. */
  cooldownMs?: number;
}

/** Point-in-time telemetry snapshot for one upstream inside {@linkcode HedgedTransport}. */
export interface HedgedUpstreamStats {
  /** Upstream name. */
  name: string;
  /** Smoothed RTT in ms, or `undefined` before the first successful response. */
  ewmaMs: number | undefined;
  /** Total attempts launched against this upstream. */
  requests: number;
  /** Completed successful responses from this upstream. */
  successes: number;
  /** Non-abort failures recorded for this upstream. */
  failures: number;
  /** Number of times this upstream was launched as a hedged backup arm. */
  hedgesTriggered: number;
  /** Number of times a hedged backup arm on this upstream won the race. */
  hedgeWins: number;
  /** Current consecutive failure streak. */
  consecutiveFailures: number;
  /** Whether the upstream's circuit breaker is currently open. */
  circuitOpen: boolean;
}

interface UpstreamState {
  readonly index: number;
  readonly name: string;
  readonly transport: IRequestTransport<RequestEndpoint>;
  readonly endpoints: ReadonlySet<RequestEndpoint>;
  readonly infoTypes: ReadonlySet<string> | undefined;
  ewmaMs: number | undefined;
  requests: number;
  successes: number;
  failures: number;
  hedgesTriggered: number;
  hedgeWins: number;
  consecutiveFailures: number;
  openUntil: number;
}

const ALL_ENDPOINTS: readonly RequestEndpoint[] = ["info", "exchange", "explorer"];

/**
 * Multi-upstream request transport with EWMA latency ranking, circuit breaking, and tail-latency
 * hedging for reads.
 *
 * @example Hedge an edge relay / provider against native `api.hyperliquid.xyz`
 * ```ts
 * import { HedgedTransport, HttpTransport } from "@bloxwap/hyperliquid";
 *
 * const transport = new HedgedTransport([
 *   { name: "edge", transport: new HttpTransport({ apiUrl: "https://edge-relay.example.com" }) },
 *   { name: "native", transport: new HttpTransport() },
 * ]);
 * ```
 */
export class HedgedTransport implements IRequestTransport<RequestEndpoint> {
  /** Indicates every underlying upstream targets testnet. */
  readonly isTestnet: boolean;

  private readonly _upstreams: readonly UpstreamState[];
  private readonly _runtime: Runtime;
  private readonly _hedgeDelayMs: number | "adaptive" | null;
  private readonly _initialHedgeDelayMs: number;
  private readonly _minHedgeDelayMs: number;
  private readonly _maxHedgeDelayMs: number;
  private readonly _hedgeFactor: number;
  private readonly _maxHedges: number;
  private readonly _exchangePolicy: "primary" | "race";
  private readonly _ewmaAlpha: number;
  private readonly _failureThreshold: number;
  private readonly _cooldownMs: number;

  constructor(upstreams: readonly (HedgedUpstream<any> | IRequestTransport<any>)[], options?: HedgedTransportOptions) {
    if (upstreams.length === 0) {
      throw new TypeError("HedgedTransport requires at least one upstream");
    }

    const states: UpstreamState[] = [];
    let isTestnet: boolean | undefined;

    for (let index = 0; index < upstreams.length; index++) {
      const entry = upstreams[index]!;
      const config = isUpstreamConfig(entry) ? entry : { name: `upstream-${index}`, transport: entry };
      if (isTestnet === undefined) {
        isTestnet = config.transport.isTestnet;
      } else if (config.transport.isTestnet !== isTestnet) {
        throw new TypeError(
          `HedgedTransport: upstream "${config.name}" has isTestnet=${config.transport.isTestnet}, expected ${isTestnet}`,
        );
      }
      states.push({
        index,
        name: config.name,
        transport: config.transport as IRequestTransport<RequestEndpoint>,
        endpoints: new Set(config.endpoints ?? ALL_ENDPOINTS),
        infoTypes: config.infoTypes !== undefined ? new Set(config.infoTypes) : undefined,
        ewmaMs: undefined,
        requests: 0,
        successes: 0,
        failures: 0,
        hedgesTriggered: 0,
        hedgeWins: 0,
        consecutiveFailures: 0,
        openUntil: 0,
      });
    }

    this.isTestnet = isTestnet!;
    this._upstreams = states;
    this._runtime = resolveRuntime(options?.runtime);
    this._hedgeDelayMs = options?.hedgeDelayMs === undefined ? "adaptive" : options.hedgeDelayMs;
    this._initialHedgeDelayMs = options?.initialHedgeDelayMs ?? 75;
    this._minHedgeDelayMs = options?.minHedgeDelayMs ?? 20;
    this._maxHedgeDelayMs = options?.maxHedgeDelayMs ?? 250;
    this._hedgeFactor = options?.hedgeFactor ?? 1.5;
    this._maxHedges = options?.maxHedges ?? 1;
    this._exchangePolicy = options?.exchangePolicy ?? "primary";
    this._ewmaAlpha = options?.ewmaAlpha ?? 0.25;
    this._failureThreshold = options?.failureThreshold ?? 3;
    this._cooldownMs = options?.cooldownMs ?? 5_000;
    if (
      (typeof this._hedgeDelayMs === "number" && (!Number.isFinite(this._hedgeDelayMs) || this._hedgeDelayMs < 0)) ||
      !Number.isFinite(this._initialHedgeDelayMs) ||
      this._initialHedgeDelayMs < 0 ||
      !Number.isFinite(this._minHedgeDelayMs) ||
      this._minHedgeDelayMs < 0 ||
      !Number.isFinite(this._maxHedgeDelayMs) ||
      this._maxHedgeDelayMs < 0 ||
      !Number.isFinite(this._hedgeFactor) ||
      this._hedgeFactor <= 0 ||
      !Number.isSafeInteger(this._maxHedges) ||
      this._maxHedges < 0 ||
      !Number.isFinite(this._ewmaAlpha) ||
      this._ewmaAlpha <= 0 ||
      this._ewmaAlpha > 1 ||
      !Number.isSafeInteger(this._failureThreshold) ||
      this._failureThreshold < 1 ||
      !Number.isFinite(this._cooldownMs) ||
      this._cooldownMs < 0
    ) {
      throw new RangeError("HedgedTransport: invalid numeric option");
    }
  }

  /** Returns a point-in-time health and latency snapshot for every configured upstream. */
  stats(): HedgedUpstreamStats[] {
    const now = this._runtime.monotonicNow();
    return this._upstreams.map((u) => ({
      name: u.name,
      ewmaMs: u.ewmaMs,
      requests: u.requests,
      successes: u.successes,
      failures: u.failures,
      hedgesTriggered: u.hedgesTriggered,
      hedgeWins: u.hedgeWins,
      consecutiveFailures: u.consecutiveFailures,
      circuitOpen: u.openUntil > now,
    }));
  }

  /** Executes `endpoint` across the ranked eligible upstreams according to read/exchange policy. */
  request<T>(endpoint: RequestEndpoint, payload: unknown, signal?: AbortSignal): Promise<T> {
    if (signal?.aborted) {
      return Promise.reject(new TransportError("Request aborted", { cause: signal.reason }));
    }
    const candidates = this._selectCandidates(endpoint, payload);
    if (candidates.length === 0) {
      return Promise.reject(new TransportError(`HedgedTransport: no upstream supports endpoint "${endpoint}"`));
    }
    if (endpoint === "exchange") {
      return this._requestExchange<T>(candidates, payload, signal);
    }
    return this._requestRead<T>(candidates, endpoint, payload, signal);
  }

  /** Filters eligible upstreams for `(endpoint, payload)` and ranks healthy before cooling. */
  private _selectCandidates(endpoint: RequestEndpoint, payload: unknown): UpstreamState[] {
    const infoType = endpoint === "info" ? extractInfoType(payload) : undefined;
    const now = this._runtime.monotonicNow();
    const healthy: UpstreamState[] = [];
    const cooling: UpstreamState[] = [];

    for (const u of this._upstreams) {
      if (!u.endpoints.has(endpoint)) continue;
      if (endpoint === "info" && u.infoTypes !== undefined && (infoType === undefined || !u.infoTypes.has(infoType))) {
        continue;
      }
      if (u.openUntil > now) cooling.push(u);
      else healthy.push(u);
    }

    healthy.sort(
      (a, b) => (a.ewmaMs ?? Number.POSITIVE_INFINITY) - (b.ewmaMs ?? Number.POSITIVE_INFINITY) || a.index - b.index,
    );
    cooling.sort((a, b) => a.openUntil - b.openUntil || a.index - b.index);
    return cooling.length === 0 ? healthy : healthy.length === 0 ? cooling : [...healthy, ...cooling];
  }

  /** Computes the hedge delay for `primary`, or `undefined` when hedging is disabled. */
  private _computeHedgeDelay(primary: UpstreamState): number | undefined {
    if (this._hedgeDelayMs === null) return undefined;
    if (typeof this._hedgeDelayMs === "number") return this._hedgeDelayMs;
    if (primary.ewmaMs === undefined) return this._initialHedgeDelayMs;
    const scaled = primary.ewmaMs * this._hedgeFactor;
    return Math.min(this._maxHedgeDelayMs, Math.max(this._minHedgeDelayMs, scaled));
  }

  private _recordSuccess(upstream: UpstreamState, rttMs: number, isHedge: boolean): void {
    upstream.successes++;
    if (isHedge) upstream.hedgeWins++;
    upstream.consecutiveFailures = 0;
    upstream.openUntil = 0;
    upstream.ewmaMs =
      upstream.ewmaMs === undefined ? rttMs : this._ewmaAlpha * rttMs + (1 - this._ewmaAlpha) * upstream.ewmaMs;
  }

  private _recordFailure(upstream: UpstreamState): void {
    upstream.failures++;
    upstream.consecutiveFailures++;
    if (upstream.consecutiveFailures >= this._failureThreshold) {
      upstream.openUntil = this._runtime.monotonicNow() + this._cooldownMs;
    }
  }

  private _requestRead<T>(
    candidates: readonly UpstreamState[],
    endpoint: "info" | "explorer",
    payload: unknown,
    signal?: AbortSignal,
  ): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      let nextIndex = 0;
      let activeCount = 0;
      let settled = false;
      let lastError: unknown;
      let hedgeTimer: TimerHandle | undefined;
      const armControllers = new Set<AbortController>();
      const maxConcurrent = 1 + this._maxHedges;

      const clearHedgeTimer = (): void => {
        if (hedgeTimer !== undefined) {
          this._runtime.clearTimeout(hedgeTimer);
          hedgeTimer = undefined;
        }
      };

      const abortArms = (except?: AbortController): void => {
        for (const controller of armControllers) {
          if (controller !== except) controller.abort();
        }
        armControllers.clear();
      };

      const onCallerAbort = (): void => {
        settled = true;
        clearHedgeTimer();
        abortArms();
        reject(new TransportError("Request aborted", { cause: signal!.reason }));
      };
      if (signal !== undefined) {
        signal.addEventListener("abort", onCallerAbort, { once: true });
      }

      const scheduleNextHedge = (primary: UpstreamState): void => {
        clearHedgeTimer();
        if (settled || activeCount >= maxConcurrent || nextIndex >= candidates.length) return;
        const delayMs = this._computeHedgeDelay(primary);
        if (delayMs === undefined) return;
        if (delayMs <= 0) {
          launch(true);
          return;
        }
        hedgeTimer = this._runtime.setTimeout(() => {
          hedgeTimer = undefined;
          launch(true);
        }, delayMs);
      };

      const launch = (isHedge: boolean): void => {
        if (settled || nextIndex >= candidates.length) return;
        const upstream = candidates[nextIndex++]!;
        const armController = new AbortController();
        armControllers.add(armController);
        activeCount++;
        upstream.requests++;
        if (isHedge) upstream.hedgesTriggered++;
        const startedAt = this._runtime.monotonicNow();

        upstream.transport.request<T>(endpoint, payload, armController.signal).then(
          (value) => {
            if (settled) return;
            settled = true;
            clearHedgeTimer();
            if (signal !== undefined) signal.removeEventListener("abort", onCallerAbort);
            this._recordSuccess(upstream, this._runtime.monotonicNow() - startedAt, isHedge);
            abortArms(armController);
            resolve(value);
          },
          (error: unknown) => {
            armControllers.delete(armController);
            activeCount--;
            if (settled) return;
            this._recordFailure(upstream);
            lastError = error;
            if (nextIndex < candidates.length) {
              if (activeCount === 0) {
                clearHedgeTimer();
                launch(false);
              }
            } else if (activeCount === 0) {
              settled = true;
              clearHedgeTimer();
              if (signal !== undefined) signal.removeEventListener("abort", onCallerAbort);
              reject(lastError);
            }
          },
        );

        scheduleNextHedge(upstream);
      };

      launch(false);
    });
  }

  private _requestExchange<T>(
    candidates: readonly UpstreamState[],
    payload: unknown,
    signal?: AbortSignal,
  ): Promise<T> {
    if (this._exchangePolicy === "primary" || candidates.length === 1 || this._maxHedges === 0) {
      const primary = candidates[0]!;
      primary.requests++;
      const startedAt = this._runtime.monotonicNow();
      return primary.transport.request<T>("exchange", payload, signal).then(
        (value) => {
          this._recordSuccess(primary, this._runtime.monotonicNow() - startedAt, false);
          return value;
        },
        (error: unknown) => {
          if (!signal?.aborted) this._recordFailure(primary);
          throw error;
        },
      );
    }

    const racers = candidates.slice(0, Math.min(candidates.length, 1 + this._maxHedges));
    return new Promise<T>((resolve, reject) => {
      let settled = false;
      let remaining = racers.length;
      let heldNonce: { value: T; upstream: UpstreamState; rttMs: number; isHedge: boolean } | undefined;
      let lastError: unknown;
      const armControllers = new Set<AbortController>();

      const abortArms = (except?: AbortController): void => {
        for (const controller of armControllers) {
          if (controller !== except) controller.abort();
        }
        armControllers.clear();
      };

      const onCallerAbort = (): void => {
        settled = true;
        abortArms();
        reject(new TransportError("Request aborted", { cause: signal!.reason }));
      };
      if (signal !== undefined) {
        signal.addEventListener("abort", onCallerAbort, { once: true });
      }

      const finishIfExhausted = (): void => {
        if (remaining > 0 || settled) return;
        settled = true;
        if (signal !== undefined) signal.removeEventListener("abort", onCallerAbort);
        if (heldNonce !== undefined) {
          this._recordSuccess(heldNonce.upstream, heldNonce.rttMs, heldNonce.isHedge);
          resolve(heldNonce.value);
        } else {
          reject(lastError);
        }
      };

      for (let i = 0; i < racers.length; i++) {
        const upstream = racers[i]!;
        const isHedge = i > 0;
        const armController = new AbortController();
        armControllers.add(armController);
        upstream.requests++;
        if (isHedge) upstream.hedgesTriggered++;
        const startedAt = this._runtime.monotonicNow();

        upstream.transport.request<T>("exchange", payload, armController.signal).then(
          (value) => {
            armControllers.delete(armController);
            remaining--;
            if (settled) return;
            const rttMs = this._runtime.monotonicNow() - startedAt;
            // A slower arm racing the same signed nonce can arrive back first with HyperCore's
            // duplicate-nonce rejection while the winning arm's fill response is still in flight.
            if (remaining > 0 && isDuplicateNonceResponse(value)) {
              heldNonce ??= { value, upstream, rttMs, isHedge };
              return;
            }
            settled = true;
            if (signal !== undefined) signal.removeEventListener("abort", onCallerAbort);
            this._recordSuccess(upstream, rttMs, isHedge);
            abortArms(armController);
            resolve(value);
          },
          (error: unknown) => {
            armControllers.delete(armController);
            remaining--;
            if (settled) return;
            this._recordFailure(upstream);
            lastError = error;
            finishIfExhausted();
          },
        );
      }
    });
  }
}

function isUpstreamConfig(entry: HedgedUpstream<any> | IRequestTransport<any>): entry is HedgedUpstream<any> {
  return "transport" in entry;
}

function extractInfoType(payload: unknown): string | undefined {
  return typeof payload === "object" && payload !== null && typeof (payload as { type?: unknown }).type === "string"
    ? (payload as { type: string }).type
    : undefined;
}

/**
 * Detects HyperCore's duplicate/already-used nonce envelope (`{ status: "err", response: "..." }`)
 * so `exchangePolicy: "race"` can wait for the winning arm instead of surfacing the losing arm's
 * deduplication rejection.
 */
function isDuplicateNonceResponse(value: unknown): boolean {
  if (typeof value !== "object" || value === null) return false;
  const record = value as { status?: unknown; response?: unknown };
  if (record.status !== "err" || typeof record.response !== "string") return false;
  const text = record.response.toLowerCase();
  return text.includes("nonce") || text.includes("already used");
}
