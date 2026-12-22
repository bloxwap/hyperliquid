/**
 * HTTP transport for executing requests to the Hyperliquid API.
 *
 * Use {@link HttpTransport} for simple requests via HTTP POST.
 *
 * ---
 *
 * ```text
 * HttpTransport.request():
 *   rateLimit? ◄─ token bucket wait for the request's weight (opt-in; abort-aware; disabled by default)
 *   controller ◄─ timeout / user signal / fetchOptions.signal (none allocated when all are absent)
 *    └─► fetch ┬─► non-OK or non-JSON body ─► HttpRequestError; 429 ─► HttpRateLimitError
 *              │      retryOnRateLimit? ◄─ wait Retry-After (+jitter) / jittered backoff, re-fetch
 *              └─► parse JSON ┬─► 200-OK `{ type: "error" }` envelope ─► HttpRequestError
 *                             └─► T
 *     catch: classify by reference ─► finally: cancel timer, detach
 * ```
 *
 * @example
 * ```ts
 * import { HttpTransport, InfoClient } from "@bloxwap/hyperliquid";
 *
 * const transport = new HttpTransport();
 * const client = new InfoClient({ transport });
 *
 * const mids = await client.allMids();
 * ```
 *
 * @module
 */

import { type IRequestTransport, TransportError } from "../_base.ts";
import * as abort from "../_abort.ts";
import { resolveTransportIsTestnet } from "../_network.ts";
import { TokenBucketRateLimiter } from "../_rateLimiter.ts";
import { redactSignature, UNSERIALIZABLE_REQUEST } from "../_redact.ts";
import { directExchangeBilling, exchangeWeight, exchangeWireJSON, type ExchangeWireWeight } from "../_wire.ts";
import { delay, resolveRuntime, systemRuntime, type Runtime } from "../runtime.ts";

export { TokenBucketRateLimiter };

/** Configuration options for the HTTP transport layer. */
export interface HttpTransportOptions {
  /**
   * Sends this transport's requests in place of the global `fetch`, which is left untouched.
   *
   * Default: the global `fetch`, read at request time (so a polyfill installed later applies).
   */
  fetch?: (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;
  /**
   * Clock, timer, and jitter overrides for request timeouts, the {@linkcode rateLimit} bucket,
   * and {@linkcode retryOnRateLimit} waits. Missing members fall back to the platform; resolved
   * once at construction.
   */
  runtime?: Partial<Runtime>;
  /**
   * Indicates this transport uses testnet endpoint.
   *
   * When omitted, a known Hyperliquid {@linkcode apiUrl} or {@linkcode rpcUrl} selects the
   * network (`api.hyperliquid.xyz` / `rpc.hyperliquid.xyz` are mainnet,
   * `api.hyperliquid-testnet.xyz` / `rpc.hyperliquid-testnet.xyz` are testnet) and the URL you
   * did not pass defaults to that same network. An explicit value that disagrees with one of
   * those hosts throws, and so do two known hosts on different networks. Any other host — a
   * proxy, a local node — is not checked.
   *
   * Default: `false`, or the network derived from a known Hyperliquid URL
   */
  isTestnet?: boolean;
  /**
   * Request timeout in ms. Set to `null` to disable.
   *
   * Default: `10_000`
   */
  timeout?: number | null;
  /**
   * Request timeout in ms for the `exchange` endpoint only, overriding {@linkcode HttpTransportOptions.timeout}.
   * Set to `null` to disable the timeout for exchange requests.
   *
   * Order placement shares the endpoint with every other action, so a shorter timeout here bounds
   * how long a hung `/exchange` POST can block an order while info calls keep the global timeout.
   *
   * Default: `undefined` (uses `timeout`)
   */
  exchangeTimeout?: number | null;
  /**
   * Opt-in client-side rate limiter, paced to Hyperliquid's REST weight budget.
   *
   * When set, every request acquires its weight from a token bucket before sending and WAITS
   * (async) while the bucket is empty, instead of failing with HTTP 429 after the fact. Weights
   * follow the server rules: `1 + floor(batchLength / 40)` for exchange requests — the
   * batch length being the longest array in the action (`orders`/`cancels`/`modifies` for the
   * documented batch actions; deployer arrays like `spotDeploy`/`perpDeploy` setter lists count
   * too, so the client never under-bills), unwrapping multi-sig actions — the documented
   * per-`type` weight for info requests (2/20/60), and 40 for explorer
   * requests. Response-size surcharges (per 20/60 returned items, per block on `blockList`) are
   * debited after the response arrives, so later requests wait off the real cost.
   *
   * The wait honors caller aborts and ends before the request timeout is armed, so deliberate
   * throttling never trips {@linkcode HttpTransportOptions.timeout}.
   *
   * Hyperliquid's budget is per IP. The default 1200/1200 budget on the platform clock is one
   * process-wide bucket per API host ({@linkcode sharedHttpRateLimiter}), so two transports to
   * `api.hyperliquid.xyz` cannot each spend 1200 weight/minute. `true` selects that bucket.
   * A custom capacity stays private to this instance unless {@linkcode HttpRateLimitOptions.shared}
   * is set or a {@linkcode TokenBucketRateLimiter} is passed in. A custom {@linkcode runtime}
   * drives a private bucket; it does not retarget the process-wide one. Pass a limiter built
   * with that clock when several transports must share it.
   *
   * The bucket is chosen from {@linkcode apiUrl} at construction. Later assignments to `apiUrl`
   * do not move it. Explorer requests debit the same bucket.
   *
   * Default: `undefined` (no client-side limiting)
   *
   * @example
   * ```ts
   * import { HttpTransport, sharedHttpRateLimiter } from "@bloxwap/hyperliquid";
   *
   * // One shared 1200/minute bucket for this process and host.
   * const info = new HttpTransport({ rateLimit: true });
   * const exchange = new HttpTransport({ rateLimit: true });
   *
   * // The same bucket, fetched directly so it can be handed to a transport with its own clock.
   * const limiter = sharedHttpRateLimiter("https://api.hyperliquid.xyz");
   * ```
   */
  rateLimit?: boolean | HttpRateLimitOptions | TokenBucketRateLimiter;
  /**
   * Opt-in automatic retry of requests the server answers with `429 Too Many Requests`.
   *
   * When set, a rate-limited attempt waits and retries instead of throwing
   * {@linkcode HttpRateLimitError} right away: the wait honors the server's `Retry-After` (plus up
   * to 1 s of jitter), falling back to full-jitter exponential backoff when the header is absent.
   * Retries are bounded ({@linkcode HttpRateLimitRetryOptions.maxRetries}, default 3) and every
   * single wait is capped ({@linkcode HttpRateLimitRetryOptions.maxDelayMs}, default 30 s) — a
   * `Retry-After` beyond the cap surfaces the 429 rather than retrying sooner than the server
   * allowed. The overall request timeout still spans every attempt and wait, and when
   * {@linkcode HttpTransportOptions.rateLimit} is also enabled each retry debits the bucket again:
   * the server bills attempts, not logical requests.
   *
   * `true` enables the defaults; an object overrides them.
   *
   * Default: `false` (a 429 throws {@linkcode HttpRateLimitError} on the first attempt)
   *
   * @example
   * ```ts
   * import { HttpTransport } from "@bloxwap/hyperliquid";
   *
   * const transport = new HttpTransport({ retryOnRateLimit: { maxRetries: 5 } });
   * ```
   */
  retryOnRateLimit?: boolean | HttpRateLimitRetryOptions;
  /**
   * Custom API URL for `info` and `exchange` requests.
   *
   * Default: `https://api.hyperliquid.xyz` for mainnet, `https://api.hyperliquid-testnet.xyz` for testnet.
   */
  apiUrl?: string | URL;
  /**
   * Custom RPC URL for `explorer` requests.
   *
   * Default: `https://rpc.hyperliquid.xyz` for mainnet, `https://rpc.hyperliquid-testnet.xyz` for testnet.
   */
  rpcUrl?: string | URL;
  /**
   * Maximum decompressed response body size in bytes for 2xx JSON responses.
   *
   * Default: `33_554_432` (32 MiB)
   */
  maxResponseBytes?: number;
  /** A custom {@link https://developer.mozilla.org/en-US/docs/Web/API/RequestInit | RequestInit} that is merged with a fetch request. */
  fetchOptions?: Omit<RequestInit, "body" | "method">;
}

/** Configuration for the HTTP transport's opt-in client-side rate limiter. */
export interface HttpRateLimitOptions {
  /**
   * Maximum burst size, in weight units. The bucket starts full.
   *
   * Default: `1200` (Hyperliquid's per-IP REST budget)
   */
  capacity?: number;
  /**
   * Steady-state refill rate, in weight units per minute.
   *
   * Default: `1200` (Hyperliquid's per-IP REST budget)
   */
  refillPerMinute?: number;
  /**
   * Draw from the process-wide bucket for this transport's API host.
   *
   * The REST budget is per IP. Transports that share a host and leave this unset share that
   * bucket when `capacity` and `refillPerMinute` are both the default 1200 and the transport
   * uses the platform clock. Any other capacity is private unless this is `true`. Set `false`
   * for a private bucket even at 1200 — a process with several egress IPs needs one bucket per
   * IP. A second shared bucket for the same host with a different capacity or refill throws:
   * one host has one budget.
   *
   * Default: `true` for the 1200/1200 platform-clock budget, otherwise `false`
   */
  shared?: boolean;
}

/**
 * Options for {@linkcode sharedHttpRateLimiter}.
 *
 * The first call for a host creates the bucket. Later calls with the same capacity and refill
 * return that bucket; a different capacity or refill throws. A `runtime` passed to a later call
 * does not replace the clock the bucket was created with.
 */
export interface SharedHttpRateLimitOptions {
  /**
   * Maximum burst size, in weight units.
   *
   * Default: `1200`
   */
  capacity?: number;
  /**
   * Steady-state refill rate, in weight units per minute.
   *
   * Default: `1200`
   */
  refillPerMinute?: number;
  /**
   * Clock and timers for the bucket, used only when this call creates it.
   *
   * Default: the platform clock
   */
  runtime?: Partial<Runtime>;
}

/** Configuration for the HTTP transport's opt-in 429 retry ({@linkcode HttpTransportOptions.retryOnRateLimit}). */
export interface HttpRateLimitRetryOptions {
  /**
   * Maximum number of retries after the initial attempt, so at most `maxRetries + 1` requests go
   * out for one call.
   *
   * Default: `3`
   */
  maxRetries?: number;
  /**
   * Longest single retry wait in ms. A `Retry-After` asking for more than this surfaces the 429
   * instead of retrying sooner than the server allowed; the headerless exponential backoff is
   * capped at this value too.
   *
   * Default: `30_000`
   */
  maxDelayMs?: number;
}

/** Mainnet API URL. */
export const MAINNET_API_URL = "https://api.hyperliquid.xyz";
/** Testnet API URL. */
export const TESTNET_API_URL = "https://api.hyperliquid-testnet.xyz";
/** Mainnet RPC URL. */
export const MAINNET_RPC_URL = "https://rpc.hyperliquid.xyz";
/** Testnet RPC URL. */
export const TESTNET_RPC_URL = "https://rpc.hyperliquid-testnet.xyz";

/** One process-wide REST bucket per API host. The first creator's capacity, refill, and clock stick. */
const SHARED_HTTP_LIMITERS = new Map<
  string,
  { limiter: TokenBucketRateLimiter; capacity: number; refillPerMinute: number }
>();

/**
 * The process-wide REST weight bucket for one API host.
 *
 * Hyperliquid allows 1200 weight per minute per IP. Each `HttpTransport` used to keep a private
 * bucket, so N transports could send N × 1200 while each believed it was inside the budget.
 * Transports that enable the default budget share the limiter this returns for their `apiUrl`
 * host. Mainnet and testnet are different hosts (different servers, different counters). A
 * custom host gets its own bucket; pass one limiter into every transport yourself when several
 * hosts egress through the same IP and must share a budget.
 *
 * `host` is a URL or a bare hostname. The key is the hostname plus a non-default port, so a
 * path or a change of case does not create a second bucket.
 *
 * @param host API URL or hostname the transports send info and exchange requests to.
 * @param options Capacity, refill, and the clock used when this call creates the bucket.
 * @returns The limiter for `host`. Pass it as {@linkcode HttpTransportOptions.rateLimit}.
 *
 * @throws {TypeError} When `host` already has a bucket with a different capacity or refill.
 * @throws {RangeError} When `capacity` or `refillPerMinute` cannot drive a token bucket.
 *
 * @example
 * ```ts
 * import { HttpTransport, sharedHttpRateLimiter } from "@bloxwap/hyperliquid";
 *
 * const limiter = sharedHttpRateLimiter("https://api.hyperliquid.xyz");
 * const info = new HttpTransport({ rateLimit: limiter });
 * const exchange = new HttpTransport({ rateLimit: limiter });
 * ```
 */
export function sharedHttpRateLimiter(
  host: string | URL,
  options?: SharedHttpRateLimitOptions,
): TokenBucketRateLimiter {
  const key = httpRateLimitHost(host);
  const capacity = options?.capacity ?? 1200;
  const refillPerMinute = options?.refillPerMinute ?? 1200;
  const existing = SHARED_HTTP_LIMITERS.get(key);
  if (existing !== undefined) {
    if (existing.capacity !== capacity || existing.refillPerMinute !== refillPerMinute) {
      throw new TypeError(
        `sharedHttpRateLimiter: host ${key} already has a bucket of capacity ${existing.capacity} refilling ${existing.refillPerMinute}/minute (asked for capacity ${capacity} refilling ${refillPerMinute}/minute). One host shares one per-IP budget; pass that limiter, or set rateLimit.shared to false for a private bucket.`,
      );
    }
    return existing.limiter;
  }
  const limiter = new TokenBucketRateLimiter(capacity, refillPerMinute, options?.runtime);
  SHARED_HTTP_LIMITERS.set(key, { limiter, capacity, refillPerMinute });
  return limiter;
}

/** Hostname, plus a non-default port, that keys {@linkcode sharedHttpRateLimiter}. */
function httpRateLimitHost(host: string | URL): string {
  try {
    const parsed = typeof host === "string" ? new URL(host.includes("://") ? host : `https://${host}`) : host;
    return parsed.port === "" ? parsed.hostname : `${parsed.hostname}:${parsed.port}`;
  } catch {
    return typeof host === "string" ? host : host.href;
  }
}

/**
 * The limiter a transport should draw from, or `null` when limiting is off.
 *
 * A passed-in limiter is used as-is. The default 1200/1200 budget on the platform clock joins
 * the process-wide bucket for `apiUrl`. Any other shape is a private bucket driven by `runtime`,
 * so an injected clock still paces the transport that asked for it.
 */
function resolveHttpRateLimit(
  option: boolean | HttpRateLimitOptions | TokenBucketRateLimiter | undefined,
  apiUrl: string | URL,
  runtime: Runtime,
): TokenBucketRateLimiter | null {
  if (option === undefined || option === false) return null;
  if (option instanceof TokenBucketRateLimiter) return option;
  if (option !== true && (typeof option !== "object" || option === null)) {
    throw new TypeError("HttpTransport: rateLimit must be true, false, an options object, or a TokenBucketRateLimiter");
  }
  const spec: HttpRateLimitOptions = option === true ? {} : option;
  if (spec.shared !== undefined && typeof spec.shared !== "boolean") {
    throw new TypeError("HttpTransport: rateLimit.shared must be a boolean");
  }
  const capacity = spec.capacity ?? 1200;
  const refillPerMinute = spec.refillPerMinute ?? 1200;
  const defaults = capacity === 1200 && refillPerMinute === 1200;
  const shared = spec.shared ?? (option === true || (defaults && runtime === systemRuntime));
  if (!shared) return new TokenBucketRateLimiter(capacity, refillPerMinute, runtime);
  return sharedHttpRateLimiter(apiUrl, { capacity, refillPerMinute });
}

/**
 * Error thrown when an HTTP request fails.
 *
 * @example
 * ```ts
 * import { HttpRequestError, HttpTransport } from "@bloxwap/hyperliquid";
 *
 * const transport = new HttpTransport();
 * try {
 *   // Throws on a non-OK response, a 200-OK `{ type: "error" }` envelope, a timeout,
 *   // an abort, or a network failure.
 *   await transport.request("info", { type: "allMids" });
 * } catch (error) {
 *   if (error instanceof HttpRequestError) {
 *     console.error(error.message, error.response?.status);
 *   }
 * }
 * ```
 */
export class HttpRequestError extends TransportError {
  /** The HTTP response that caused the error. */
  response?: Response;
  /** The HTTP status code of the response, when one was received. */
  status?: number;
  /**
   * The request payload as it went over the wire, if available: a snapshot of the exact
   * serialization the transport sent, with every `signature`/`signatures` value replaced by
   * `"0x<redacted>"` — at any depth, including multi-sig `action.signatures` — so logging or
   * forwarding the error cannot leak them. It is always a plain-data copy, never the live
   * object (getters, proxies, and `toJSON` run exactly once, inside the serialization itself);
   * when the payload could not be serialized at all, it is the constant
   * `"[unserializable request]"`.
   */
  request?: unknown;

  /**
   * Creates an HTTP request error.
   *
   * The message is the response status line, extended with `detail` when given;
   * without a response, `detail` alone or a description of `cause` is used.
   *
   * `signatureFree` asserts that `request` carries no `signature`/`signatures` value anywhere,
   * letting the constructor skip the redaction walk. The transports set it only after scanning
   * the serialized wire form for a `"signature"` key; leave it unset for a payload of unknown
   * provenance, so every `request` is walked and redacted.
   */
  constructor(
    options?: ErrorOptions & { detail?: string; response?: Response; request?: unknown; signatureFree?: boolean },
  ) {
    const { detail, response, request, signatureFree, ...errorOptions } = options ?? {};

    let message: string;
    if (response) {
      message = `${response.status} ${response.statusText}`.trim();
      if (detail) message += ` - ${detail}`;
    } else if (detail) {
      message = detail;
    } else {
      const cause = errorOptions.cause;
      message =
        cause === undefined
          ? "Unknown HTTP request error"
          : `Unknown HTTP request error: ${cause instanceof Error ? cause.message : String(cause)}`;
    }

    super(message, errorOptions);
    this.name = "HttpRequestError";
    this.response = response;
    this.status = response?.status;
    this.request = signatureFree === true ? request : redactSignature(request);
  }
}

/**
 * Error thrown when an HTTP request fails with a `429 Too Many Requests` response.
 *
 * Extends {@linkcode HttpRequestError}, so existing `instanceof HttpRequestError` checks keep
 * matching; catch this subclass specifically to back off instead of surfacing a failure. Hyperliquid
 * answers rate-limit violations with 429 and ultimately bans repeat offenders' IPs, so backing off
 * on this error matters — enable {@linkcode HttpTransportOptions.retryOnRateLimit} to have the
 * transport back off and retry automatically, and/or {@linkcode HttpTransportOptions.rateLimit} to
 * pace requests before they ever reach the limit.
 *
 * @example
 * ```ts
 * import { HttpRateLimitError, HttpTransport } from "@bloxwap/hyperliquid";
 *
 * const transport = new HttpTransport();
 * try {
 *   await transport.request("info", { type: "allMids" });
 * } catch (error) {
 *   if (error instanceof HttpRateLimitError) {
 *     const waitSeconds = error.retryAfter ?? 1;
 *     // back off, then retry
 *   }
 * }
 * ```
 */
export class HttpRateLimitError extends HttpRequestError {
  /**
   * Seconds the server asked to wait before retrying, parsed verbatim from the `Retry-After`
   * response header (delay-seconds, or an HTTP-date in the IMF-fixdate / RFC 850 / asctime
   * form; a date in the past clamps to 0). `undefined` when the header is absent, matches
   * neither RFC 9110 form, or is a `delay-seconds` beyond the safe-integer range.
   */
  retryAfter?: number;

  /**
   * Creates an HTTP 429 error.
   *
   * Accepts the same options as {@linkcode HttpRequestError}.
   */
  constructor(
    options?: ErrorOptions & { detail?: string; response?: Response; request?: unknown; signatureFree?: boolean },
  ) {
    super(options);
    this.name = "HttpRateLimitError";
    this.retryAfter = parseRetryAfter(options?.response?.headers.get("Retry-After") ?? null);
  }
}

/**
 * HTTP transport for the Hyperliquid API.
 *
 * @example
 * ```ts
 * import { HttpTransport } from "@bloxwap/hyperliquid";
 *
 * const transport = new HttpTransport();
 * const mids = await transport.request("info", { type: "allMids" });
 * ```
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint
 */
/** Shared default JSON headers object for empty `fetchOptions` (avoids per-request allocation). */
const DEFAULT_JSON_HEADERS: Record<string, string> = { "Content-Type": "application/json" };
/** Default maximum byte length buffered for 2xx JSON response bodies (32 MiB). */
const DEFAULT_MAX_RESPONSE_BYTES = 32 * 1024 * 1024;
/** Maximum byte length buffered for non-2xx / non-JSON error responses (16 KiB). */
const MAX_ERROR_RESPONSE_BYTES = 16 * 1024;

export class HttpTransport implements IRequestTransport<"info" | "exchange" | "explorer"> {
  /**
   * Indicates this transport uses testnet endpoint.
   *
   * Resolved at construction from {@linkcode HttpTransportOptions.isTestnet} and any known
   * Hyperliquid URL. Assigning it later is a type error; the value signing reads is this one.
   */
  readonly isTestnet: boolean;
  /** Request timeout in ms. Set to `null` to disable. */
  timeout: number | null;
  /**
   * Request timeout in ms for the `exchange` endpoint only, overriding {@linkcode timeout}.
   * Set to `null` to disable the timeout for exchange requests.
   *
   * Default: `undefined` (uses `timeout`)
   */
  exchangeTimeout: number | null | undefined;
  /** Custom API URL for requests. */
  apiUrl: string | URL;
  /** Custom RPC URL for explorer requests. */
  rpcUrl: string | URL;
  /** A custom {@link https://developer.mozilla.org/en-US/docs/Web/API/RequestInit | RequestInit} that is merged with a fetch request. */
  fetchOptions: Omit<RequestInit, "body" | "method">;
  /**
   * Opt-in token-bucket rate limiter.
   *
   * `null` keeps requests unthrottled (the default). Otherwise a private bucket, or the
   * process-wide bucket for this transport's API host.
   */
  private readonly _rateLimit: TokenBucketRateLimiter | null;
  /**
   * Whether the synchronous {@linkcode TokenBucketRateLimiter.tryAcquire} probe may stand in
   * for `acquire`. Only true for a limiter whose `acquire` and `tryAcquire` are the base-class
   * implementations: a caller subclass that overrides either expects its `acquire` to see
   * every request, so the probe must never bypass it. Resolved once at construction.
   */
  private readonly _rateLimitFastPath: boolean;
  /** Opt-in 429 retry policy; `null` throws {@linkcode HttpRateLimitError} on the first 429 (the default). */
  private readonly _retryOnRateLimit: { maxRetries: number; maxDelayMs: number } | null;
  /** Shared request-timeout scheduler: at most one armed native timer, however many requests are in flight. */
  private readonly _timeouts: abort.TimeoutWheel;
  /** Last `apiUrl` string form resolved for {@linkcode _cachedInfoUrl} / {@linkcode _cachedExchangeUrl}. */
  private _lastApiBase: string | undefined;
  private _cachedInfoUrl: URL | undefined;
  private _cachedExchangeUrl: URL | undefined;
  /** Last `rpcUrl` string form resolved for {@linkcode _cachedExplorerUrl}. */
  private _lastRpcBase: string | undefined;
  private _cachedExplorerUrl: URL | undefined;
  /** Clock, scheduler, and jitter source, resolved once at construction. */
  private readonly _runtime: Runtime;
  /** The injected fetch; `undefined` calls the global `fetch` at request time (so late polyfills apply). */
  private readonly _fetch: ((input: RequestInfo | URL, init?: RequestInit) => Promise<Response>) | undefined;
  /** Maximum response body size in bytes for 2xx JSON responses. */
  private readonly _maxResponseBytes: number;

  constructor(options?: HttpTransportOptions) {
    this._runtime = resolveRuntime(options?.runtime);
    this._fetch = options?.fetch;
    // Known hosts select or reject the network before either URL is defaulted, so an omitted
    // flag follows the URL that was actually passed and the other URL defaults to that network.
    this.isTestnet = resolveTransportIsTestnet("HttpTransport", options?.isTestnet, [
      { name: "apiUrl", url: options?.apiUrl },
      { name: "rpcUrl", url: options?.rpcUrl },
    ]);
    this.timeout = options?.timeout === undefined ? 10_000 : options.timeout;
    this.exchangeTimeout = options?.exchangeTimeout;
    this.apiUrl = options?.apiUrl ?? (this.isTestnet ? TESTNET_API_URL : MAINNET_API_URL);
    this.rpcUrl = options?.rpcUrl ?? (this.isTestnet ? TESTNET_RPC_URL : MAINNET_RPC_URL);
    this.fetchOptions = options?.fetchOptions ?? {};
    const maxResponseBytes = options?.maxResponseBytes ?? DEFAULT_MAX_RESPONSE_BYTES;
    if (!Number.isSafeInteger(maxResponseBytes) || maxResponseBytes < 1) {
      throw new RangeError(
        `HttpTransport: maxResponseBytes must be a positive safe integer (got ${String(maxResponseBytes)})`,
      );
    }
    this._maxResponseBytes = maxResponseBytes;
    this._rateLimit = resolveHttpRateLimit(options?.rateLimit, this.apiUrl, this._runtime);
    this._rateLimitFastPath =
      this._rateLimit !== null &&
      this._rateLimit.acquire === TokenBucketRateLimiter.prototype.acquire &&
      this._rateLimit.tryAcquire === TokenBucketRateLimiter.prototype.tryAcquire;
    this._retryOnRateLimit = normalizeRetryOnRateLimit(options?.retryOnRateLimit);
    this._timeouts = new abort.TimeoutWheel(this._runtime);
  }

  /**
   * Sends a request to the Hyperliquid API.
   *
   * Routes to {@linkcode apiUrl} for `info`/`exchange` and {@linkcode rpcUrl} for `explorer`.
   *
   * @param endpoint The API endpoint to send the request to.
   * @param payload The payload to send with the request.
   * @param signal {@link https://developer.mozilla.org/en-US/docs/Web/API/AbortSignal | AbortSignal} to cancel the request.
   * @return A promise that resolves with the parsed JSON response body.
   *
   * @throws {HttpRequestError} When the HTTP request fails ({@linkcode HttpRateLimitError} on a 429 response) —
   * including when a 200-OK body is Hyperliquid's `{ type: "error", message }` failure envelope, in which case
   * the error message carries the server's own text.
   *
   * @example
   * ```ts
   * import { HttpTransport } from "@bloxwap/hyperliquid";
   *
   * const transport = new HttpTransport();
   * const mids = await transport.request("info", { type: "allMids" });
   * ```
   */
  async request<T>(endpoint: "info" | "exchange" | "explorer", payload: unknown, signal?: AbortSignal): Promise<T> {
    // One controller per request — but only when something can actually abort it: a caller or
    // fetchOptions signal, or a finite timeout. With none of those there is nothing to relay or
    // arm, so no controller, relay, or wheel entry is allocated and fetch runs unsignaled. When
    // the controller exists, the caller's signals relay into it FIRST, so they also cancel a
    // rate-limit wait; the timeout timer is armed only after the wait, so deliberate pacing
    // never trips it; and `finally` detaches everything, so no listener or timer outlives the
    // request.
    const fetchSignal = this.fetchOptions.signal;
    const hasSignal = signal !== undefined || (fetchSignal !== undefined && fetchSignal !== null);
    // Captured now, so the error message reports the value the timer was armed with even
    // if the field is reassigned mid-flight. The exchange endpoint honors its own override.
    const timeoutMs =
      endpoint === "exchange" && this.exchangeTimeout !== undefined ? this.exchangeTimeout : this.timeout;
    // Mirrors the wheel's own disabling rule, so a null/non-finite timeout costs no entry either.
    const hasTimeout = timeoutMs !== null && Number.isFinite(timeoutMs);
    const controller = hasSignal || hasTimeout ? new AbortController() : undefined;
    const detachRelay = controller !== undefined && hasSignal ? abort.relay2(signal, fetchSignal, controller) : noop;
    let timeout: ReturnType<abort.TimeoutWheel["schedule"]> | undefined;
    // The one serialization of the payload — wire form, weight source, and error snapshot all
    // derive from it, so getters/proxies/toJSON run exactly once per request.
    let body: string | undefined;
    // The parsed form of `body`, materialized lazily: only when the rate-limit weight cannot be
    // computed from the payload directly (see below), or when a response surcharge or an error
    // requires it. NEVER the live payload and never the `{ type }` stand-in the weight fast path
    // verifies — error snapshots must stay the parsed wire form.
    let snapshot: unknown;

    try {
      // --- Serialize -----------------------------------------------------------
      // An SDK-built exchange envelope serializes from its registered pre-built fragments; the
      // result doubles as proof the envelope's action tree is SDK-owned plain data (see
      // _wire.ts), which the rate-limit weight below can then walk without parsing the wire.
      const billing: ExchangeWireWeight | undefined =
        endpoint === "exchange" && this._rateLimit !== null ? {} : undefined;
      const sdkEnvelope = endpoint === "exchange" ? exchangeWireJSON(payload, billing) : undefined;
      body = sdkEnvelope ?? JSON.stringify(payload);

      // --- Rate limiting -------------------------------------------------------
      // Opt-in token bucket: the request waits here for its weight. The wait honors caller
      // aborts through the relayed controller signal; an aborted wait never reaches fetch.
      // The pre-send weight is NOT refunded when the request fails (even on 429): the server
      // bills attempts, and its own accounting of failures is undocumented — keeping the
      // debit is the conservative reading.
      const rateLimit = this._rateLimit;
      // Hoisted for the retry loop below: a retried attempt debits the bucket again.
      let weight = 0;
      // The request `type` when it was verified WITHOUT parsing `body` (the info fast path, or
      // the action type of an SDK-built exchange envelope). The response surcharge bills off a
      // tiny `{ type }` stand-in built from it instead of re-parsing the wire; the stand-in is
      // never stored in `snapshot` (error snapshots must be the parsed wire form).
      let verifiedType: string | undefined;
      if (rateLimit !== null) {
        // The billed weight must always equal what the wire body would cost, and no caller
        // getter/toJSON/proxy may run a second time, so each endpoint skips the JSON.parse
        // round-trip only under proof that the wire agrees with the payload read:
        // - explorer: a flat 40 whatever the payload — no parse at all;
        // - info: the weight depends only on `type`, read off the payload WITHOUT invoking
        //   getters (own data descriptor) and VERIFIED against the wire string (see
        //   infoTypeFromPayload — the wire is the ground truth, so a toJSON override, a
        //   stateful getter, or a proxy can only force the fallback, never mis-bill);
        // - exchange: an SDK-built envelope (`sdkEnvelope`) has an SDK-owned plain-data action
        //   tree, so its batch weight can be cached after the first trusted-tree walk.
        //   Its type is read via its own data descriptor. Arbitrary caller objects may
        //   carry getters/toJSON, so they keep billing off the parsed wire form.
        if (endpoint === "explorer") {
          weight = 40;
        } else if (endpoint === "info") {
          verifiedType = infoTypeFromPayload(payload, body);
          weight =
            verifiedType !== undefined
              ? infoWeight(verifiedType)
              : requestWeight(endpoint, (snapshot = JSON.parse(body)));
        } else if (billing?.weight !== undefined) {
          verifiedType = billing.type;
          weight = billing.weight;
        } else if (
          billing !== undefined &&
          directExchangeBilling(payload, this, billing) &&
          billing.weight !== undefined
        ) {
          verifiedType = billing.type;
          weight = billing.weight;
        } else {
          weight = requestWeight(endpoint, (snapshot = JSON.parse(body)));
        }
        if (controller?.signal.aborted) throw controller.signal.reason;
        // The synchronous probe skips a promise for an uncontended bucket, but only on a
        // limiter whose `acquire` is the base implementation (see `_rateLimitFastPath`).
        if (!this._rateLimitFastPath || !rateLimit.tryAcquire(weight)) {
          await rateLimit.acquire(weight, controller?.signal);
        }
      }

      if (controller !== undefined && hasTimeout) timeout = this._timeouts.schedule(controller, timeoutMs);

      // --- Request init ------------------------------------------------------
      const url = this._endpointUrl(endpoint === "explorer" ? this.rpcUrl : this.apiUrl, endpoint);
      // With default options there is nothing to merge, and a plain headers
      // record avoids allocating Headers instances fetch would normalize anyway.
      const init: RequestInit = isEmptyRequestInit(this.fetchOptions)
        ? {
            body,
            headers: DEFAULT_JSON_HEADERS,
            method: "POST",
            redirect: "error",
            signal: controller?.signal,
          }
        : mergeRequestInit(
            {
              body,
              headers: {
                "Content-Type": "application/json",
              },
              method: "POST",
              redirect: "error",
            },
            this.fetchOptions,
            { signal: controller?.signal },
          );

      // --- Send and validate, retrying 429s when opted in ----------------------
      // The timeout armed above spans the WHOLE attempt loop, retry waits included, so an
      // opted-in retry can never outlive the caller's timeout; the wait itself races the
      // request's signal, so caller aborts interrupt it too.
      const retry = this._retryOnRateLimit;
      // Called through a local, never as `this._fetch(...)`: platform fetches (browsers'
      // `window.fetch`) throw "Illegal invocation" when their receiver is not the global.
      const fetchImpl = this._fetch;
      for (let attempt = 0; ; attempt++) {
        const response = await (fetchImpl === undefined ? fetch(url, init) : fetchImpl(url, init));
        if (!response.ok || !response.headers.get("Content-Type")?.includes("application/json")) {
          // Drain a bounded error body so keep-alive connections stay healthy without buffering bombs.
          const text = await readResponseTextBounded(response, MAX_ERROR_RESPONSE_BYTES, true).catch(() => undefined);
          if (response.status === 429 && retry !== null && attempt < retry.maxRetries) {
            // Re-parsed against the runtime's wall clock: an HTTP-date header is relative to `now`.
            const delayMs = retryDelayMs(
              parseRetryAfter(response.headers.get("Retry-After"), this._runtime.now()),
              attempt,
              retry.maxDelayMs,
              this._runtime.random,
            );
            if (delayMs !== undefined) {
              // A retry is another billed attempt (the server bills attempts, not logical
              // requests): debit the bucket WITHOUT waiting, so later requests pace off the real
              // cost while this retry waits out the server's own delay rather than the refill.
              if (rateLimit !== null) rateLimit.charge(weight);
              await delay(delayMs, this._runtime, controller?.signal);
              continue;
            }
          }
          // 429 gets its own subclass so callers can back off programmatically.
          const ErrorClass = response.status === 429 ? HttpRateLimitError : HttpRequestError;
          throw new ErrorClass({
            response: recreateResponse(response, text ?? ""),
            detail: text ? truncate(text) : undefined,
            ...errorRequest(body, snapshot),
          });
        }

        // --- Parse ---------------------------------------------------------
        // Stream the body with a strict byte cap so oversized responses / transparent gzip bombs
        // abort before exhausting memory.
        const text = await readResponseTextBounded(response, this._maxResponseBytes, false).catch((error) => {
          if (error instanceof ResponseSizeLimitError) {
            throw new HttpRequestError({
              response: recreateResponse(response, ""),
              detail: error.message,
              cause: error,
              ...errorRequest(body, snapshot),
            });
          }
          throw error;
        });
        let parsed: unknown;
        try {
          parsed = JSON.parse(text);
        } catch (error) {
          throw new HttpRequestError({
            response: recreateResponse(response, text),
            detail: "Invalid JSON response body",
            cause: error,
            ...errorRequest(body, snapshot),
          });
        }

        // Hyperliquid reports some failures inside a 200 OK: a top-level `{ type: "error", message }`
        // envelope (the explorer/rpc failure shape). Surface it here with the server's own message,
        // instead of handing the envelope to callers as data — where schema-validated methods would
        // fail with a confusing ValidationError and unvalidated ones would return it as a "result".
        // Exchange-level failures use a different envelope — `{ status: "err", response }`, handled
        // at the API layer — so they still resolve here, as do array bodies and objects that merely
        // nest a `type: "error"` somewhere below the top level.
        if (isErrorEnvelope(parsed)) {
          throw new HttpRequestError({
            response: recreateResponse(response, text), // the body stream is already consumed
            detail: typeof parsed.message === "string" ? parsed.message : truncate(text),
            ...errorRequest(body, snapshot),
          });
        }

        // Response-size surcharges can only be billed after the fact: debit the bucket so
        // later requests wait off the real cost instead of the pre-request estimate.
        if (rateLimit !== null && Array.isArray(parsed) && parsed.length > 0) {
          // The surcharge keys off the request `type` alone: bill off a stand-in carrying
          // the type verified before sending, or parse the wire form now — explorer skipped
          // the pre-send parse (flat weight 40), and a fallback path may have as well. The
          // stand-in is local to this branch; `snapshot` stays the parsed wire form.
          const surcharge = responseSurcharge(
            endpoint,
            snapshot ?? (verifiedType !== undefined ? { type: verifiedType } : (snapshot = JSON.parse(body))),
            parsed,
          );
          if (surcharge > 0) rateLimit.charge(surcharge);
        }
        return parsed as T;
      }
    } catch (error) {
      if (error instanceof TransportError) throw error;
      if (timeout !== undefined && error === timeout.reason) {
        throw new HttpRequestError({
          detail: `Request timed out after ${timeoutMs} ms`,
          cause: error,
          ...errorRequest(body, snapshot),
        });
      }
      if (controller?.signal.aborted && error === controller.signal.reason) {
        throw new HttpRequestError({
          detail: "Request aborted",
          cause: error,
          ...errorRequest(body, snapshot),
        });
      }
      throw new HttpRequestError({ cause: error, ...errorRequest(body, snapshot) });
    } finally {
      timeout?.cancel();
      detachRelay();
    }
  }

  /**
   * Starts DNS, TCP, and TLS setup for an endpoint with a lightweight `HEAD` request.
   *
   * Call during idle time, ahead of the first real request. Connection reuse depends on the
   * runtime and server. Some clients close the socket after `HEAD`. Any HTTP response status
   * (including `404` or `405`) counts as success. Only network errors, timeouts, or aborts
   * reject with {@linkcode HttpRequestError}.
   *
   * @param options Optional target endpoint (`"info"` by default) and abort signal.
   *
   * @example
   * ```ts
   * import { HttpTransport } from "@bloxwap/hyperliquid";
   *
   * const transport = new HttpTransport();
   * await transport.warmup({ endpoint: "exchange" });
   * ```
   */
  async warmup(options?: { endpoint?: "info" | "exchange" | "explorer"; signal?: AbortSignal }): Promise<void> {
    const endpoint = options?.endpoint ?? "info";
    const signal = options?.signal;
    const fetchSignal = this.fetchOptions.signal;
    const hasSignal = signal !== undefined || (fetchSignal !== undefined && fetchSignal !== null);
    const timeoutMs =
      endpoint === "exchange" && this.exchangeTimeout !== undefined ? this.exchangeTimeout : this.timeout;
    const hasTimeout = timeoutMs !== null && Number.isFinite(timeoutMs);
    const controller = hasSignal || hasTimeout ? new AbortController() : undefined;
    const detachRelay = controller !== undefined && hasSignal ? abort.relay2(signal, fetchSignal, controller) : noop;
    const timeout = controller !== undefined && hasTimeout ? this._timeouts.schedule(controller, timeoutMs) : undefined;
    try {
      const url = this._endpointUrl(endpoint === "explorer" ? this.rpcUrl : this.apiUrl, endpoint);
      const fetchImpl = this._fetch;
      const init: RequestInit = {
        redirect: "error",
        ...this.fetchOptions,
        method: "HEAD",
        signal: controller?.signal,
      };
      const response = await (fetchImpl ? fetchImpl(url, init) : fetch(url, init));
      await response.body?.cancel();
    } catch (error) {
      if (timeout !== undefined && error === timeout.reason) {
        throw new HttpRequestError({
          detail: `Request timed out after ${timeoutMs} ms`,
          cause: error,
        });
      }
      if (controller?.signal.aborted && error === controller.signal.reason) {
        throw new HttpRequestError({
          detail: "Request aborted",
          cause: error,
        });
      }
      throw new HttpRequestError({ cause: error });
    } finally {
      timeout?.cancel();
      detachRelay();
    }
  }

  /** Memoized {@link buildEndpointUrl}: the result only changes when `apiUrl`/`rpcUrl` does. */
  private _endpointUrl(base: string | URL, endpoint: "info" | "exchange" | "explorer"): URL {
    const baseStr = typeof base === "string" ? base : base.href;
    if (endpoint === "info") {
      if (this._lastApiBase !== baseStr) {
        this._lastApiBase = baseStr;
        this._cachedInfoUrl = undefined;
        this._cachedExchangeUrl = undefined;
      }
      return (this._cachedInfoUrl ??= buildEndpointUrl(base, "info"));
    }
    if (endpoint === "exchange") {
      if (this._lastApiBase !== baseStr) {
        this._lastApiBase = baseStr;
        this._cachedInfoUrl = undefined;
        this._cachedExchangeUrl = undefined;
      }
      return (this._cachedExchangeUrl ??= buildEndpointUrl(base, "exchange"));
    }
    if (this._lastRpcBase !== baseStr) {
      this._lastRpcBase = baseStr;
      this._cachedExplorerUrl = undefined;
    }
    return (this._cachedExplorerUrl ??= buildEndpointUrl(base, "explorer"));
  }
}

// =============================================================================
// Helpers
// =============================================================================

/** Truncates `text` to `limit` characters, appending the original length. */
function truncate(text: string, limit = 1024): string {
  if (text.length <= limit) return text;
  return `${text.slice(0, limit)}… (${text.length} chars total)`;
}

/**
 * True when a parsed 200-OK body is Hyperliquid's failure envelope: a top-level non-array object
 * with `type === "error"` (the explorer/rpc shape, `{ type: "error", message: string }`). Only
 * the top level is inspected — a `type: "error"` nested inside a normal response never matches —
 * and `JSON.parse` output aside, the explicit array guard keeps an array with a stray `type`
 * property from matching either.
 */
function isErrorEnvelope(body: unknown): body is { type: "error"; message?: unknown } {
  return isRecord(body) && !Array.isArray(body) && body.type === "error";
}

// --- Rate-limit weights -------------------------------------------------------
// The tables below mirror the official documentation; keep them in sync with it.
// https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/rate-limits-and-user-limits

/**
 * The error options carrying the request: the parsed form of the one wire serialization, so it
 * is always a plain-data snapshot — never the live payload (getters, proxies, and stateful
 * `toJSON` run exactly once, inside the serialization itself). When serialization failed there
 * is no snapshot, and the original is never traversed as a fallback: a safe constant remains.
 *
 * `signatureFree` comes from scanning the wire string for a `"signature` key (a prefix of
 * `"signatures"` too): `JSON.stringify` always emits keys quoted, so a signature-bearing payload
 * cannot slip past, and the signature-free majority — every info request — skips the error
 * constructor's redaction walk.
 */
function errorRequest(body: string | undefined, snapshot: unknown): { request: unknown; signatureFree: boolean } {
  if (body === undefined) return { request: UNSERIALIZABLE_REQUEST, signatureFree: true };
  return {
    request: snapshot !== undefined ? snapshot : JSON.parse(body),
    signatureFree: !body.includes('"signature'),
  };
}

/** Info requests with weight 2. */
const INFO_WEIGHT_2: ReadonlySet<string> = new Set([
  "l2Book",
  "allMids",
  "clearinghouseState",
  "orderStatus",
  "spotClearinghouseState",
  "exchangeStatus",
]);

/** Info requests with weight 60. */
const INFO_WEIGHT_60: ReadonlySet<string> = new Set(["userRole"]);

/** Info endpoints surcharged 1 extra weight per 20 items returned in the response. */
const INFO_SURCHARGE_PER_20_ITEMS: ReadonlySet<string> = new Set([
  "recentTrades",
  "historicalOrders",
  "userFills",
  "userFillsByTime",
  "fundingHistory",
  "userFunding",
  "nonUserFundingUpdates",
  "twapHistory",
  "userTwapSliceFills",
  "userTwapSliceFillsByTime",
  "delegatorHistory",
  "delegatorRewards",
  "validatorStats",
]);

/** Info endpoints surcharged 1 extra weight per 60 items returned in the response. */
const INFO_SURCHARGE_PER_60_ITEMS: ReadonlySet<string> = new Set(["candleSnapshot"]);

/**
 * Weight of a request under Hyperliquid's REST rate limits, billed before sending: the
 * documented per-`type` weight for info requests (2/20/60), 40 for explorer requests, and
 * `1 + floor(batchLength / 40)` for exchange requests (see {@linkcode exchangeWeight} for what
 * counts as the batch length). Weights that depend on the response
 * size cannot be known here — see {@linkcode responseSurcharge}.
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/rate-limits-and-user-limits
 */
function requestWeight(endpoint: "info" | "exchange" | "explorer", payload: unknown): number {
  if (endpoint === "explorer") return 40;
  if (endpoint === "info") {
    const type = payloadType(payload);
    return type !== undefined ? infoWeight(type) : 20; // all other documented info requests
  }
  return exchangeWeight(payload);
}

/** The documented weight of an info request `type`: 2/20/60, 20 for everything else. */
function infoWeight(type: string): number {
  if (INFO_WEIGHT_2.has(type)) return 2;
  if (INFO_WEIGHT_60.has(type)) return 60;
  return 20;
}

/**
 * The info request `type`, proven to be what the wire body bills — read from the payload WITHOUT
 * invoking user code: `payload` must be a non-null non-array object whose own `type` property is
 * a data descriptor holding a string (an accessor would be a getter, which must not run here).
 *
 * The candidate is then verified against the wire string itself: the body must open with
 * `{"type":"`, continue with the candidate's characters verbatim, and close the string with `"`
 * followed by `,` or `}`. `JSON.stringify` never emits a key twice, so this proves the parsed
 * body's top-level `type` equals the candidate — provided the candidate contains no `"` or `\`:
 * then the matched span holds no escape sequence, decodes to itself, and its closing quote is
 * not escaped. Candidates with either character (which a real request type never has) fall back.
 * The wire is the ground truth, so a `toJSON` override, a stateful getter, or a proxy can only
 * make this check FAIL — falling back to the parsed form — never bill a weight the wire would not.
 * The comparison runs in place, without serializing the candidate, so it costs no more than
 * parsing even the smallest body.
 */
function infoTypeFromPayload(payload: unknown, body: string): string | undefined {
  if (payload === null || typeof payload !== "object" || Array.isArray(payload)) return undefined;
  const descriptor = Object.getOwnPropertyDescriptor(payload, "type");
  if (descriptor === undefined || !("value" in descriptor) || typeof descriptor.value !== "string") return undefined;
  const type: string = descriptor.value;
  if (type.includes('"') || type.includes("\\")) return undefined;
  const end = INFO_TYPE_PREFIX.length + type.length;
  if (!body.startsWith(INFO_TYPE_PREFIX) || !body.startsWith(type, INFO_TYPE_PREFIX.length)) return undefined;
  if (body.charCodeAt(end) !== 0x22 /* " */) return undefined;
  const next = body.charCodeAt(end + 1);
  return next === 0x2c /* , */ || next === 0x7d /* } */ ? type : undefined;
}

/** The wire prefix of an info body whose first key is a string `type`. */
const INFO_TYPE_PREFIX = '{"type":"';

/**
 * Additional weight that only becomes knowable once the response arrives, debited
 * post-response (see {@linkcode TokenBucketRateLimiter.charge}): 1 per 20 returned items on the
 * documented info endpoints, 1 per 60 on `candleSnapshot`, and 1 per block on explorer
 * `blockList`. Post-hoc accounting keeps the limiter honest on average: the response array is
 * the item count the server bills by.
 *
 * Two readings are deliberate over-estimates the docs do not pin down (the residual open
 * questions of https://github.com/bloxwap/hyperliquid/issues/49, settled client-side by
 * "never under-bill"): the item count is exactly the top-level response array length, and
 * partial chunks round UP (`ceil`) — the docs say neither `ceil` nor `floor`, so a partial
 * chunk is billed as a full one. `blockList` is exact only for recent blocks: the docs warn
 * older blocks "may be weighted more heavily" without giving a formula.
 */
function responseSurcharge(endpoint: "info" | "exchange" | "explorer", payload: unknown, response: unknown): number {
  if (!Array.isArray(response) || response.length === 0) return 0;
  const type = payloadType(payload);
  if (type === undefined) return 0;
  if (endpoint === "info") {
    if (INFO_SURCHARGE_PER_20_ITEMS.has(type)) return Math.ceil(response.length / 20);
    if (INFO_SURCHARGE_PER_60_ITEMS.has(type)) return Math.ceil(response.length / 60);
  } else if (endpoint === "explorer" && type === "blockList") {
    return response.length; // 1 per block
  }
  return 0;
}

/** The `type` discriminator every Hyperliquid info/exchange/explorer request payload carries. */
function payloadType(payload: unknown): string | undefined {
  if (!isRecord(payload)) return undefined;
  const type = payload.type;
  return typeof type === "string" ? type : undefined;
}

/** True when `value` is a non-null object. */
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

// The three date forms a recipient must accept per RFC 9110 §5.6.7, with every component
// captured: `Date.parse` is too lenient for validation (it ignores weekday tokens, maps 2-digit
// years naively, and rolls invalid components like Feb 31 or minute 60 forward), so the fields
// are validated arithmetically below.
/** IMF-fixdate: `Sun, 06 Nov 1994 08:49:37 GMT`. */
const IMF_FIXDATE =
  /^(Mon|Tue|Wed|Thu|Fri|Sat|Sun), (\d{2}) (Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec) (\d{4}) (\d{2}):(\d{2}):(\d{2}) GMT$/;
/** RFC 850: `Sunday, 06-Nov-94 08:49:37 GMT`. */
const RFC850_DATE =
  /^(Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday), (\d{2})-(Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)-(\d{2}) (\d{2}):(\d{2}):(\d{2}) GMT$/;
/** asctime: `Sun Nov  6 08:49:37 1994` (a single-digit day is padded with a second space). */
const ASCTIME_DATE =
  /^(Mon|Tue|Wed|Thu|Fri|Sat|Sun) (Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec) (?:(\d{2})| (\d)) (\d{2}):(\d{2}):(\d{2}) (\d{4})$/;

/** Weekday token (short or long form) to its `Date.getUTCDay()` index. */
const WEEKDAY_INDEX: Readonly<Record<string, number>> = {
  Sun: 0,
  Sunday: 0,
  Mon: 1,
  Monday: 1,
  Tue: 2,
  Tuesday: 2,
  Wed: 3,
  Wednesday: 3,
  Thu: 4,
  Thursday: 4,
  Fri: 5,
  Friday: 5,
  Sat: 6,
  Saturday: 6,
};

/** Month token to its 0-based index. */
const MONTH_INDEX: Readonly<Record<string, number>> = {
  Jan: 0,
  Feb: 1,
  Mar: 2,
  Apr: 3,
  May: 4,
  Jun: 5,
  Jul: 6,
  Aug: 7,
  Sep: 8,
  Oct: 9,
  Nov: 10,
  Dec: 11,
};

/**
 * Parses an HTTP-date in any of the three RFC 9110 recipient forms into epoch milliseconds,
 * validating every component arithmetically: hour ≤ 23, minute ≤ 59, second ≤ 60 (60 is the
 * leap-second marker, read as the final second of the same minute), a real calendar day (no
 * Feb 31), and a weekday token consistent with the computed date. RFC 850's 2-digit year is
 * resolved per the RFC 9110 recipient rule: more than 50 years into the future rolls back one
 * century. Anything invalid yields `undefined`.
 */
function parseHttpDate(value: string): number | undefined {
  let match = IMF_FIXDATE.exec(value);
  if (match !== null) {
    return buildDate(match[1], match[2], match[3], Number(match[4]), match[5], match[6], match[7]);
  }
  match = RFC850_DATE.exec(value);
  if (match !== null) {
    const currentYear = new Date().getUTCFullYear();
    let year = Math.floor(currentYear / 100) * 100 + Number(match[4]);
    if (year > currentYear + 50) year -= 100; // RFC 9110: >50 years out means the previous century
    return buildDate(match[1], match[2], match[3], year, match[5], match[6], match[7]);
  }
  match = ASCTIME_DATE.exec(value);
  if (match !== null) {
    return buildDate(match[1], match[3] ?? match[4], match[2], Number(match[8]), match[5], match[6], match[7]);
  }
  return undefined;
}

/** Validates the captured components and returns the epoch milliseconds for them. */
function buildDate(
  weekday: string,
  dayStr: string,
  monthName: string,
  year: number,
  hourStr: string,
  minuteStr: string,
  secondStr: string,
): number | undefined {
  const day = Number(dayStr);
  const month = MONTH_INDEX[monthName];
  const hour = Number(hourStr);
  const minute = Number(minuteStr);
  let second = Number(secondStr);
  if (hour > 23 || minute > 59 || second > 60) return undefined;
  if (second === 60) second = 59; // leap-second marker: the final second of the same minute

  const date = new Date(Date.UTC(year, month, day, hour, minute, second));
  // Round-trip validation: any component Date.UTC rolled forward (Feb 31, month 13, an
  // out-of-range day) shows up as a mismatch.
  if (
    date.getUTCFullYear() !== year ||
    date.getUTCMonth() !== month ||
    date.getUTCDate() !== day ||
    date.getUTCHours() !== hour ||
    date.getUTCMinutes() !== minute ||
    date.getUTCSeconds() !== second
  ) {
    return undefined;
  }
  if (date.getUTCDay() !== WEEKDAY_INDEX[weekday]) return undefined;
  return date.getTime();
}

/**
 * Parses a `Retry-After` header value into seconds, following the RFC 9110 grammar:
 * `delay-seconds` (decimal digits only, optional surrounding whitespace) or an HTTP-date in any
 * of the three recipient forms (IMF-fixdate, RFC 850, asctime).
 *
 * The parsed value is preserved verbatim: `retryAfter` is the server-requested delay, so any
 * safe-integer result is returned as-is (a date in the past clamps to 0 — the asked moment has
 * already passed). Anything matching neither form yields `undefined` — including a
 * `delay-seconds` beyond the safe-integer range, which `Number` would silently round or
 * overflow into an immediate retry.
 *
 * Callers scheduling from this value must apply their own bounds — the SDK's only internal
 * scheduler (the rate-limit bucket) slices timer waits at 2^31-1 ms for exactly that reason.
 */
function parseRetryAfter(value: string | null, now: number = Date.now()): number | undefined {
  if (value === null) return undefined;
  const trimmed = value.trim();
  if (/^\d+$/.test(trimmed)) {
    const seconds = Number(trimmed);
    if (!Number.isSafeInteger(seconds)) return undefined;
    return seconds;
  }
  const date = parseHttpDate(trimmed);
  if (date === undefined) return undefined;
  return Math.max(0, (date - now) / 1000);
}

/**
 * Normalizes {@linkcode HttpTransportOptions.retryOnRateLimit}: `true` maps to the defaults,
 * `false`/`undefined` to `null` (a 429 throws on the first attempt). Both knobs are validated up
 * front, the way {@linkcode TokenBucketRateLimiter} validates its own: a negative or non-integer
 * `maxRetries` and a non-positive or non-finite `maxDelayMs` would otherwise fail silently —
 * never retrying, or waiting an unbounded time.
 */
function normalizeRetryOnRateLimit(
  option: boolean | HttpRateLimitRetryOptions | undefined,
): { maxRetries: number; maxDelayMs: number } | null {
  if (option === undefined || option === false) return null;
  const { maxRetries = 3, maxDelayMs = 30_000 } = option === true ? {} : option;
  if (!Number.isSafeInteger(maxRetries) || maxRetries < 0 || !Number.isFinite(maxDelayMs) || maxDelayMs <= 0) {
    throw new RangeError(
      `HttpTransport: retryOnRateLimit.maxRetries must be a non-negative integer and maxDelayMs a positive finite number (got maxRetries=${maxRetries}, maxDelayMs=${maxDelayMs})`,
    );
  }
  return { maxRetries, maxDelayMs };
}

/**
 * The wait before a retry: with a server-asked `retryAfter` (seconds), exactly that long plus up
 * to 1 s of jitter — honoring the header while spreading a herd of simultaneous retries; without
 * one, full-jitter exponential backoff: a random wait within `[0, 2^attempt seconds)`, capped at
 * `maxDelayMs` (`attempt` is 0-based, so the waits bound at 1 s, 2 s, 4 s, …).
 *
 * Returns `undefined` when the server asked for more than `maxDelayMs`: retrying sooner than the
 * server allowed would just burn attempts on another 429, so the error surfaces instead. A
 * near-`MAX_SAFE_INTEGER` header lands here too, its millisecond conversion dwarfing any bound.
 */
function retryDelayMs(
  retryAfter: number | undefined,
  attempt: number,
  maxDelayMs: number,
  random: () => number = Math.random,
): number | undefined {
  if (retryAfter !== undefined) {
    const askedMs = retryAfter * 1000;
    if (askedMs > maxDelayMs) return undefined;
    return askedMs + random() * 1000;
  }
  return random() * Math.min(1000 * 2 ** attempt, maxDelayMs);
}

/** Resolves an endpoint against a base URL without dropping the base path or query. */
function buildEndpointUrl(base: string | URL, endpoint: string): URL {
  const baseUrl = new URL(base);
  if (!baseUrl.pathname.endsWith("/")) baseUrl.pathname += "/";
  const url = new URL(endpoint, baseUrl);
  url.search = baseUrl.search; // relative resolution drops the base query
  return url;
}

/** Internal sentinel error thrown when a streamed 2xx HTTP response exceeds `maxResponseBytes`. */
class ResponseSizeLimitError extends Error {
  constructor(maxBytes: number) {
    super(`Response body exceeds maximum allowed size of ${maxBytes} bytes`);
    this.name = "ResponseSizeLimitError";
  }
}

/**
 * Reads an HTTP response body incrementally up to `maxBytes` decoded bytes.
 * When `truncateOnLimit` is `true` (error/non-JSON paths), reading stops and cancels the stream
 * once `maxBytes` bytes are collected; when `false` (2xx JSON paths), exceeding `maxBytes`
 * cancels the stream and rejects with {@linkcode ResponseSizeLimitError}.
 */
async function readResponseTextBounded(
  response: Response,
  maxBytes: number,
  truncateOnLimit: boolean,
): Promise<string> {
  if (!truncateOnLimit) {
    const contentLengthHeader = response.headers.get("Content-Length");
    if (contentLengthHeader !== null) {
      const parsedLen = Number(contentLengthHeader);
      if (Number.isFinite(parsedLen) && parsedLen > maxBytes) {
        await response.body?.cancel().catch(noop);
        throw new ResponseSizeLimitError(maxBytes);
      }
    }
  }
  const body = response.body;
  if (body === null) return "";
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let total = 0;
  let text = "";
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      if (total + value.byteLength > maxBytes) {
        if (truncateOnLimit) {
          const remaining = maxBytes - total;
          if (remaining > 0) text += decoder.decode(value.subarray(0, remaining), { stream: true });
          await reader.cancel().catch(noop);
          break;
        }
        await reader.cancel().catch(noop);
        throw new ResponseSizeLimitError(maxBytes);
      }
      total += value.byteLength;
      text += decoder.decode(value, { stream: true });
    }
    text += decoder.decode();
    return text;
  } finally {
    reader.releaseLock();
  }
}

/** Rebuilds a response whose body has already been consumed, so `error.response` stays readable. */
function recreateResponse(original: Response, text: string): Response {
  return new Response(text || null, {
    status: original.status,
    statusText: original.statusText,
    headers: original.headers,
  });
}

/** Shared no-op used when no abort relay is needed. */
function noop(): void {
  // Intentionally empty; a statement keeps coverage tooling from treating the call as unhit.
  return;
}

/** True when `init` has no own enumerable properties, i.e. merging it would change nothing. */
function isEmptyRequestInit(init: RequestInit): boolean {
  for (const _ in init) return false;
  return true;
}

/** Merges headers inits left to right: a later occurrence of a key overwrites the earlier one. */
function mergeHeadersInit(...inits: HeadersInit[]): Headers {
  if (inits.length === 1) return new Headers(inits[0]); // a single init needs no merging
  const merged = new Headers();
  for (const init of inits) {
    for (const [key, value] of new Headers(init)) {
      merged.set(key, value);
    }
  }
  return merged;
}

/** Merges request inits left to right: `headers` are combined, every other field is last-init-wins. */
function mergeRequestInit(...inits: RequestInit[]): RequestInit {
  const merged: RequestInit = {};
  const headersList: HeadersInit[] = [];

  for (const init of inits) {
    Object.assign(merged, init);
    if (init.headers) headersList.push(init.headers);
  }
  if (headersList.length > 0) merged.headers = mergeHeadersInit(...headersList);

  return merged;
}
