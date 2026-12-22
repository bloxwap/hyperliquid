import * as v from "valibot";

// ============================================================
// Execution Logic
// ============================================================

import { parse } from "../../../_base.ts";
import {
  collectPages,
  collectPagesConcurrently,
  type InfoConfig,
  type InfoRequestOptions,
  infoOptions,
  PaginationOptions,
} from "./_base/mod.ts";
import { fundingHistory, type FundingHistoryParameters, type FundingHistoryResponse } from "./fundingHistory.ts";
import { fundingHistoryPages } from "./fundingHistoryPages.ts";

/** Request parameters for the {@linkcode fundingHistoryAll} function. */
export type FundingHistoryAllParameters = FundingHistoryParameters;

export type { PaginationOptions } from "./_base/mod.ts";

/** Pagination options of the {@linkcode fundingHistoryAll} function. */
export const FundingHistoryAllOptions = /* @__PURE__ */ (() => {
  return v.object({
    ...PaginationOptions.entries,
    /**
     * Maximum number of page requests in flight at once (a finite positive integer).
     *
     * With `1`, pages are requested strictly one after another. With more, the first page is
     * fetched alone, and the rest of the range is split into time windows fetched concurrently.
     * The records returned are the same, but the rate-limit weight is spent in a burst, and up to
     * `2 * maxPages - 1` requests may be sent. A gap in the history longer than one window costs
     * about `concurrency` extra requests, and the records after it are read serially.
     * @default 1
     */
    concurrency: v.optional(v.pipe(v.number(), v.integer(), v.minValue(1)), 1),
  });
})();
export type FundingHistoryAllOptions = v.InferInput<typeof FundingHistoryAllOptions>;

/**
 * Request all funding history, automatically paginating through the server's 500-records-per-response cap.
 *
 * Repeatedly calls {@linkcode fundingHistory}, re-requesting from the last returned timestamp
 * (`startTime` is inclusive) after each full page — the overlap is discarded, matched by the
 * record's `time` (there is exactly one funding record per coin per funding interval) — and
 * concatenates the pages. Stops at the first short page, when `options.maxPages` pages have been
 * fetched, or when a page contributes nothing new, so a misbehaving server causes neither
 * duplicates nor an infinite loop.
 *
 * Set `options.concurrency` above 1 to fetch a long range with overlapping requests. The records
 * returned are the same.
 *
 * @param config General configuration for Info API requests.
 * @param params Parameters specific to the API request.
 * @param options Pagination options (see {@linkcode FundingHistoryAllOptions}).
 * @param signalOrOptions {@link https://developer.mozilla.org/en-US/docs/Web/API/AbortSignal | AbortSignal} to cancel
 * the request, or an {@linkcode InfoRequestOptions} object.
 * @return Array of historical funding rate records for an asset.
 *
 * @throws {ValidationError} When the request parameters fail validation (before sending).
 * @throws {TransportError} When the transport layer throws an error.
 *
 * @example
 * ```ts
 * import { HttpTransport } from "@bloxwap/hyperliquid";
 * import { fundingHistoryAll } from "@bloxwap/hyperliquid/api/info";
 *
 * const transport = new HttpTransport(); // or `WebSocketTransport`
 *
 * const data = await fundingHistoryAll({ transport }, {
 *   coin: "ETH",
 *   startTime: Date.now() - 1000 * 60 * 60 * 24 * 7,
 * });
 * ```
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint/perpetuals#retrieve-historical-funding-rates
 */
export async function fundingHistoryAll(
  config: InfoConfig,
  params: FundingHistoryAllParameters,
  options?: FundingHistoryAllOptions,
  signalOrOptions?: AbortSignal | InfoRequestOptions,
): Promise<FundingHistoryResponse> {
  const { maxPages, concurrency } = parse(FundingHistoryAllOptions, options ?? {});
  if (concurrency === 1) return collectPages(fundingHistoryPages(config, params, { maxPages }, signalOrOptions));

  const { signal, skipValidation } = infoOptions(signalOrOptions);
  return collectPagesConcurrently(
    (startTime, endTime, signal) =>
      fundingHistory(config, { ...params, startTime, endTime: endTime ?? params.endTime }, { signal, skipValidation }),
    Number(params.startTime), // valibot input allows `string | number`; the walk needs a number
    Number(params.endTime ?? Infinity),
    500, // the server returns at most 500 funding records per response
    (record) => record.time,
    (record) => String(record.time), // one funding record per coin per interval: time is the identity
    maxPages,
    concurrency,
    signal,
  );
}
