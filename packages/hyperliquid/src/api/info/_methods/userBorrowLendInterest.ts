import * as v from "valibot";

// ============================================================
// API Schemas
// ============================================================

import { Address, UnsignedInteger } from "../../_schemas.ts";

/**
 * Request user borrow/lend interest.
 */
export const UserBorrowLendInterestRequest = /* @__PURE__ */ (() => {
  return v.object({
    /** Type of request. */
    type: v.literal("userBorrowLendInterest"),
    /** User address. */
    user: Address,
    /** Start time (in ms since epoch). */
    startTime: UnsignedInteger,
    /** End time (in ms since epoch). */
    endTime: v.nullish(UnsignedInteger),
  });
})();
export type UserBorrowLendInterestRequest = v.InferOutput<typeof UserBorrowLendInterestRequest>;

/**
 * User's borrow/lend interest.
 */
export type UserBorrowLendInterestResponse = {
  /** Timestamp of the update (in ms since epoch). */
  time: number;
  /** Token symbol (e.g., USDC). */
  token: string;
  /**
   * Borrow interest amount.
   * @pattern ^[0-9]+(\.[0-9]+)?$
   */
  borrow: string;
  /**
   * Supply interest amount.
   * @pattern ^[0-9]+(\.[0-9]+)?$
   */
  supply: string;
  /** Number of samples used for interest calculation, when available. */
  nSamples?: number;
}[];

// ============================================================
// Execution Logic
// ============================================================

import { type InfoConfig, type InfoRequestOptions, infoOptions, parseInfo } from "./_base/mod.ts";

/** Request parameters for the {@linkcode userBorrowLendInterest} function. */
export type UserBorrowLendInterestParameters = Omit<v.InferInput<typeof UserBorrowLendInterestRequest>, "type">;

/**
 * Request borrow/lend user interest.
 *
 * @param config General configuration for Info API requests.
 * @param params Parameters specific to the API request.
 * @param signalOrOptions {@link https://developer.mozilla.org/en-US/docs/Web/API/AbortSignal | AbortSignal} to cancel
 * the request, or an {@linkcode InfoRequestOptions} object.
 * @return User's borrow/lend interest.
 *
 * @throws {ValidationError} When the request parameters fail validation (before sending).
 * @throws {TransportError} When the transport layer throws an error.
 *
 * @example
 * ```ts
 * import { HttpTransport } from "@bloxwap/hyperliquid";
 * import { userBorrowLendInterest } from "@bloxwap/hyperliquid/api/info";
 *
 * const transport = new HttpTransport(); // or `WebSocketTransport`
 *
 * const data = await userBorrowLendInterest({ transport }, {
 *   user: "0x...",
 *   startTime: Date.now() - 1000 * 60 * 60 * 24,
 * });
 * ```
 */
export function userBorrowLendInterest(
  config: InfoConfig,
  params: UserBorrowLendInterestParameters,
  signalOrOptions?: AbortSignal | InfoRequestOptions,
): Promise<UserBorrowLendInterestResponse> {
  const { signal, skipValidation } = infoOptions(signalOrOptions);
  const request = parseInfo(
    UserBorrowLendInterestRequest,
    {
      type: "userBorrowLendInterest",
      ...params,
    },
    skipValidation,
  );
  return config.transport.request("info", request, signal);
}
