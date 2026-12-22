/**
 * Zero-node Shared Edge Backhaul & Fan-Out Relay for Hyperliquid.
 *
 * Runs identically on Bun and Node (>= 22) with zero external dependencies and requires NO
 * self-hosted Hyperliquid node (`hl-node`). Sits between your edge clients and one or more
 * upstream HTTP/WebSocket endpoints (native `api.hyperliquid.xyz` plus optional commercial
 * providers like Hydromancer, QuickNode, Dwellir, Chainstack, or HypeRPC):
 *
 * - **Edge RAM materialization**: keeps a single upstream `allMids` stream and ref-counted
 *   `l2Book` snapshots in RAM, serving `POST /info` reads for those endpoints in <1 ms with zero
 *   upstream API weight.
 * - **Metadata caching + cross-client `/info` coalescing**: wraps upstreams in
 *   {@link InfoCacheTransport} (`coalesce: true`) + {@link HedgedTransport}, so 100 concurrent
 *   edge clients asking for the same uncached `/info` query issue 1 hedged upstream request.
 * - **Shared WebSocket fan-out (`/ws`)**: ref-counts downstream subscriptions so N edge clients
 *   subscribing to the same channel share 1 upstream subscription (or 2 raced upstreams via
 *   {@link MultiWebSocketTransport}), broadcasting a single pre-encoded RFC 6455 frame buffer.
 * - **HTTP startup** uses {@link HttpTransport.warmup} alongside the WebSocket subscription.
 *   Socket reuse depends on the runtime. Signed exchange payloads are never cached.
 *
 * @example Run locally against native mainnet
 * ```sh
 * bun run .dev/edge_relay.ts --port 8787
 * ```
 *
 * @example Backhaul with an alternate provider hedged against native mainnet
 * ```sh
 * HL_RELAY_ALT_TOKEN=... bun run .dev/edge_relay.ts \
 *   --alt-url https://api.hydromancer.xyz \
 *   --alt-name hydromancer \
 *   --alt-info-types allMids,l2Book,clearinghouseState,openOrders,userFills,metaAndAssetCtxs
 * ```
 *
 * @example Point the SDK at the relay (with automatic fallback to native)
 * ```ts
 * import { HedgedTransport, HttpTransport } from "@bloxwap/hyperliquid";
 *
 * const transport = new HedgedTransport([
 *   { name: "edge", transport: new HttpTransport({ apiUrl: "http://127.0.0.1:8787" }) },
 *   { name: "native", transport: new HttpTransport() },
 * ]);
 * ```
 *
 * @module
 */

import { createHash, timingSafeEqual } from "node:crypto";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import type { AddressInfo, Socket } from "node:net";
import { parseArgs } from "node:util";
import {
  HedgedTransport,
  type HedgedUpstream,
  type HedgedUpstreamStats,
  HttpTransport,
  InfoCacheTransport,
  type ISubscription,
  MAINNET_API_URL,
  MAINNET_RPC_URL,
  MultiWebSocketTransport,
  type MultiWebSocketUpstream,
  type MultiWebSocketUpstreamStats,
  type RequestEndpoint,
  TESTNET_API_URL,
  TESTNET_RPC_URL,
  WebSocketQuota,
  WebSocketTransport,
} from "../src/transport/mod.ts";
import { encodeWsTextFrame, LoopbackWsConnection } from "./perf/_loopbackServer.ts";

const WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const PONG_FRAME = encodeWsTextFrame('{"channel":"pong"}');
const DEFAULT_MAX_BODY_BYTES = 256 * 1024;
const DEFAULT_BODY_TIMEOUT_MS = 10_000;
const DEFAULT_MAX_CLIENTS = 512;
const DEFAULT_MAX_SUBSCRIPTIONS_PER_CLIENT = 64;
const DEFAULT_MAX_SLOW_CONSUMER_BYTES = 1024 * 1024;

/**
 * Explicit allowlist of publicly multiplexable market-data WebSocket channels.
 * User-scoped channels (`orderUpdates`, `notification`, `userEvents`, `userFills`,
 * `clearinghouseState`, `openOrders`, `webData3`, etc.) and internal transport channels
 * (`subscriptionResponse`, `post`, `error`, `pong`) must NEVER be multiplexed on a shared socket.
 */
const PUBLIC_MULTIPLEX_CHANNELS: ReadonlySet<string> = new Set([
  "allMids",
  "l2Book",
  "bbo",
  "trades",
  "candle",
  "assetCtxs",
  "spotAssetCtxs",
  "activeAssetCtx",
  "activeSpotAssetCtx",
  "allDexsAssetCtxs",
  "fastAssetCtxs",
  "l2",
  "pac",
  "sac",
  "outcomeMetaUpdates",
]);

const COIN_REQUIRED_CHANNELS: ReadonlySet<string> = new Set([
  "l2Book",
  "bbo",
  "trades",
  "activeAssetCtx",
  "activeSpotAssetCtx",
  "l2",
]);

const SNAPSHOT_CHANNELS: ReadonlySet<string> = new Set([
  "allMids",
  "l2Book",
  "bbo",
  "assetCtxs",
  "spotAssetCtxs",
  "activeAssetCtx",
  "activeSpotAssetCtx",
]);

function isLoopbackHost(host: string): boolean {
  return host === "127.0.0.1" || host === "::1" || host === "localhost";
}

function redactUrl(raw: string): string {
  try {
    const parsed = new URL(raw);
    parsed.username = "";
    parsed.password = "";
    parsed.search = "";
    parsed.hash = "";
    return parsed.toString();
  } catch {
    return "<redacted>";
  }
}

function hashToken(token: string): Buffer {
  return createHash("sha256").update(token, "utf8").digest();
}

function isAuthorizedHeader(authHeader: string | undefined, expectedDigest: Buffer | undefined): boolean {
  if (expectedDigest === undefined) return true;
  if (typeof authHeader !== "string" || !authHeader.startsWith("Bearer ")) return false;
  const candidate = authHeader.slice(7);
  if (candidate.length === 0) return false;
  return timingSafeEqual(hashToken(candidate), expectedDigest);
}

function validatePublicSubscription(subscription: Record<string, unknown>): string | undefined {
  const channel = subscription.type;
  if (typeof channel !== "string" || !PUBLIC_MULTIPLEX_CHANNELS.has(channel)) {
    return `Channel "${String(channel)}" is not allowed on shared EdgeRelay`;
  }
  if (COIN_REQUIRED_CHANNELS.has(channel)) {
    if (typeof subscription.coin !== "string" || subscription.coin.length === 0) {
      return `Subscription "${channel}" requires a non-empty string coin`;
    }
  }
  if (channel === "candle") {
    if (
      typeof subscription.coin !== "string" ||
      subscription.coin.length === 0 ||
      typeof subscription.interval !== "string" ||
      subscription.interval.length === 0
    ) {
      return 'Subscription "candle" requires non-empty string coin and interval';
    }
  }
  if (channel === "allMids" && subscription.dex !== undefined) {
    if (typeof subscription.dex !== "string" || subscription.dex.length === 0) {
      return 'Subscription "allMids" dex must be a non-empty string when provided';
    }
  }
  return undefined;
}

/** Upstream definition for {@linkcode EdgeRelayOptions}. */
export interface EdgeRelayUpstream {
  /** Display name in `/metrics` and telemetry. */
  name: string;
  /** HTTP API base URL (e.g. `https://api.hyperliquid.xyz` or a provider URL). */
  apiUrl: string;
  /** Optional explorer RPC base URL. */
  rpcUrl?: string;
  /** Optional WebSocket URL (e.g. `wss://api.hyperliquid.xyz/ws`). */
  wsUrl?: string;
  /** Optional static headers (e.g. `Authorization: Bearer ...`). */
  headers?: Record<string, string>;
  /** Supported HTTP endpoints. Defaults to `["info", "exchange", "explorer"]`. */
  endpoints?: readonly RequestEndpoint[];
  /** Optional `info` request type allowlist (for partial providers). */
  infoTypes?: readonly string[];
}

/** Configuration options for {@linkcode createEdgeRelay}. */
export interface EdgeRelayOptions {
  /** Bind address. Default `"127.0.0.1"`. */
  host?: string;
  /** Bind port (`0` selects an ephemeral OS port). Default `8787`. */
  port?: number;
  /** Target Hyperliquid network when using default upstreams. Default `false` (mainnet). */
  isTestnet?: boolean;
  /** Upstream endpoints (defaults to native Hyperliquid mainnet/testnet). */
  upstreams?: readonly EdgeRelayUpstream[];
  /** TTL in ms for cached slow metadata (`meta`, `spotMeta`, etc.). Default `60_000`. */
  cacheTtlMs?: number;
  /** Maximum age in ms to serve `POST /info { type: "allMids" }` from live WS RAM. Default `5_000`. */
  maxMidsAgeMs?: number;
  /** Maximum age in ms to serve standard `POST /info { type: "l2Book" }` from live WS RAM. Default `2_000`. */
  maxBookAgeMs?: number;
  /** Keep an always-on upstream `allMids` subscription to materialize mids in RAM. Default `true`. */
  prewarmMids?: boolean;
  /** Read hedging delay policy passed to {@linkcode HedgedTransport}. Default `"adaptive"`. */
  hedgeDelayMs?: number | "adaptive" | null;
  /** Exchange write policy passed to {@linkcode HedgedTransport}. Default `"primary"`. */
  exchangePolicy?: "primary" | "race";
  /** Multi-WS delivery mode when 2+ WS upstreams are configured. Default `"auto"`. */
  wsMode?: "auto" | "race" | "standby";
  /** Standby stall cutover timeout in ms. Default `3_000`. */
  wsStallTimeoutMs?: number | null;
  /** HTTP request timeout in ms. Default `10_000`. */
  timeoutMs?: number;
  /** Pre-warm upstream HTTP pools on `start()`. Default `true`. */
  warmupOnStart?: boolean;
  /** Optional bearer token required on HTTP and WS endpoints (mandatory when binding non-loopback). */
  authToken?: string;
  /** Optional explicit list of allowed browser `Origin` values (default: none — cross-origin requests rejected). */
  allowedOrigins?: readonly string[];
  /** Maximum HTTP POST request body size in bytes. Default `262_144` (256 KiB). */
  maxBodyBytes?: number;
  /** Maximum concurrent downstream WebSocket clients. Default `512`. */
  maxClients?: number;
  /** Maximum active topic subscriptions per downstream client. Default `64`. */
  maxSubscriptionsPerClient?: number;
  /** Maximum buffered outbound bytes per slow WebSocket consumer before eviction. Default `1_048_576` (1 MiB). */
  maxSlowConsumerBytes?: number;
  /** Optional custom `WebSocket` factory for tests. */
  webSocketFactory?: (url: string, protocols?: string | string[]) => WebSocket;
}

/** Live relay metrics exposed on `GET /metrics` and {@linkcode EdgeRelay.metrics}. */
export interface EdgeRelayMetrics {
  uptimeMs: number;
  httpInfoTotal: number;
  httpInfoRamHits: number;
  httpInfoUpstreamRequests: number;
  httpExchangeTotal: number;
  httpExplorerTotal: number;
  wsPostTotal: number;
  downstreamWsClients: number;
  downstreamSubCount: number;
  upstreamSubCount: number;
  wsFanoutRatio: number;
  wsFramesBroadcast: number;
  ramMidsWarm: boolean;
  ramBooksWarm: number;
  httpUpstreams: HedgedUpstreamStats[];
  wsUpstreams: MultiWebSocketUpstreamStats[];
}

interface FanoutTopic {
  readonly key: string;
  readonly channel: string;
  readonly subscription: Record<string, unknown>;
  readonly clients: Set<LoopbackWsConnection>;
  readonly confirmFrame: Buffer;
  pinned: boolean;
  confirmed: boolean;
  pendingClients: Set<LoopbackWsConnection>;
  lastFrameBuf: Buffer | undefined;
  replayUntil?: number;
  upstreamHandle: ISubscription | undefined;
  upstreamPromise: Promise<void> | undefined;
}

/** Canonicalizes a JSON value with sorted object keys for deterministic subscription dedup. */
function canonicalJson(value: unknown): string {
  if (value === null || typeof value !== "object") return JSON.stringify(value);
  if (Array.isArray(value)) return `[${value.map(canonicalJson).join(",")}]`;
  const entries = Object.entries(value as Record<string, unknown>)
    .filter(([, v]) => v !== undefined)
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  return `{${entries.map(([k, v]) => `${JSON.stringify(k)}:${canonicalJson(v)}`).join(",")}}`;
}

class BodyLimitError extends Error {
  readonly status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

/** Reads the UTF-8 body of an incoming HTTP request with strict byte and timeout caps. */
function readBody(req: IncomingMessage, maxBytes: number, timeoutMs: number): Promise<string> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    let total = 0;
    let settled = false;

    const fail = (err: Error): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      req.pause();
      reject(err);
    };

    const timer = setTimeout(() => {
      fail(new BodyLimitError(408, "Request body read timed out"));
    }, timeoutMs);

    req.on("data", (chunk: Buffer) => {
      if (settled) return;
      total += chunk.length;
      if (total > maxBytes) {
        fail(new BodyLimitError(413, `Request body exceeds ${maxBytes} byte limit`));
        return;
      }
      chunks.push(chunk);
    });
    req.on("end", () => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve(Buffer.concat(chunks, total).toString("utf8"));
    });
    req.on("error", (err) => fail(err));
  });
}

function sendJson(
  res: ServerResponse,
  status: number,
  jsonText: string,
  allowedOrigin?: string,
  closeConn = false,
): void {
  const buf = Buffer.from(jsonText, "utf8");
  const headers: Record<string, string> = {
    "Content-Type": "application/json",
    "Content-Length": String(buf.length),
  };
  if (closeConn) headers.Connection = "close";
  if (allowedOrigin !== undefined) {
    headers["Access-Control-Allow-Origin"] = allowedOrigin;
    headers.Vary = "Origin";
  }
  res.writeHead(status, headers);
  res.end(buf);
}

/** Shared edge backhaul, RAM state cache, coalescing proxy, and WebSocket fan-out server. */
export class EdgeRelay {
  readonly host: string;
  readonly isTestnet: boolean;

  private readonly _port: number;
  private readonly _server: Server;
  private readonly _httpTransports: HttpTransport[];
  private readonly _hedgedHttp: HedgedTransport;
  private readonly _infoTransport: InfoCacheTransport<RequestEndpoint>;
  private readonly _wsTransports: WebSocketTransport[];
  private readonly _multiWs: MultiWebSocketTransport | undefined;
  private readonly _maxMidsAgeMs: number;
  private readonly _maxBookAgeMs: number;
  private readonly _prewarmMids: boolean;
  private readonly _warmupOnStart: boolean;
  private readonly _authTokenDigest: Buffer | undefined;
  private readonly _allowedOrigins: ReadonlySet<string>;
  private readonly _maxBodyBytes: number;
  private readonly _maxClients: number;
  private readonly _maxSubscriptionsPerClient: number;
  private readonly _maxSlowConsumerBytes: number;

  private readonly _clients: Set<LoopbackWsConnection> = new Set();
  private readonly _clientTopics: Map<LoopbackWsConnection, Set<FanoutTopic>> = new Map();
  private readonly _topics: Map<string, FanoutTopic> = new Map();

  private _ramMids: { json: string; updatedAt: number } | undefined;
  private readonly _ramBooks: Map<string, { json: string; updatedAt: number; time: number }> = new Map();

  private _startedAt = 0;
  private _boundPort = 0;
  private _nextConnId = 1;
  private _httpInfoTotal = 0;
  private _httpInfoRamHits = 0;
  private _httpInfoUpstreamRequests = 0;
  private _httpExchangeTotal = 0;
  private _httpExplorerTotal = 0;
  private _wsPostTotal = 0;
  private _wsFramesBroadcast = 0;

  constructor(options: EdgeRelayOptions = {}) {
    this.host = options.host ?? "127.0.0.1";
    this._port = options.port ?? 8787;
    this.isTestnet = options.isTestnet ?? false;
    this._maxMidsAgeMs = options.maxMidsAgeMs ?? 5_000;
    this._maxBookAgeMs = options.maxBookAgeMs ?? 2_000;
    this._prewarmMids = options.prewarmMids ?? true;
    this._warmupOnStart = options.warmupOnStart ?? true;
    if (!isLoopbackHost(this.host) && (!options.authToken || options.authToken.length === 0)) {
      throw new Error("EdgeRelay: authToken is required when binding to a non-loopback host");
    }
    this._authTokenDigest =
      options.authToken && options.authToken.length > 0 ? hashToken(options.authToken) : undefined;
    this._allowedOrigins = new Set(options.allowedOrigins ?? []);
    this._maxBodyBytes = options.maxBodyBytes ?? DEFAULT_MAX_BODY_BYTES;
    this._maxClients = options.maxClients ?? DEFAULT_MAX_CLIENTS;
    this._maxSubscriptionsPerClient = options.maxSubscriptionsPerClient ?? DEFAULT_MAX_SUBSCRIPTIONS_PER_CLIENT;
    this._maxSlowConsumerBytes = options.maxSlowConsumerBytes ?? DEFAULT_MAX_SLOW_CONSUMER_BYTES;

    const upstreams: readonly EdgeRelayUpstream[] =
      options.upstreams && options.upstreams.length > 0
        ? options.upstreams
        : [
            {
              name: "native",
              apiUrl: this.isTestnet ? TESTNET_API_URL : MAINNET_API_URL,
              rpcUrl: this.isTestnet ? TESTNET_RPC_URL : MAINNET_RPC_URL,
              wsUrl: this.isTestnet ? "wss://api.hyperliquid-testnet.xyz/ws" : "wss://api.hyperliquid.xyz/ws",
            },
          ];

    this._httpTransports = [];
    const hedgedEntries: HedgedUpstream<RequestEndpoint>[] = [];
    this._wsTransports = [];
    const wsEntries: MultiWebSocketUpstream[] = [];

    for (const u of upstreams) {
      const http = new HttpTransport({
        isTestnet: this.isTestnet,
        apiUrl: u.apiUrl,
        rpcUrl: u.rpcUrl ?? (this.isTestnet ? TESTNET_RPC_URL : MAINNET_RPC_URL),
        timeout: options.timeoutMs ?? 10_000,
        fetchOptions: u.headers ? { headers: u.headers } : undefined,
        retryOnRateLimit: { maxRetries: 2, maxDelayMs: 1_000 },
      });
      this._httpTransports.push(http);
      hedgedEntries.push({
        name: u.name,
        transport: http,
        endpoints: u.endpoints,
        infoTypes: u.infoTypes,
      });

      if (u.wsUrl !== undefined) {
        const ws = new WebSocketTransport({
          isTestnet: this.isTestnet,
          url: u.wsUrl,
          timeout: options.timeoutMs ?? 10_000,
          quota: new WebSocketQuota(),
          webSocketFactory: options.webSocketFactory,
        });
        this._wsTransports.push(ws);
        wsEntries.push({ name: u.name, transport: ws });
      }
    }

    this._hedgedHttp = new HedgedTransport(hedgedEntries, {
      hedgeDelayMs: options.hedgeDelayMs ?? "adaptive",
      exchangePolicy: options.exchangePolicy ?? "primary",
    });
    // Wraps HedgedTransport with slow-metadata TTL caching AND cross-client in-flight coalescing.
    this._infoTransport = new InfoCacheTransport(this._hedgedHttp, {
      ttl: options.cacheTtlMs ?? 60_000,
      coalesce: true,
    });
    this._multiWs =
      wsEntries.length > 0
        ? new MultiWebSocketTransport(wsEntries, {
            mode: options.wsMode ?? "auto",
            stallTimeoutMs: options.wsStallTimeoutMs === undefined ? 3_000 : options.wsStallTimeoutMs,
          })
        : undefined;

    this._server = createServer((req, res) => {
      void this._handleHttp(req, res);
    });
    this._server.keepAliveTimeout = 60_000;
    this._server.headersTimeout = 10_000;
    this._server.requestTimeout = 30_000;
    this._server.on("upgrade", (req, socket: Socket, head) => {
      this._handleUpgrade(req, socket, head);
    });
  }

  get port(): number {
    return this._boundPort;
  }

  get httpUrl(): string {
    return `http://${this.host}:${this._boundPort}`;
  }

  get wsUrl(): string {
    return `ws://${this.host}:${this._boundPort}/ws`;
  }

  /** Starts listening, warms upstream HTTP pools, and optionally pins the shared `allMids` stream. */
  async start(): Promise<void> {
    this._startedAt = performance.now();
    await new Promise<void>((resolve, reject) => {
      this._server.once("error", reject);
      this._server.listen(this._port, this.host, () => {
        this._server.off("error", reject);
        const addr = this._server.address() as AddressInfo;
        this._boundPort = addr.port;
        resolve();
      });
    });

    // HTTP and WebSocket setup are independent. Failures can recover on demand.
    const warmups = this._warmupOnStart ? this._httpTransports.map((t) => t.warmup({ endpoint: "info" })) : [];
    if (this._prewarmMids && this._multiWs !== undefined) warmups.push(this._pinAllMids());
    await Promise.allSettled(warmups);
  }

  /** Stops accepting traffic, closes all downstream sockets, and shuts down upstream transports. */
  async close(): Promise<void> {
    for (const client of [...this._clients]) {
      client.cleanRotate("Relay shutting down");
      client.socket.destroy();
    }
    this._clients.clear();
    this._clientTopics.clear();

    const unsubTasks: Promise<unknown>[] = [];
    for (const topic of this._topics.values()) {
      if (topic.upstreamHandle !== undefined) {
        unsubTasks.push(topic.upstreamHandle.unsubscribe().catch(() => {}));
      }
    }
    this._topics.clear();
    await Promise.allSettled(unsubTasks);

    for (const ws of this._wsTransports) ws.close();
    await new Promise<void>((resolve) => this._server.close(() => resolve()));
  }

  /** Returns current edge-cache, coalescing, fan-out, and upstream health metrics. */
  metrics(): EdgeRelayMetrics {
    let downstreamSubCount = 0;
    for (const topic of this._topics.values()) downstreamSubCount += topic.clients.size;
    const upstreamSubCount = this._topics.size;
    return {
      uptimeMs: this._startedAt === 0 ? 0 : Math.round(performance.now() - this._startedAt),
      httpInfoTotal: this._httpInfoTotal,
      httpInfoRamHits: this._httpInfoRamHits,
      httpInfoUpstreamRequests: this._httpInfoUpstreamRequests,
      httpExchangeTotal: this._httpExchangeTotal,
      httpExplorerTotal: this._httpExplorerTotal,
      wsPostTotal: this._wsPostTotal,
      downstreamWsClients: this._clients.size,
      downstreamSubCount,
      upstreamSubCount,
      wsFanoutRatio: upstreamSubCount === 0 ? 0 : Number((downstreamSubCount / upstreamSubCount).toFixed(2)),
      wsFramesBroadcast: this._wsFramesBroadcast,
      ramMidsWarm: this._ramMids !== undefined,
      ramBooksWarm: this._ramBooks.size,
      httpUpstreams: this._hedgedHttp.stats(),
      wsUpstreams: this._multiWs ? this._multiWs.stats() : [],
    };
  }

  // ---------------------------------------------------------------------------
  // HTTP handling: RAM cache + coalesced /info + pre-warmed /exchange fast lane
  // ---------------------------------------------------------------------------

  private async _handleHttp(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const urlPath = (req.url ?? "/").split("?")[0]!;
    const originHeader = typeof req.headers.origin === "string" ? req.headers.origin : undefined;
    let allowedOrigin: string | undefined;

    if (originHeader !== undefined) {
      if (!this._allowedOrigins.has(originHeader)) {
        sendJson(res, 403, '{"error":"Origin not allowed"}');
        return;
      }
      allowedOrigin = originHeader;
    }

    if (req.method === "OPTIONS") {
      if (allowedOrigin === undefined) {
        sendJson(res, 403, '{"error":"Origin not allowed"}');
        return;
      }
      res.writeHead(204, {
        "Access-Control-Allow-Origin": allowedOrigin,
        Vary: "Origin",
        "Access-Control-Allow-Methods": "GET, POST, HEAD, OPTIONS",
        "Access-Control-Allow-Headers": "Content-Type, Authorization",
      });
      res.end();
      return;
    }

    if (!isAuthorizedHeader(req.headers.authorization, this._authTokenDigest)) {
      sendJson(res, 403, '{"error":"Forbidden"}', allowedOrigin);
      return;
    }

    if (req.method === "HEAD") {
      res.writeHead(200, { "Content-Length": "0" });
      res.end();
      return;
    }

    if (req.method === "GET" && urlPath === "/health") {
      sendJson(res, 200, JSON.stringify({ ok: true, uptimeMs: this.metrics().uptimeMs }), allowedOrigin);
      return;
    }

    if (req.method === "GET" && urlPath === "/metrics") {
      sendJson(res, 200, JSON.stringify(this.metrics(), null, 2), allowedOrigin);
      return;
    }

    if (req.method !== "POST") {
      sendJson(res, 405, '{"error":"Method not allowed"}', allowedOrigin);
      return;
    }

    let payload: unknown;
    try {
      const raw = await readBody(req, this._maxBodyBytes, DEFAULT_BODY_TIMEOUT_MS);
      payload = JSON.parse(raw);
    } catch (error) {
      if (error instanceof BodyLimitError) {
        sendJson(res, error.status, JSON.stringify({ error: error.message }), allowedOrigin, true);
        return;
      }
      sendJson(res, 400, '{"error":"Invalid JSON body"}', allowedOrigin);
      return;
    }

    try {
      if (urlPath === "/info") {
        if (
          typeof payload === "object" &&
          payload !== null &&
          (payload as { type?: unknown }).type === "fileSnapshot"
        ) {
          sendJson(res, 403, '{"error":"RPC type fileSnapshot is blocked"}', allowedOrigin);
          return;
        }
        const resultJson = await this._serveInfoJson(payload);
        sendJson(res, 200, resultJson, allowedOrigin);
        return;
      }
      if (urlPath === "/exchange") {
        this._httpExchangeTotal++;
        const data = await this._hedgedHttp.request("exchange", payload);
        sendJson(res, 200, JSON.stringify(data), allowedOrigin);
        return;
      }
      if (urlPath === "/explorer") {
        this._httpExplorerTotal++;
        const data = await this._hedgedHttp.request("explorer", payload);
        sendJson(res, 200, JSON.stringify(data), allowedOrigin);
        return;
      }
      sendJson(res, 404, '{"error":"Not found"}', allowedOrigin);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      sendJson(res, 502, JSON.stringify({ error: message }), allowedOrigin);
    }
  }

  /** Serves an `/info` payload from RAM when warm, else through InfoCacheTransport + HedgedTransport. */
  private async _serveInfoJson(payload: unknown): Promise<string> {
    this._httpInfoTotal++;
    const ramHit = this._tryRamInfo(payload);
    if (ramHit !== undefined) {
      this._httpInfoRamHits++;
      return ramHit;
    }
    this._httpInfoUpstreamRequests++;
    const data = await this._infoTransport.request("info", payload);
    return JSON.stringify(data);
  }

  private _fresh(time: number): boolean {
    const age = Date.now() - time;
    return Number.isSafeInteger(time) && age >= -1000 && age <= this._maxBookAgeMs;
  }

  private _tryRamInfo(payload: unknown): string | undefined {
    if (typeof payload !== "object" || payload === null) return undefined;
    const req = payload as { type?: unknown; coin?: unknown; dex?: unknown; nSigFigs?: unknown; mantissa?: unknown };
    const now = performance.now();

    if (req.type === "allMids" && req.dex === undefined && this._ramMids !== undefined) {
      if (now - this._ramMids.updatedAt <= this._maxMidsAgeMs) {
        return this._ramMids.json;
      }
    }

    if (
      req.type === "l2Book" &&
      typeof req.coin === "string" &&
      (req.nSigFigs === undefined || req.nSigFigs === null) &&
      (req.mantissa === undefined || req.mantissa === null)
    ) {
      const cached = this._ramBooks.get(req.coin);
      if (cached !== undefined && now - cached.updatedAt <= this._maxBookAgeMs && this._fresh(cached.time)) {
        return cached.json;
      }
    }
    return undefined;
  }

  // ---------------------------------------------------------------------------
  // WebSocket handling: ref-counted shared fan-out + edge-cached WS posts
  // ---------------------------------------------------------------------------

  private _handleUpgrade(req: IncomingMessage, socket: Socket, head: Buffer): void {
    const urlPath = (req.url ?? "/").split("?")[0]!;
    if (urlPath !== "/ws") {
      socket.end("HTTP/1.1 404 Not Found\r\n\r\n");
      return;
    }
    const originHeader = typeof req.headers.origin === "string" ? req.headers.origin : undefined;
    if (originHeader !== undefined && !this._allowedOrigins.has(originHeader)) {
      socket.end("HTTP/1.1 403 Forbidden\r\n\r\n");
      return;
    }
    if (!isAuthorizedHeader(req.headers.authorization, this._authTokenDigest)) {
      socket.end("HTTP/1.1 403 Forbidden\r\n\r\n");
      return;
    }
    if (this._clients.size >= this._maxClients) {
      socket.end("HTTP/1.1 503 Service Unavailable\r\n\r\n");
      return;
    }
    const key = req.headers["sec-websocket-key"];
    if (typeof key !== "string") {
      socket.end("HTTP/1.1 400 Bad Request\r\n\r\n");
      return;
    }
    const accept = createHash("sha1")
      .update(key + WS_GUID)
      .digest("base64");
    socket.write(
      "HTTP/1.1 101 Switching Protocols\r\n" +
        "Upgrade: websocket\r\n" +
        "Connection: Upgrade\r\n" +
        `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
    );

    const connId = this._nextConnId++;
    const conn = new LoopbackWsConnection(
      connId,
      socket,
      head,
      (text) => {
        void this._handleWsMessage(conn, text);
      },
      () => {
        this._handleWsClose(conn);
      },
      { maxFrameBytes: this._maxBodyBytes, maxMessageBytes: this._maxBodyBytes * 4 },
    );
    this._clients.add(conn);
    this._clientTopics.set(conn, new Set());
  }

  private async _handleWsMessage(conn: LoopbackWsConnection, text: string): Promise<void> {
    let msg: {
      method?: string;
      subscription?: Record<string, unknown>;
      id?: number;
      request?: { type?: string; payload?: unknown };
    };
    try {
      msg = JSON.parse(text);
    } catch {
      return;
    }

    if (msg.method === "ping") {
      conn.sendRawFrame(PONG_FRAME);
      return;
    }

    if (msg.method === "subscribe" && msg.subscription && typeof msg.subscription.type === "string") {
      await this._subscribeClient(conn, msg.subscription);
      return;
    }

    if (msg.method === "unsubscribe" && msg.subscription && typeof msg.subscription.type === "string") {
      this._unsubscribeClient(conn, msg.subscription);
      return;
    }

    if (msg.method === "post" && typeof msg.id === "number" && msg.request) {
      this._wsPostTotal++;
      await this._handleWsPost(conn, msg.id, msg.request);
    }
  }

  private async _handleWsPost(
    conn: LoopbackWsConnection,
    id: number,
    request: { type?: string; payload?: unknown },
  ): Promise<void> {
    try {
      if (request.type === "info") {
        if (
          typeof request.payload === "object" &&
          request.payload !== null &&
          (request.payload as { type?: unknown }).type === "fileSnapshot"
        ) {
          conn.sendText(
            JSON.stringify({
              channel: "post",
              data: { id, response: { type: "error", payload: "RPC type fileSnapshot is blocked" } },
            }),
          );
          return;
        }
        const resultJson = await this._serveInfoJson(request.payload);
        const infoType =
          typeof request.payload === "object" &&
          request.payload !== null &&
          typeof (request.payload as { type?: unknown }).type === "string"
            ? (request.payload as { type: string }).type
            : "info";
        conn.sendText(
          `{"channel":"post","data":{"id":${id},"response":{"type":"info","payload":{"type":${JSON.stringify(infoType)},"data":${resultJson}}}}}`,
        );
        return;
      }
      if (request.type === "action") {
        this._httpExchangeTotal++;
        const data = await this._hedgedHttp.request("exchange", request.payload);
        conn.sendText(
          JSON.stringify({
            channel: "post",
            data: { id, response: { type: "action", payload: data } },
          }),
        );
        return;
      }
      conn.sendText(
        JSON.stringify({
          channel: "post",
          data: { id, response: { type: "error", payload: `Unsupported post request type: ${String(request.type)}` } },
        }),
      );
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      conn.sendText(
        JSON.stringify({
          channel: "post",
          data: { id, response: { type: "error", payload: message } },
        }),
      );
    }
  }

  private async _pinAllMids(): Promise<void> {
    const subscription = { type: "allMids" };
    const topic = this._getOrCreateTopic(subscription, true);
    await topic.upstreamPromise;
  }

  private _getOrCreateTopic(subscription: Record<string, unknown>, pinned: boolean): FanoutTopic {
    const channel = String(subscription.type);
    const key = canonicalJson(subscription);
    const existing = this._topics.get(key);
    if (existing !== undefined) {
      if (pinned) existing.pinned = true;
      return existing;
    }

    const topic: FanoutTopic = {
      key,
      channel,
      subscription,
      clients: new Set(),
      confirmFrame: encodeWsTextFrame(
        JSON.stringify({
          channel: "subscriptionResponse",
          data: { method: "subscribe", subscription },
        }),
      ),
      pinned,
      confirmed: false,
      pendingClients: new Set(),
      lastFrameBuf: undefined,
      upstreamHandle: undefined,
      upstreamPromise: undefined,
    };
    this._topics.set(key, topic);

    if (this._multiWs === undefined) {
      topic.upstreamPromise = Promise.reject(new Error("No WebSocket upstream configured"));
      return topic;
    }

    topic.upstreamPromise = this._multiWs
      .subscribe<unknown>(
        channel,
        subscription,
        (event) => {
          this._onUpstreamFrame(topic, event.detail);
        },
        {
          onError: (error) => {
            const errBuf = encodeWsTextFrame(JSON.stringify({ channel: "error", data: error.message }));
            for (const client of topic.clients) client.sendRawFrame(errBuf);
            this._topics.delete(topic.key);
          },
        },
      )
      .then(
        (handle) => {
          if (this._topics.get(topic.key) !== topic) {
            void handle.unsubscribe().catch(() => {});
            return;
          }
          topic.upstreamHandle = handle;
          topic.confirmed = true;
          for (const client of topic.pendingClients) {
            if (!client.closed) {
              topic.clients.add(client);
              client.sendRawFrame(topic.confirmFrame);
              if (topic.lastFrameBuf !== undefined && performance.now() <= (topic.replayUntil ?? 0))
                client.sendRawFrame(topic.lastFrameBuf);
            }
          }
          topic.pendingClients.clear();
        },
        (error: unknown) => {
          const msg = error instanceof Error ? error.message : String(error);
          const errBuf = encodeWsTextFrame(JSON.stringify({ channel: "error", data: msg }));
          for (const client of topic.pendingClients) {
            this._clientTopics.get(client)?.delete(topic);
            if (!client.closed) client.sendRawFrame(errBuf);
          }
          topic.pendingClients.clear();
          this._topics.delete(topic.key);
        },
      );

    return topic;
  }

  private _onUpstreamFrame(topic: FanoutTopic, detail: unknown): void {
    // Never broadcast or cache frames on unconfirmed topics.
    if (!topic.confirmed) return;

    const now = performance.now();

    // Validate per-frame discriminators against topic.subscription to prevent cross-topic
    // RAM cache and stream poisoning when upstream channels share bare or coin-only routes.
    if (topic.channel === "allMids") {
      if (typeof detail !== "object" || detail === null) return;
      const frameDex = (detail as { dex?: unknown }).dex || undefined;
      const topicDex = topic.subscription.dex || undefined;
      if (frameDex !== topicDex) return;

      if (topicDex === undefined) {
        const mids = (detail as { mids?: unknown }).mids;
        if (mids !== undefined && typeof mids === "object" && mids !== null) {
          this._ramMids = { json: JSON.stringify(mids), updatedAt: now };
        }
      }
    } else if (topic.channel === "l2Book") {
      if (typeof detail !== "object" || detail === null) return;
      const frame = detail as { time?: unknown; coin?: unknown; spread?: unknown; fast?: unknown };
      if (frame.coin !== topic.subscription.coin) return;
      if ((frame.spread !== undefined) !== (topic.subscription.nSigFigs != null)) return;
      if (Boolean(frame.fast) !== Boolean(topic.subscription.fast)) return;

      if (
        (topic.subscription.nSigFigs === undefined || topic.subscription.nSigFigs === null) &&
        (topic.subscription.mantissa === undefined || topic.subscription.mantissa === null) &&
        !topic.subscription.fast &&
        typeof topic.subscription.coin === "string" &&
        typeof frame.time === "number" &&
        this._fresh(frame.time)
      ) {
        const prev = this._ramBooks.get(topic.subscription.coin);
        if (prev === undefined || frame.time > prev.time) {
          this._ramBooks.set(topic.subscription.coin, {
            json: JSON.stringify(detail),
            updatedAt: now,
            time: frame.time,
          });
        }
      }
    }

    const encoded = encodeWsTextFrame(JSON.stringify({ channel: topic.channel, data: detail }));
    if (SNAPSHOT_CHANNELS.has(topic.channel)) {
      const time = (detail as { time?: number } | null)?.time;
      const lifetime = topic.channel === "allMids" ? this._maxMidsAgeMs : this._maxBookAgeMs;
      topic.replayUntil = now + Math.min(lifetime, typeof time === "number" ? time + lifetime - Date.now() : lifetime);
      topic.lastFrameBuf = encoded;
    }

    for (const client of [...topic.clients]) {
      if (client.closed) {
        this._detachClientFromTopic(client, topic);
        continue;
      }
      if (client.socket.writableLength > this._maxSlowConsumerBytes) {
        client.forceDestroy();
        this._handleWsClose(client);
        continue;
      }
      client.sendRawFrame(encoded);
      this._wsFramesBroadcast++;
    }
  }

  private async _subscribeClient(conn: LoopbackWsConnection, subscription: Record<string, unknown>): Promise<void> {
    const validationErr = validatePublicSubscription(subscription);
    if (validationErr !== undefined) {
      conn.sendText(JSON.stringify({ channel: "error", data: validationErr }));
      return;
    }

    const clientTopics = this._clientTopics.get(conn);
    if (clientTopics === undefined || conn.closed) return;

    const key = canonicalJson(subscription);
    const existing = this._topics.get(key);
    if (existing !== undefined && (existing.clients.has(conn) || existing.pendingClients.has(conn))) {
      if (existing.confirmed) conn.sendRawFrame(existing.confirmFrame);
      return;
    }
    if (clientTopics.size >= this._maxSubscriptionsPerClient) {
      conn.sendText(
        JSON.stringify({
          channel: "error",
          data: `Subscription limit (${this._maxSubscriptionsPerClient}) exceeded`,
        }),
      );
      return;
    }

    const topic = this._getOrCreateTopic(subscription, false);
    clientTopics.add(topic);

    if (topic.confirmed) {
      topic.clients.add(conn);
      // Zero upstream RTT: confirm immediately and replay the latest warm snapshot if present.
      conn.sendRawFrame(topic.confirmFrame);
      if (topic.lastFrameBuf !== undefined && performance.now() <= (topic.replayUntil ?? 0))
        conn.sendRawFrame(topic.lastFrameBuf);
      return;
    }
    topic.pendingClients.add(conn);
    await topic.upstreamPromise;
  }

  private _unsubscribeClient(conn: LoopbackWsConnection, subscription: Record<string, unknown>): void {
    const key = canonicalJson(subscription);
    const topic = this._topics.get(key);
    conn.sendText(
      JSON.stringify({
        channel: "subscriptionResponse",
        data: { method: "unsubscribe", subscription },
      }),
    );
    if (topic === undefined) return;
    this._detachClientFromTopic(conn, topic);
  }

  private _handleWsClose(conn: LoopbackWsConnection): void {
    this._clients.delete(conn);
    const subscribed = this._clientTopics.get(conn);
    this._clientTopics.delete(conn);
    if (subscribed === undefined) return;
    for (const topic of subscribed) this._detachClientFromTopic(conn, topic);
  }

  private _detachClientFromTopic(conn: LoopbackWsConnection, topic: FanoutTopic): void {
    topic.clients.delete(conn);
    topic.pendingClients.delete(conn);
    this._clientTopics.get(conn)?.delete(topic);
    if (topic.clients.size === 0 && topic.pendingClients.size === 0 && !topic.pinned) {
      this._topics.delete(topic.key);
      if (topic.upstreamHandle !== undefined) {
        void topic.upstreamHandle.unsubscribe().catch(() => {});
      }
    }
  }
}

/** Creates and starts an {@linkcode EdgeRelay} instance. */
export async function createEdgeRelay(options?: EdgeRelayOptions): Promise<EdgeRelay> {
  const relay = new EdgeRelay(options);
  await relay.start();
  return relay;
}

// =============================================================================
// CLI entrypoint (Bun & Node)
// =============================================================================

async function main(): Promise<void> {
  const { values } = parseArgs({
    options: {
      host: { type: "string", default: "127.0.0.1" },
      port: { type: "string", default: "8787" },
      testnet: { type: "boolean", default: false },
      "alt-url": { type: "string" },
      "alt-ws": { type: "string" },
      "alt-name": { type: "string", default: "alt" },
      "alt-info-types": { type: "string" },
      "exchange-policy": { type: "string", default: "primary" },
      "cache-ttl": { type: "string", default: "60000" },
    },
  });

  const isTestnet = Boolean(values.testnet);
  const upstreams: EdgeRelayUpstream[] = [];

  if (values["alt-url"]) {
    const token = process.env.HL_RELAY_ALT_TOKEN;
    const infoTypes = values["alt-info-types"]
      ?.split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    upstreams.push({
      name: values["alt-name"],
      apiUrl: values["alt-url"],
      wsUrl: values["alt-ws"],
      headers: token ? { Authorization: `Bearer ${token}` } : undefined,
      endpoints: infoTypes && infoTypes.length > 0 ? ["info"] : ["info", "exchange"],
      infoTypes: infoTypes && infoTypes.length > 0 ? infoTypes : undefined,
    });
  }

  upstreams.push({
    name: "native",
    apiUrl: isTestnet ? TESTNET_API_URL : MAINNET_API_URL,
    rpcUrl: isTestnet ? TESTNET_RPC_URL : MAINNET_RPC_URL,
    wsUrl: isTestnet ? "wss://api.hyperliquid-testnet.xyz/ws" : "wss://api.hyperliquid.xyz/ws",
  });

  const relayToken = process.env.HL_RELAY_TOKEN;
  if (!relayToken) {
    throw new Error("Set HL_RELAY_TOKEN");
  }
  const allowedOrigins = process.env.HL_RELAY_ALLOWED_ORIGINS?.split(",")
    .map((s) => s.trim())
    .filter(Boolean);

  const relay = await createEdgeRelay({
    host: values.host,
    port: Number(values.port),
    isTestnet,
    upstreams,
    authToken: relayToken,
    allowedOrigins,
    cacheTtlMs: Number(values["cache-ttl"]),
    exchangePolicy: values["exchange-policy"] === "race" ? "race" : "primary",
  });

  console.log(`Hyperliquid Edge Relay listening on ${relay.httpUrl} (WS: ${relay.wsUrl})`);
  console.log(`Upstreams: ${upstreams.map((u) => `${u.name} (${redactUrl(u.apiUrl)})`).join(", ")}`);
  console.log(`Metrics: ${relay.httpUrl}/metrics  |  Health: ${relay.httpUrl}/health`);

  const shutdown = (): void => {
    void relay.close().then(() => process.exit(0));
  };
  process.on("SIGINT", shutdown);
  process.on("SIGTERM", shutdown);
}

const isDirectEntry =
  typeof process !== "undefined" &&
  typeof process.argv[1] === "string" &&
  (process.argv[1].endsWith("/edge_relay.ts") || process.argv[1].endsWith("\\edge_relay.ts"));
if (isDirectEntry) {
  void main();
}
