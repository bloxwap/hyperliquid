import * as v from "valibot";

// ============================================================
// API Schemas
// ============================================================

/**
 * Request all perpetual dexs.
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint/perpetuals#retrieve-all-perpetual-dexs
 */
export const PerpDexsRequest = /* @__PURE__ */ (() => {
  return v.object({
    /** Type of request. */
    type: v.literal("perpDexs"),
  });
})();
export type PerpDexsRequest = v.InferOutput<typeof PerpDexsRequest>;

/**
 * Array of perpetual dexes (null is main dex).
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint/perpetuals#retrieve-all-perpetual-dexs
 */
export type PerpDexsResponse = /** Perpetual dex metadata. */ ({
  /** Short name of the perpetual dex. */
  name: string;
  /** Complete name of the perpetual dex. */
  fullName: string;
  /**
   * Hex address of the dex deployer.
   * @pattern ^0x[a-fA-F0-9]{40}$
   */
  deployer: `0x${string}`;
  /**
   * Hex address of the oracle updater, or null if not available.
   * @pattern ^0x[a-fA-F0-9]{40}$
   */
  oracleUpdater: `0x${string}` | null;
  /**
   * Hex address of the fee recipient, or null if not available.
   * @pattern ^0x[a-fA-F0-9]{40}$
   */
  feeRecipient: `0x${string}` | null;
  /** Mapping of asset symbols to their streaming open interest caps. */
  assetToStreamingOiCap: [
    /** Asset symbol (e.g., xyz:AAPL). */
    asset: string,
    /**
     * Streaming open interest cap.
     * @pattern ^[0-9]+(\.[0-9]+)?$
     */
    oiCap: string,
  ][];
  /** List of delegated function names and their authorized executor addresses. */
  subDeployers: [
    /** Function name. */
    functionName:
      | string
      | {
          hip3Star:
            | "modifyApproval"
            | "modifyBackstopLiquidatorApproval"
            | "setReduceOnly"
            | "cancel"
            | "cancelAll"
            | "order"
            | "sendAsset"
            | "setOracle"
            | "blockPortfolioMargin";
        },
    /**
     * Authorized executor addresses.
     * @pattern ^0x[a-fA-F0-9]{40}$
     */
    executors: `0x${string}`[],
  ][];
  /**
   * Fee scale applied to deployer fees.
   * @pattern ^[0-9]+(\.[0-9]+)?$
   */
  deployerFeeScale?: string;
  /**
   * ISO 8601 timestamp (without timezone) of the last deployer fee scale change.
   * @pattern ^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?$
   */
  lastDeployerFeeScaleChangeTime?: string;
  /** Array of tuples mapping asset symbols to their funding multipliers. */
  assetToFundingMultiplier: [
    /** Asset symbol (e.g., xyz:AAPL). */
    asset: string,
    /**
     * Funding multiplier.
     * @pattern ^[0-9]+(\.[0-9]+)?$
     */
    multiplier: string,
  ][];
  /** Sorted asset/funding-clamp tuples (absent in older snapshots). */
  assetToFundingClamp?: [asset: string, clamp: string][];
  /** Sorted asset/funding-premium-formula tuples (`"s"` = impact spread, `"m"` = impact mid; absent in older snapshots). */
  assetToFundingPremiumFormula?: [asset: string, formula: "s" | "m"][];
  /** Sorted asset/external-perp-price-bound tuples (`null` restores the default bound; absent in older snapshots). */
  assetToExternalPerpPxBound?: [asset: string, bound: string | null][];
  /** Array of tuples mapping asset symbols to their funding interest rates. */
  assetToFundingInterestRate: [
    /** Asset symbol (e.g., xyz:AAPL). */
    asset: string,
    /**
     * Funding interest rate.
     * @pattern ^-?[0-9]+(\.[0-9]+)?$
     */
    rate: string,
  ][];
} | null)[];

// ============================================================
// Execution Logic
// ============================================================

import { type InfoConfig, type InfoRequestOptions, infoOptions, parseInfo } from "./_base/mod.ts";

/**
 * Request all perpetual dexs.
 *
 * @deprecated use `perpDexes` — will be removed in v1.0.
 *
 * @param config General configuration for Info API requests.
 * @param signalOrOptions {@link https://developer.mozilla.org/en-US/docs/Web/API/AbortSignal | AbortSignal} to cancel
 * the request, or an {@linkcode InfoRequestOptions} object.
 * @return Array of perpetual dexes (null is main dex).
 *
 * @throws {ValidationError} When the request parameters fail validation (before sending).
 * @throws {TransportError} When the transport layer throws an error.
 *
 * @example
 * ```ts
 * import { HttpTransport } from "@bloxwap/hyperliquid";
 * import { perpDexs } from "@bloxwap/hyperliquid/api/info";
 *
 * const transport = new HttpTransport(); // or `WebSocketTransport`
 *
 * const data = await perpDexs({ transport });
 * ```
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint/perpetuals#retrieve-all-perpetual-dexs
 */
export function perpDexs(
  config: InfoConfig,
  signalOrOptions?: AbortSignal | InfoRequestOptions,
): Promise<PerpDexsResponse> {
  const { signal, skipValidation } = infoOptions(signalOrOptions);
  const request = parseInfo(
    PerpDexsRequest,
    {
      type: "perpDexs",
    },
    skipValidation,
  );
  return config.transport.request("info", request, signal);
}
