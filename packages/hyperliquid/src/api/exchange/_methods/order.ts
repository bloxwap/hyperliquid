import { canonicalAction, type CanonicalAction } from "../../../actions/_canonical.ts";
import * as v from "valibot";

// ============================================================
// API Schemas
// ============================================================

import { Address, Cloid, Hex, UnsignedDecimal, UnsignedInteger } from "../../_schemas.ts";

/**
 * Place an order(s).
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#place-an-order
 */
export const OrderRequest = /* @__PURE__ */ (() => {
  return v.object({
    /** Action to perform. */
    action: v.object({
      /** Type of action. */
      type: v.literal("order"),
      /** Array of order parameters. */
      orders: v.pipe(
        v.array(
          v.object({
            /** Asset ID. */
            a: UnsignedInteger,
            /** Position side (`true` for long, `false` for short). */
            b: v.boolean(),
            /** Price. */
            p: v.pipe(
              UnsignedDecimal,
              v.check((input) => Number(input) > 0, "Value must be greater than zero"),
            ),
            /** Size (in base currency units). */
            s: UnsignedDecimal,
            /** Whether the order is reduce-only. */
            r: v.boolean(),
            /** Order type (`limit` for limit orders, `trigger` for stop-loss/take-profit orders). */
            t: v.union([
              v.object({
                /** Limit order parameters. */
                limit: v.object({
                  /**
                   * Time-in-force.
                   * - `"Gtc"`: Remains active until filled or canceled.
                   * - `"Ioc"`: Fills immediately or cancels any unfilled portion.
                   * - `"Alo"`: Adds liquidity only.
                   * - `"FrontendMarket"`: Similar to Ioc, but add a note that this is market order.
                   */
                  tif: v.picklist(["Gtc", "Ioc", "Alo", "FrontendMarket"]),
                }),
              }),
              v.object({
                /** Trigger order parameters. */
                trigger: v.object({
                  /** Whether the order is a market order. */
                  isMarket: v.boolean(),
                  /** Trigger price. */
                  triggerPx: v.pipe(
                    UnsignedDecimal,
                    v.check((input) => Number(input) > 0, "Value must be greater than zero"),
                  ),
                  /** Indicates whether it is take profit or stop loss. */
                  tpsl: v.picklist(["tp", "sl"]),
                }),
              }),
            ]),
            /** Client Order ID. */
            c: v.optional(Cloid),
          }),
        ),
        // The server rejects an empty batch ("empty batch of orders"), so fail fast here.
        v.minLength(1),
      ),
      /**
       * Order grouping strategy:
       * - `"na"`: Standard order without grouping.
       * - `"normalTpsl"`: TP/SL order with fixed size that doesn't adjust with position changes.
       * - `"positionTpsl"`: TP/SL order that adjusts proportionally with the position size.
       * - `{ p: number }`: Order priority rate as a fraction `p / 1e8` (max `p = 1e8`, i.e. 100%).
       *   Only valid when every order is on a non-outcome asset and either every order is IOC
       *   or every order is a non-reduce-only ALO.
       */
      grouping: v.optional(
        v.union([
          v.picklist(["na", "normalTpsl", "positionTpsl"]),
          v.object({
            /** Priority rate as a fraction `p / 1e8` (max `100_000_000`, i.e. 100%). */
            p: v.pipe(UnsignedInteger, v.maxValue(100_000_000)),
          }),
        ]),
        "na",
      ),
      /** Builder fee. */
      builder: v.optional(
        v.object({
          /** Builder address. */
          b: Address,
          /** Builder fee in 0.1bps (1 = 0.001%). Max 100 for perps (0.1%), 1000 for spot (1%). */
          f: v.pipe(UnsignedInteger, v.maxValue(1000)),
          /**
           * Optional list of up to 5 sub-builders that receive part of the builder fee.
           * Each share `s` is in units of `0.001%` (positive, summing to at most `100_000`, i.e. 100%);
           * the primary builder receives the remainder.
           */
          s: v.optional(
            v.pipe(
              v.array(
                v.object({
                  /** Sub-builder address (must be an existing user). */
                  b: Address,
                  /** Share of the builder fee in units of `0.001%` (e.g. `50_000` = 50%). */
                  s: v.pipe(UnsignedInteger, v.minValue(1), v.maxValue(100_000)),
                }),
              ),
              v.minLength(1),
              v.maxLength(5),
              v.check(
                (subs) => subs.reduce((sum, entry) => sum + entry.s, 0) <= 100_000,
                "Sub-builder shares must sum to at most 100000 (100%)",
              ),
            ),
          ),
        }),
      ),
    }),
    /** Nonce (timestamp in ms) used to prevent replay attacks. */
    nonce: UnsignedInteger,
    /** ECDSA signature components. */
    signature: v.object({
      /** First 32-byte component. */
      r: v.pipe(Hex, v.length(66)),
      /** Second 32-byte component. */
      s: v.pipe(Hex, v.length(66)),
      /** Recovery identifier. */
      v: v.picklist([27, 28]),
    }),
    /** Vault address (for vault trading). */
    vaultAddress: v.optional(Address),
    /** Expiration time of the action. */
    expiresAfter: v.optional(UnsignedInteger),
  });
})();
export type OrderRequest = v.InferOutput<typeof OrderRequest>;

/**
 * Response for order placement.
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#place-an-order
 */
export type OrderResponse = {
  /** Successful status. */
  status: "ok";
  /** Response details. */
  response: {
    /** Type of response. */
    type: "order";
    /** Specific data. */
    data: {
      /** Array of statuses for each placed order. */
      statuses: (
        | {
            /** Resting order status. */
            resting: {
              /** Order ID. */
              oid: number;
              /**
               * Client Order ID.
               * @pattern ^0x[a-fA-F0-9]{32}$
               */
              cloid?: `0x${string}`;
            };
          }
        | {
            /** Filled order status. */
            filled: {
              /**
               * Total size filled.
               * @pattern ^[0-9]+(\.[0-9]+)?$
               */
              totalSz: string;
              /**
               * Average price of fill.
               * @pattern ^[0-9]+(\.[0-9]+)?$
               */
              avgPx: string;
              /** Order ID. */
              oid: number;
              /**
               * Client Order ID.
               * @pattern ^0x[a-fA-F0-9]{32}$
               */
              cloid?: `0x${string}`;
            };
          }
        | {
            /** Error message. */
            error: string;
          }
        | "waitingForFill"
        | "waitingForTrigger"
      )[];
    };
  };
};

// ============================================================
// Execution Logic
// ============================================================

import {
  type ExchangeConfig,
  type ExcludeErrorResponse,
  buildAction,
  executeL1Action,
  type ExtractRequestOptions,
} from "./_base/mod.ts";

/** Schema for action fields (excludes request-level system fields). */
const OrderActionSchema = /* @__PURE__ */ (() => {
  return v.object(OrderRequest.entries.action.entries);
})();

/** Action parameters for the {@linkcode order} function. */
export type OrderParameters = Omit<v.InferInput<typeof OrderActionSchema>, "type">;

/** Request options for the {@linkcode order} function. */
export type OrderOptions = ExtractRequestOptions<v.InferInput<typeof OrderRequest>>;

/** Successful variant of {@linkcode OrderResponse} without errors. */
export type OrderSuccessResponse = ExcludeErrorResponse<OrderResponse>;

/**
 * Place an order(s).
 *
 * Signing: L1 Action.
 *
 * Rate limit: this batched action costs `1 + floor(orders.length / 40)` weight of the shared
 * per-IP REST budget (1200 weight/minute) — a batch of 40+ orders costs 2 weight, 80+ costs 3.
 *
 * @param config General configuration for Exchange API requests.
 * @param params Parameters specific to the API request.
 * @param opts Request execution options.
 * @return Successful variant of {@link OrderResponse} without error statuses.
 *
 * @throws {ValidationError} When the request parameters fail validation (before sending).
 * @throws {TransportError} When the transport layer throws an error.
 * @throws {ApiRequestError} When the API returns an unsuccessful response.
 *
 * @example
 * ```ts
 * import { HttpTransport } from "@bloxwap/hyperliquid";
 * import { order } from "@bloxwap/hyperliquid/api/exchange";
 * import { privateKeyToAccount } from "viem/accounts";
 *
 * const wallet = privateKeyToAccount("0x...");
 * const transport = new HttpTransport(); // or `WebSocketTransport`
 *
 * const data = await order({ transport, wallet }, {
 *   orders: [
 *     {
 *       a: 0,
 *       b: true,
 *       p: "30000",
 *       s: "0.1",
 *       r: false,
 *       t: { limit: { tif: "Gtc" } },
 *     },
 *   ],
 *   grouping: "na",
 * });
 * ```
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#place-an-order
 */
export function order(
  config: ExchangeConfig,
  params: OrderParameters,
  opts?: OrderOptions,
): Promise<OrderSuccessResponse> {
  const action = buildAction(OrderActionSchema, { type: "order", ...params }, opts);
  return executeL1Action(config, action, opts);
}

/**
 * Build a canonical {@linkcode order} action: validate, normalize, fill defaults, and copy and freeze
 * the result. Allocates no nonce and makes no wallet or transport call, so the action can be signed
 * and submitted later, or reused while its fields stay valid.
 *
 * @param params Parameters specific to the API request.
 * @return Immutable action typed with {@link OrderSuccessResponse}.
 *
 * @throws {ValidationError} When the request parameters fail validation.
 */
export function buildOrder(params: OrderParameters): CanonicalAction<OrderSuccessResponse> {
  const action = buildAction(OrderActionSchema, { type: "order", ...params });
  return canonicalAction(action, { kind: "l1" });
}
