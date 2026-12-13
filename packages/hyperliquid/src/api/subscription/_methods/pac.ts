import * as v from "valibot";
import type { ISubscription } from "../../../transport/_base.ts";
import type { PerpAssetCtx } from "../../info/_methods/_base/mod.ts";
import { compressed } from "./_base/_compressed.ts";
import type { SubscriptionConfig, SubscriptionOptions } from "./_base/mod.ts";

/** Compressed pac stream request. */
export const PacRequest = /* @__PURE__ */ v.object({ type: v.literal("pac") });
export type PacRequest = v.InferOutput<typeof PacRequest>;

/** Full snapshot followed by partial records. Omitted fields keep their previous values. */
export type PacEvent = [string, Partial<PerpAssetCtx>[]][];

/** Subscribe to compressed PerpAssetCtx updates. */
export function pac(
  config: SubscriptionConfig,
  listener: (data: PacEvent) => void,
  options?: SubscriptionOptions,
): Promise<ISubscription> {
  return compressed(config, "pac", listener, options);
}
