import * as v from "valibot";

// ============================================================
// API Schemas
// ============================================================

import type { SpotAssetCtx } from "../../info/_methods/_base/mod.ts";

/**
 * Subscription to compressed spot asset context updates for all spot assets.
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export const SacRequest = /* @__PURE__ */ (() => {
  return v.object({
    /** Type of subscription. */
    type: v.literal("sac"),
  });
})();
export type SacRequest = v.InferOutput<typeof SacRequest>;

/**
 * Event of spot asset contexts, keyed by coin.
 *
 * The first message after subscribing is a full snapshot; later messages contain only changed
 * coins and fields (and may be `{}`).
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export type SacEvent = {
  /** Partial spot asset context for a single coin. */
  [coin: string]: Partial<SpotAssetCtx>;
};

// ============================================================
// Execution Logic
// ============================================================

import { parse } from "../../../_base.ts";
import type { ISubscription } from "../../../transport/mod.ts";
import {
  cloneRecordOfObjects,
  createCompressedChannel,
  prepareRecordClone,
  type RecordCloneState,
} from "./_base/_compressedChannel.ts";
import type { SubscriptionConfig, SubscriptionOptions } from "./_base/mod.ts";

const subscribeSac = /* @__PURE__ */ createCompressedChannel<SacEvent, RecordCloneState>({
  channel: "sac",
  prepareClone: prepareRecordClone,
  clone: cloneRecordOfObjects,
});

/**
 * Subscribe to compressed spot asset context updates for all spot assets.
 *
 * @param config General configuration for Subscription API subscriptions.
 * @param listener A callback function to be called when the event is received.
 * @param options Options to control the subscription lifecycle.
 * @return A request-promise that resolves with a {@link ISubscription} object to manage the subscription lifecycle.
 *
 * @throws {ValidationError} When the request parameters fail validation (before sending).
 * @throws {TransportError} When the transport layer throws an error.
 *
 * @example
 * ```ts
 * import { WebSocketTransport } from "@bloxwap/hyperliquid";
 * import { sac } from "@bloxwap/hyperliquid/api/subscription";
 *
 * const transport = new WebSocketTransport();
 *
 * const sub = await sac(
 *   { transport },
 *   (data) => console.log(data),
 * );
 * ```
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export function sac(
  config: SubscriptionConfig,
  listener: (data: SacEvent) => void,
  options?: SubscriptionOptions,
): Promise<ISubscription> {
  const payload = parse(SacRequest, { type: "sac" });
  return subscribeSac(config, payload, listener, options);
}
