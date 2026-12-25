import * as v from "valibot";

// ============================================================
// API Schemas
// ============================================================

/**
 * Subscription to mark and mid price events for all assets.
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export const FastAssetCtxsRequest = /* @__PURE__ */ (() => {
  return v.object({
    /** Type of subscription. */
    type: v.literal("fastAssetCtxs"),
  });
})();
export type FastAssetCtxsRequest = v.InferOutput<typeof FastAssetCtxsRequest>;

/**
 * Event of mark and mid prices, keyed by coin.
 *
 * The first message after subscribing is a full snapshot; later messages contain only the changed coins.
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export type FastAssetCtxsEvent = {
  /** Mark and mid prices for a single asset. */
  [coin: string]: {
    /**
     * Mark price.
     * @pattern ^[0-9]+(\.[0-9]+)?$
     */
    markPx?: string;
    /**
     * Mid price.
     * @pattern ^[0-9]+(\.[0-9]+)?$
     */
    midPx?: string | null;
  };
};

// ============================================================
// Execution Logic
// ============================================================

import { parse } from "../../../_base.ts";
import type { ISubscription, ISubscriptionTransport, TransportError } from "../../../transport/mod.ts";
import { canDecompressSync, decompressJson, decompressJsonSync } from "./_base/_decompress.ts";
import type { SubscriptionConfig, SubscriptionOptions } from "./_base/mod.ts";
import { ON_TRACKED_UNSUBSCRIBE, subscriptionTransportIdentity } from "./_base/_identity.ts";

/**
 * Subscribe to mark and mid prices for all assets.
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
 * import { fastAssetCtxs } from "@bloxwap/hyperliquid/api/subscription";
 *
 * const transport = new WebSocketTransport();
 *
 * const sub = await fastAssetCtxs(
 *   { transport },
 *   (data) => console.log(data),
 * );
 * ```
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export function fastAssetCtxs(
  config: SubscriptionConfig,
  listener: (data: FastAssetCtxsEvent) => void,
  options?: SubscriptionOptions,
): Promise<ISubscription> {
  const payload = parse(FastAssetCtxsRequest, { type: "fastAssetCtxs" });
  const identity = subscriptionTransportIdentity(config.transport);
  let decoder = DECODERS.get(identity);
  if (decoder === undefined) {
    decoder = createDecoder();
    DECODERS.set(identity, decoder);
  }
  const recipient: Recipient = { listener, active: true, onDecodeError: options?.onDecodeError };
  decoder.add(recipient);
  let failureSignal: AbortSignal | undefined;
  const retire = (): void => {
    recipient.active = false;
    decoder.delete(recipient);
    options?.signal?.removeEventListener("abort", retire);
    failureSignal?.removeEventListener("abort", retire);
  };
  options?.signal?.addEventListener("abort", retire, { once: true });
  if (options?.signal?.aborted) retire();
  const subscribeOptions = {
    ...options,
    [ON_TRACKED_UNSUBSCRIBE]: retire,
    onError: (error: TransportError): void => {
      retire();
      options?.onError?.(error);
    },
  };
  try {
    // One shared listener identity gives the transport manager one event registration while
    // retaining an independent transport lease, cancellation and error callback for each caller.
    return config.transport.subscribe<string>(payload.type, payload, decoder.onFrame, subscribeOptions).then(
      (subscription) => {
        failureSignal = subscription.failureSignal;
        failureSignal?.addEventListener("abort", retire, { once: true });
        if (failureSignal?.aborted) retire();
        return {
          failureSignal,
          unsubscribe: (): Promise<void> => {
            retire();
            return subscription.unsubscribe();
          },
        };
      },
      (error) => {
        retire();
        throw error;
      },
    );
  } catch (error) {
    retire();
    throw error;
  }
}

/** A local caller whose lease is independent of the shared decode queue. */
interface Recipient {
  onDecodeError?: (error: unknown) => void;
  listener: (data: FastAssetCtxsEvent) => void;
  active: boolean;
}
interface Decoder {
  add(recipient: Recipient): void;
  delete(recipient: Recipient): void;
  onFrame: (event: CustomEvent<string>) => void;
}
/** Weak transport ownership: decoders never retain unrelated or discarded transports. */
const DECODERS = new WeakMap<ISubscriptionTransport, Decoder>();
/** Logged for a nonterminal corrupt frame or throwing listener. */
const DELIVERY_FAILED = "fastAssetCtxs: failed to deliver an event, continuing with the next one:";

interface QueuedFrame {
  data: string;
  targets: Recipient | Recipient[];
}

function createDecoder(): Decoder {
  const recipients = new Set<Recipient>();
  let sole: Recipient | undefined;
  // Flat FIFO drained by a single async loop instead of a per-frame `queue = queue.then(...)`
  // promise chain: eliminates per-frame promise/closure allocations, releases base64 payloads
  // immediately before awaiting inflate, and drops the backlog in O(1) when all leases retire.
  const pending: (QueuedFrame | undefined)[] = [];
  let head = 0;
  let draining = false;

  const drain = async (): Promise<void> => {
    try {
      while (head < pending.length) {
        const item = pending[head]!;
        pending[head++] = undefined;
        if (head === pending.length) {
          pending.length = 0;
          head = 0;
        } else if (head >= 64) {
          pending.splice(0, head);
          head = 0;
        }
        // Retired leases must not spend decompression/parse work ahead of live queued frames.
        if (!hasActiveRecipient(item.targets)) continue;
        try {
          fanOut(await decompressJson<FastAssetCtxsEvent>(item.data), item.targets);
        } catch (error) {
          notifyDecodeError(item.targets, error);
          console.error(DELIVERY_FAILED, error);
        }
      }
    } finally {
      draining = false;
    }
  };

  return {
    add(recipient: Recipient): void {
      recipients.add(recipient);
      sole = recipients.size === 1 ? recipient : undefined;
    },
    delete(recipient: Recipient): void {
      recipients.delete(recipient);
      sole = recipients.size === 1 ? recipients.values().next().value : undefined;
      if (recipients.size === 0) {
        pending.length = 0;
        head = 0;
      }
    },
    onFrame: (event: CustomEvent<string>): void => {
      // Capture the recycled shell and current leases synchronously. Later subscribers must
      // not receive old queued frames, and retiring a lease suppresses its pending delivery.
      const count = recipients.size;
      if (count === 0) return;
      const data = event.detail;
      const targets = count === 1 ? sole! : [...recipients];
      if (canDecompressSync() && !draining) {
        try {
          fanOut(decompressJsonSync<FastAssetCtxsEvent>(data), targets);
        } catch (error) {
          notifyDecodeError(targets, error);
          console.error(DELIVERY_FAILED, error);
        }
        return;
      }
      pending.push({ data, targets });
      if (!draining) {
        draining = true;
        // Defer the first pop by one microtask so same-turn unsubscribe/abort/close retires
        // queued frames before decompression starts.
        queueMicrotask(() => void drain());
      }
    },
  };
}

/**
 * Decode once, retaining the existing mutable callback contract: multiple callers receive
 * independent outer maps and price records. One caller uses the parsed object directly.
 */
function fanOut(data: FastAssetCtxsEvent, targets: Recipient | Recipient[]): void {
  if (!data || typeof data !== "object" || Array.isArray(data)) {
    throw new Error("Invalid fastAssetCtxs payload");
  }
  if (!Array.isArray(targets)) {
    invoke(targets, data);
    return;
  }
  let coins: string[] | undefined;
  let last = targets.length - 1;
  for (let index = 0; index <= last; index++) {
    // Earlier callbacks can retire later recipients. Keep the original for the final live one.
    while (last > index && !targets[last].active) last--;
    const recipient = targets[index];
    if (!recipient.active) continue;
    if (index === last) {
      invoke(recipient, data);
      break;
    }
    const copy: FastAssetCtxsEvent = {};
    for (const coin of (coins ??= Object.keys(data))) {
      const prices = { ...data[coin] };
      if (coin === "__proto__")
        Object.defineProperty(copy, coin, { value: prices, enumerable: true, writable: true, configurable: true });
      else copy[coin] = prices;
    }
    invoke(recipient, copy);
  }
}
/** Whether a captured delivery still has a live lease before queued decoding begins. */
function hasActiveRecipient(targets: Recipient | Recipient[]): boolean {
  if (!Array.isArray(targets)) return targets.active;
  for (const recipient of targets) if (recipient.active) return true;
  return false;
}
function invoke(recipient: Recipient, data: FastAssetCtxsEvent): void {
  if (!recipient.active) return;
  try {
    recipient.listener(data);
  } catch (error) {
    console.error(DELIVERY_FAILED, error);
  }
}

function notifyDecodeError(targets: Recipient | Recipient[], error: unknown): void {
  for (const target of Array.isArray(targets) ? targets : [targets]) {
    if (target.active) {
      try {
        target.onDecodeError?.(error);
      } catch (cause) {
        console.error(DELIVERY_FAILED, cause);
      }
    }
  }
}
