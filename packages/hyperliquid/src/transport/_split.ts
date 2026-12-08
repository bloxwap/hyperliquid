/**
 * Endpoint- and request-type-aware transport router.
 *
 * {@link SplitTransport} routes `info`, `exchange`, and `explorer` requests across separate
 * transports — and optionally routes specific `info` request `type`s (such as `allMids`, `l2Book`,
 * or `clearinghouseState`) to a faster partial provider or edge cache while leaving all other
 * `info` types on a full fallback transport.
 *
 * @module
 */

import { type IRequestTransport, TransportError } from "./_base.ts";

/** Configuration options for {@linkcode SplitTransport}. */
export interface SplitTransportOptions {
  /** Base transport for `info` requests. */
  info: IRequestTransport<"info">;
  /**
   * Optional per-`info`-type overrides keyed by the payload's `type` field (for example,
   * `{ allMids: edgeCache, l2Book: fastProvider }`). Unlisted `info` types use {@linkcode info}.
   */
  infoByType?: Readonly<Record<string, IRequestTransport<"info">>>;
  /**
   * When `true`, an {@linkcode infoByType} override that fails falls back to the base
   * {@linkcode info} transport unless the caller's `signal` was aborted.
   *
   * Default: `false`
   */
  fallbackOnError?: boolean;
  /** Transport for `exchange` requests. */
  exchange?: IRequestTransport<"exchange">;
  /** Transport for `explorer` requests. */
  explorer?: IRequestTransport<"explorer">;
}

/**
 * Routes Hyperliquid API requests to dedicated transports by endpoint and `info` request type.
 *
 * Enforces a consistent `isTestnet` flag across every configured transport so mainnet and testnet
 * upstreams cannot be mixed silently.
 *
 * @example Split fast edge reads from a pre-warmed exchange lane
 * ```ts
 * import { HttpTransport, SplitTransport, WebSocketTransport } from "@bloxwap/hyperliquid";
 *
 * const native = new HttpTransport();
 * const edge = new HttpTransport({ apiUrl: "https://edge-relay.example.com" });
 * const ws = new WebSocketTransport();
 *
 * const transport = new SplitTransport({
 *   info: native,
 *   infoByType: { allMids: edge, l2Book: edge, metaAndAssetCtxs: edge },
 *   fallbackOnError: true,
 *   exchange: ws,
 *   explorer: native,
 * });
 * ```
 */
export class SplitTransport implements IRequestTransport<"info" | "exchange" | "explorer"> {
  /** Indicates every underlying transport targets testnet. */
  readonly isTestnet: boolean;

  private readonly _info: IRequestTransport<"info">;
  private readonly _infoByType: ReadonlyMap<string, IRequestTransport<"info">> | undefined;
  private readonly _fallbackOnError: boolean;
  private readonly _exchange: IRequestTransport<"exchange"> | undefined;
  private readonly _explorer: IRequestTransport<"explorer"> | undefined;

  constructor(options: SplitTransportOptions) {
    const isTestnet = options.info.isTestnet;
    if (options.exchange !== undefined && options.exchange.isTestnet !== isTestnet) {
      throw new TypeError(
        `SplitTransport: exchange.isTestnet (${options.exchange.isTestnet}) disagrees with info.isTestnet (${isTestnet})`,
      );
    }
    if (options.explorer !== undefined && options.explorer.isTestnet !== isTestnet) {
      throw new TypeError(
        `SplitTransport: explorer.isTestnet (${options.explorer.isTestnet}) disagrees with info.isTestnet (${isTestnet})`,
      );
    }

    let infoByType: Map<string, IRequestTransport<"info">> | undefined;
    if (options.infoByType !== undefined) {
      for (const [type, target] of Object.entries(options.infoByType)) {
        if (target.isTestnet !== isTestnet) {
          throw new TypeError(
            `SplitTransport: infoByType["${type}"].isTestnet (${target.isTestnet}) disagrees with info.isTestnet (${isTestnet})`,
          );
        }
        (infoByType ??= new Map()).set(type, target);
      }
    }

    this.isTestnet = isTestnet;
    this._info = options.info;
    this._infoByType = infoByType;
    this._fallbackOnError = options.fallbackOnError ?? false;
    this._exchange = options.exchange;
    this._explorer = options.explorer;
  }

  /** Sends a request to the transport configured for `endpoint` (and `payload.type` for `info`). */
  request<T>(endpoint: "info" | "exchange" | "explorer", payload: unknown, signal?: AbortSignal): Promise<T> {
    if (endpoint === "info") {
      if (this._infoByType !== undefined) {
        const type = extractInfoType(payload);
        const override = type !== undefined ? this._infoByType.get(type) : undefined;
        if (override !== undefined) {
          if (!this._fallbackOnError) return override.request<T>("info", payload, signal);
          return override.request<T>("info", payload, signal).catch((error) => {
            if (signal?.aborted) throw error;
            return this._info.request<T>("info", payload, signal);
          });
        }
      }
      return this._info.request<T>("info", payload, signal);
    }

    if (endpoint === "exchange") {
      if (this._exchange === undefined) {
        return Promise.reject(new TransportError('SplitTransport: no transport configured for "exchange"'));
      }
      return this._exchange.request<T>("exchange", payload, signal);
    }

    if (this._explorer === undefined) {
      return Promise.reject(new TransportError('SplitTransport: no transport configured for "explorer"'));
    }
    return this._explorer.request<T>("explorer", payload, signal);
  }
}

/** Extracts `payload.type` when `payload` is an object with a string `type` field. */
function extractInfoType(payload: unknown): string | undefined {
  return typeof payload === "object" && payload !== null && typeof (payload as { type?: unknown }).type === "string"
    ? (payload as { type: string }).type
    : undefined;
}
