/**
 * Hyperliquid API TypeScript SDK.
 *
 * The main entrypoint exports:
 * - Transports: {@link HttpTransport}, {@link WebSocketTransport}, {@link InfoCacheTransport},
 *   {@link SplitTransport}, {@link HedgedTransport}, {@link MultiWebSocketTransport}
 * - Clients: {@link InfoClient}, {@link ExchangeClient}, {@link SubscriptionClient}, {@link ExplorerClient}
 * - HyperCore reads: {@link CoreReader}, {@link FreshInfoTransport}, {@link HyperCoreNodeTransport},
 *   {@link RegionalBookRelay}, {@link SpeculativeBooks}
 *
 * For tree-shakeable, low-level access you can import narrow subpaths directly:
 * - `@bloxwap/hyperliquid/api/info` (or per-method `@bloxwap/hyperliquid/api/info/<method>`)
 * - `@bloxwap/hyperliquid/api/exchange` (or `@bloxwap/hyperliquid/api/exchange/<method>`)
 * - `@bloxwap/hyperliquid/api/subscription` (or `@bloxwap/hyperliquid/api/subscription/<method>`)
 * - `@bloxwap/hyperliquid/api/explorer` (or `@bloxwap/hyperliquid/api/explorer/<method>`)
 * - `@bloxwap/hyperliquid/actions` (`actions/execution`, `actions/orderBatcher`, `actions/<method>`)
 * - `@bloxwap/hyperliquid/transport` (`transport/http`, `transport/websocket`, `transport/runtime`)
 * - `@bloxwap/hyperliquid/core` (HyperCore read engine)
 * - `@bloxwap/hyperliquid/utils` (formatting, symbol conversion)
 * - `@bloxwap/hyperliquid/signing` (low-level signing helpers)
 *
 * @example Quick start
 * ```ts
 * import { HttpTransport, InfoClient } from "@bloxwap/hyperliquid";
 *
 * const transport = new HttpTransport();
 * const info = new InfoClient({ transport });
 *
 * const mids = await info.allMids();
 * console.log(mids);
 * ```
 *
 * @module
 */

export { HyperliquidError, ValidationError } from "./_base.ts";
export { AbstractWalletError } from "./signing/mod.ts";
export * from "./transport/mod.ts";
export * from "./api/exchange/client.ts";
export * from "./api/explorer/client.ts";
export * from "./api/info/client.ts";
export * from "./api/subscription/client.ts";
export * from "./core/mod.ts";
