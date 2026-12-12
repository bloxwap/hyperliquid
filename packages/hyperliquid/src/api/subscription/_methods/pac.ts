import * as v from "valibot";

// ============================================================
// API Schemas
// ============================================================

import type { PerpAssetCtx } from "../../info/_methods/_base/mod.ts";

/**
 * Subscription to compressed perpetual asset context updates across all DEXs.
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export const PacRequest = /* @__PURE__ */ (() => {
  return v.object({
    /** Type of subscription. */
    type: v.literal("pac"),
  });
})();
export type PacRequest = v.InferOutput<typeof PacRequest>;

/**
 * Event of perpetual asset contexts across all DEXs, as `[dex, ctxs]` pairs.
 *
 * The first DEX is `""` (main DEX). Each `ctxs` array is positional over that DEX's universe.
 * The first message after subscribing is a full snapshot; later messages contain only changed
 * fields per context, or `{}` when unchanged.
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export type PacEvent = [
  /** DEX name (empty string for main dex). */
  dex: string,
  /** Perpetual asset context updates, positional over the DEX universe. */
  ctxs: Partial<PerpAssetCtx>[],
][];

// ============================================================
// Execution Logic
// ============================================================

import { parse } from "../../../_base.ts";
import type { ISubscription } from "../../../transport/mod.ts";
import { createCompressedChannel } from "./_base/_compressedChannel.ts";
import type { SubscriptionConfig, SubscriptionOptions } from "./_base/mod.ts";

function isEmptyObject(obj: Record<string, unknown>): boolean {
  for (const _ in obj) return false;
  return true;
}

function clonePacEvent(data: PacEvent): PacEvent {
  const len = data.length;
  const out: PacEvent = new Array(len);
  for (let i = 0; i < len; i++) {
    const entry = data[i]!;
    const ctxs = entry[1];
    const ctxLen = ctxs.length;
    const clonedCtxs: Partial<PerpAssetCtx>[] = new Array(ctxLen);
    for (let j = 0; j < ctxLen; j++) {
      const ctx = ctxs[j]!;
      if (isEmptyObject(ctx)) {
        clonedCtxs[j] = {};
      } else {
        const copy: Partial<PerpAssetCtx> = { ...ctx };
        const impact = ctx.impactPxs;
        if (impact != null) copy.impactPxs = [impact[0], impact[1]];
        clonedCtxs[j] = copy;
      }
    }
    out[i] = [entry[0], clonedCtxs];
  }
  return out;
}

const subscribePac = /* @__PURE__ */ createCompressedChannel<PacEvent>({
  channel: "pac",
  clone: clonePacEvent,
});

/**
 * Subscribe to compressed perpetual asset context updates across all DEXs.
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
 * import { pac } from "@bloxwap/hyperliquid/api/subscription";
 *
 * const transport = new WebSocketTransport();
 *
 * const sub = await pac(
 *   { transport },
 *   (data) => console.log(data),
 * );
 * ```
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export function pac(
  config: SubscriptionConfig,
  listener: (data: PacEvent) => void,
  options?: SubscriptionOptions,
): Promise<ISubscription> {
  const payload = parse(PacRequest, { type: "pac" });
  return subscribePac(config, payload, listener, options);
}
