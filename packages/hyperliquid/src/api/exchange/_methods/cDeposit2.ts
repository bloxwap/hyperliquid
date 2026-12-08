import { canonicalAction, type CanonicalAction } from "../../../actions/_canonical.ts";
import * as v from "valibot";

// ============================================================
// API Schemas
// ============================================================

import { Hex, UnsignedInteger } from "../../_schemas.ts";

/**
 * Transfer native token from the user spot account into staking (method for agent wallet).
 *
 * Like {@link cDeposit} but signed as an L1 action by the agent wallet (instead of EIP-712 by the principal).
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#deposit-into-staking-agent
 */
export const CDeposit2Request = /* @__PURE__ */ (() => {
  return v.object({
    /** Action to perform. */
    action: v.object({
      /** Type of action. */
      type: v.literal("cDeposit2"),
      /** Amount of wei to deposit into staking balance (float * 1e8). */
      wei: v.pipe(UnsignedInteger, v.minValue(1)),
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
    /** Expiration time of the action. */
    expiresAfter: v.optional(UnsignedInteger),
  });
})();
export type CDeposit2Request = v.InferOutput<typeof CDeposit2Request>;

/**
 * Successful response without specific data or error response.
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#deposit-into-staking-agent
 */
export type CDeposit2Response =
  | {
      /** Successful status. */
      status: "ok";
      /** Response details. */
      response: {
        /** Type of response. */
        type: "default";
      };
    }
  | {
      /** Error status. */
      status: "err";
      /** Error message. */
      response: string;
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
const CDeposit2ActionSchema = /* @__PURE__ */ (() => {
  return v.object(CDeposit2Request.entries.action.entries);
})();

/** Action parameters for the {@linkcode cDeposit2} function. */
export type CDeposit2Parameters = Omit<v.InferInput<typeof CDeposit2ActionSchema>, "type">;

/** Request options for the {@linkcode cDeposit2} function. */
export type CDeposit2Options = ExtractRequestOptions<v.InferInput<typeof CDeposit2Request>>;

/** Successful variant of {@linkcode CDeposit2Response} without errors. */
export type CDeposit2SuccessResponse = ExcludeErrorResponse<CDeposit2Response>;

/**
 * Transfer native token from the user spot account into staking (method for agent wallet).
 *
 * Like {@link cDeposit} but signed as an L1 action by the agent wallet (instead of EIP-712 by the principal).
 *
 * Signing: L1 Action.
 *
 * @param config General configuration for Exchange API requests.
 * @param params Parameters specific to the API request.
 * @param opts Request execution options.
 * @return Successful response without specific data.
 *
 * @throws {ValidationError} When the request parameters fail validation (before sending).
 * @throws {TransportError} When the transport layer throws an error.
 * @throws {ApiRequestError} When the API returns an unsuccessful response.
 *
 * @example
 * ```ts
 * import { HttpTransport } from "@bloxwap/hyperliquid";
 * import { cDeposit2 } from "@bloxwap/hyperliquid/api/exchange";
 * import { privateKeyToAccount } from "viem/accounts";
 *
 * const wallet = privateKeyToAccount("0x...");
 * const transport = new HttpTransport(); // or `WebSocketTransport`
 *
 * await cDeposit2({ transport, wallet }, {
 *   wei: 1 * 1e8,
 * });
 * ```
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#deposit-into-staking-agent
 */
export function cDeposit2(
  config: ExchangeConfig,
  params: CDeposit2Parameters,
  opts?: CDeposit2Options,
): Promise<CDeposit2SuccessResponse> {
  const action = buildAction(CDeposit2ActionSchema, { type: "cDeposit2", ...params }, opts);
  return executeL1Action(config, action, opts);
}

/**
 * Build a canonical {@linkcode cDeposit2} action: validate, normalize, fill defaults, and copy and freeze
 * the result. Allocates no nonce and makes no wallet or transport call, so the action can be signed
 * and submitted later, or reused while its fields stay valid.
 *
 * @param params Parameters specific to the API request.
 * @return Immutable action typed with {@link CDeposit2SuccessResponse}.
 *
 * @throws {ValidationError} When the request parameters fail validation.
 */
export function buildCDeposit2(params: CDeposit2Parameters): CanonicalAction<CDeposit2SuccessResponse> {
  const action = buildAction(CDeposit2ActionSchema, { type: "cDeposit2", ...params });
  return canonicalAction(action, { kind: "l1" });
}
