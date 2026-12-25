import type { L2Snapshot } from "../api/subscription/_methods/l2.ts";
import { type IRequestTransport, TransportError } from "../transport/_base.ts";
import { HttpTransport } from "../transport/http/mod.ts";
import { resolveRuntime, type Runtime } from "../transport/runtime.ts";
import { snapshot, type CoreBook } from "./book.ts";

// Keep this explicit. The local node includes file-writing RPCs that must never
// be reachable via an arbitrary Info payload forwarded from another process.
const supported = new Set([
  "meta",
  "spotMeta",
  "clearinghouseState",
  "spotClearinghouseState",
  "openOrders",
  "exchangeStatus",
  "frontendOpenOrders",
  "liquidatable",
  "activeAssetData",
  "maxMarketOrderNtls",
  "vaultSummaries",
  "userVaultEquities",
  "leadingVaults",
  "extraAgents",
  "subAccounts",
  "userFees",
  "userRateLimit",
  "spotDeployState",
  "perpDeployAuctionStatus",
  "delegations",
  "delegatorSummary",
  "maxBuilderFee",
  "userToMultiSigSigners",
  "userRole",
  "perpsAtOpenInterestCap",
  "validatorL1Votes",
  "marginTable",
  "perpDexs",
]);

/** One complete publication from the optional Rust order book process. */
export interface NodeBookFrame extends L2Snapshot {
  height: number;
}

/** The process emits every tracked market on each completed block, including unchanged books. */
export class NodeBookFeed {
  private readonly books = new Map<string, { height: number; book: CoreBook }>();
  constructor(private readonly onBook?: (frame: NodeBookFrame) => void) {}
  ingest(frame: NodeBookFrame): void {
    try {
      if (
        typeof frame !== "object" ||
        frame === null ||
        typeof frame.coin !== "string" ||
        !frame.coin ||
        !Number.isSafeInteger(frame.height) ||
        frame.height < 0 ||
        !Array.isArray(frame.levels) ||
        frame.levels.length !== 2 ||
        frame.levels.some(
          (side) =>
            !Array.isArray(side) ||
            side.some(
              (level) => typeof level !== "object" || level === null || !Number.isSafeInteger(level.n) || level.n < 1,
            ),
        )
      )
        throw new TransportError("Invalid or discontinuous node stream");
      const prior = this.books.get(frame.coin);
      if (prior && (frame.height !== prior.height + 1 || frame.time < prior.book.time))
        throw new TransportError("Invalid or discontinuous node stream");
      this.books.set(frame.coin, { height: frame.height, book: snapshot(frame) });
    } catch (error) {
      this.clear();
      throw error;
    }
    this.onBook?.(frame);
  }
  /** Consume newline-delimited JSON from stdout or a streaming HTTP response. */
  async consume(input: AsyncIterable<string | Uint8Array>): Promise<void> {
    const maxLineLength = 1024 * 1024;
    const decoder = new TextDecoder();
    let buffer = "";
    try {
      for await (const chunk of input) {
        const text = typeof chunk === "string" ? chunk : decoder.decode(chunk, { stream: true });
        let start = 0;
        while (start < text.length) {
          const end = text.indexOf("\n", start);
          if (end < 0) {
            if (buffer.length + (text.length - start) > maxLineLength) throw new Error("Oversized node frame");
            buffer += start === 0 ? text : text.slice(start);
            break;
          }
          if (buffer.length + (end - start) > maxLineLength) throw new Error("Oversized node frame");
          const line = buffer.length > 0 ? buffer + text.slice(start, end) : text.slice(start, end);
          buffer = "";
          if (line.length > 0) this.ingest(JSON.parse(line));
          start = end + 1;
        }
      }
      buffer += decoder.decode();
      if (buffer.trim()) throw new Error("Truncated node stream");
    } finally {
      this.clear();
    }
  }
  book(coin: string): CoreBook | undefined {
    return this.books.get(coin)?.book;
  }
  clear(): void {
    this.books.clear();
  }
}

export interface HyperCoreNodeOptions {
  node?: IRequestTransport<"info">;
  fallback?: IRequestTransport<"info">;
  books?: NodeBookFeed;
  isTestnet?: boolean;
  maxAgeMs?: number;
  runtime?: Partial<Runtime>;
}

/** Read-only node adapter. Unsupported or lagging node reads use the explicit fallback, if provided. */
export class HyperCoreNodeTransport implements IRequestTransport<"info"> {
  readonly isTestnet: boolean;
  private readonly node: IRequestTransport<"info">;
  private readonly clock: Runtime;
  private readonly maxAge: number;
  private lastTime = -Infinity;
  constructor(private readonly options: HyperCoreNodeOptions = {}) {
    this.isTestnet = options.isTestnet ?? options.node?.isTestnet ?? options.fallback?.isTestnet ?? false;
    this.node =
      options.node ?? new HttpTransport({ apiUrl: "http://127.0.0.1:3001", isTestnet: this.isTestnet, timeout: 1000 });
    if (this.node.isTestnet !== this.isTestnet || (options.fallback && options.fallback.isTestnet !== this.isTestnet))
      throw new TypeError("Mixed networks");
    this.clock = resolveRuntime(options.runtime);
    this.maxAge = options.maxAgeMs ?? 1500;
    if (!Number.isFinite(this.maxAge) || this.maxAge < 0) throw new RangeError("Invalid node age");
  }
  private fresh(time: number): boolean {
    const age = this.clock.now() - time;
    return Number.isSafeInteger(time) && age >= -1000 && age <= this.maxAge;
  }
  async request<T>(endpoint: "info", payload: unknown, signal?: AbortSignal): Promise<T> {
    signal?.throwIfAborted();
    // Snapshot once via JSON round-trip so toJSON, stateful getters, or concurrent mutations across
    // the exchangeStatus await cannot bypass the fileSnapshot denylist or read-only allowlist.
    let safePayload: unknown;
    try {
      const serialized = JSON.stringify(payload);
      safePayload = serialized === undefined ? undefined : JSON.parse(serialized);
    } catch {
      throw new TransportError("Expected a read-only info request");
    }
    const query = safePayload as { type?: unknown; coin?: unknown; nSigFigs?: unknown; mantissa?: unknown } | null;
    if (
      endpoint !== "info" ||
      typeof query !== "object" ||
      query === null ||
      Array.isArray(query) ||
      typeof query.type !== "string" ||
      query.type === "fileSnapshot"
    )
      throw new TransportError("Expected a read-only info request");
    try {
      if (
        query.type === "l2Book" &&
        typeof query.coin === "string" &&
        query.coin &&
        query.nSigFigs == null &&
        query.mantissa == null
      ) {
        const book = this.options.books?.book(query.coin);
        if (book && this.fresh(book.time)) return book as T;
      }
      if (!supported.has(query.type)) throw new TransportError("Unsupported local read");
      if (query.type === "exchangeStatus" || !this.fresh(this.lastTime)) {
        const status = await this.node.request<{ time: number }>("info", { type: "exchangeStatus" }, signal);
        if (!status || typeof status !== "object" || !this.fresh(status.time))
          throw new TransportError("Local node is stale");
        this.lastTime = status.time;
        if (query.type === "exchangeStatus") return status as T;
      }
      const response = await this.node.request<T>("info", safePayload, signal);
      if (
        !this.fresh(this.lastTime) ||
        (query.type === "clearinghouseState" &&
          (!response || typeof response !== "object" || !this.fresh((response as unknown as { time: number }).time)))
      )
        throw new TransportError("Local state expired");
      return response;
    } catch (error) {
      signal?.throwIfAborted();
      if (!this.options.fallback) throw error;
      return this.options.fallback.request<T>("info", safePayload, signal);
    }
  }
}
