import * as v from "valibot";
import type { ISubscription } from "../../../transport/_base.ts";
import type { SpotAssetCtx } from "../../info/_methods/_base/mod.ts";
import { compressed } from "./_base/_compressed.ts";
import type { SubscriptionConfig, SubscriptionOptions } from "./_base/mod.ts";

/** Compressed sac stream request. */
export const SacRequest = /* @__PURE__ */ v.object({ type: v.literal("sac") });
export type SacRequest = v.InferOutput<typeof SacRequest>;

/** Full snapshot followed by partial records. Omitted fields keep their previous values. */
export type SacEvent = Record<string, Partial<SpotAssetCtx>>;

/** Subscribe to compressed SpotAssetCtx updates. */
export function sac(
  config: SubscriptionConfig,
  listener: (data: SacEvent) => void,
  options?: SubscriptionOptions,
): Promise<ISubscription> {
  return compressed(config, "sac", listener, options);
}
