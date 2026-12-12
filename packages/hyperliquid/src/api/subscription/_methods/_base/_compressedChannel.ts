/**
 * Per-transport shared decoder and fan-out helper for whole-channel compressed WebSocket
 * subscriptions (`fastAssetCtxs`, `pac`, `sac`).
 *
 * Each channel decodes an incoming base64 + raw DEFLATE frame at most once per transport regardless
 * of how many local listeners are subscribed, while preserving independent per-caller leases,
 * arrival ordering, and mutable callback isolation.
 *
 * @module
 */

import type { ISubscription, ISubscriptionTransport, TransportError } from "../../../../transport/mod.ts";
import { canDecompressSync, decompressJson, decompressJsonSync } from "./_decompress.ts";
import { ON_TRACKED_UNSUBSCRIBE, subscriptionTransportIdentity } from "./_identity.ts";
import type { SubscriptionConfig, SubscriptionOptions } from "./mod.ts";

/** A local caller whose lease is independent of the shared decode queue. */
interface Recipient<T> {
  listener: (data: T) => void;
  active: boolean;
}

interface Decoder<T> {
  add(recipient: Recipient<T>): void;
  delete(recipient: Recipient<T>): void;
  onFrame: (event: CustomEvent<string>) => void;
}

interface QueuedFrame<T> {
  data: string;
  targets: Recipient<T> | Recipient<T>[];
}

/** Pre-extracted key/value arrays for fanning out a coin-keyed record to multiple listeners. */
export interface RecordCloneState {
  readonly keys: readonly string[];
  readonly values: readonly Record<string, unknown>[];
  readonly hasProto: boolean;
}

/** Pre-extracts keys, values, and `__proto__` presence once per multi-listener frame. */
export function prepareRecordClone<T extends Record<string, Record<string, unknown>>>(data: T): RecordCloneState {
  const keys = Object.keys(data);
  const len = keys.length;
  const values = new Array<Record<string, unknown>>(len);
  for (let i = 0; i < len; i++) values[i] = data[keys[i]!]!;
  return { keys, values, hasProto: Object.hasOwn(data, "__proto__") };
}

/**
 * Shallow-clone a coin-keyed record of flat objects (`fastAssetCtxs`, `sac`), preserving an own
 * `__proto__` key without mutating the object's prototype.
 */
export function cloneRecordOfObjects<T extends Record<string, Record<string, unknown>>>(
  _data: T,
  state: RecordCloneState,
): T {
  const { keys, values, hasProto } = state;
  const len = keys.length;
  const copy: Record<string, Record<string, unknown>> = {};
  if (hasProto) {
    for (let i = 0; i < len; i++) {
      const coin = keys[i]!;
      const value = { ...values[i]! };
      if (coin === "__proto__") {
        Object.defineProperty(copy, coin, { value, enumerable: true, writable: true, configurable: true });
      } else {
        copy[coin] = value;
      }
    }
  } else {
    for (let i = 0; i < len; i++) {
      copy[keys[i]!] = { ...values[i]! };
    }
  }
  return copy as T;
}

/**
 * Create a per-transport shared subscription handler for a whole-channel base64 + raw DEFLATE
 * JSON stream (`fastAssetCtxs`, `pac`, `sac`).
 */
export function createCompressedChannel<T, S = undefined>(options: {
  channel: string;
  prepareClone?: (data: T) => S;
  clone: (data: T, state: S) => T;
}): (
  config: SubscriptionConfig,
  payload: { type: string },
  listener: (data: T) => void,
  subOptions?: SubscriptionOptions,
) => Promise<ISubscription> {
  const { channel, prepareClone, clone } = options;
  /** Logged for a nonterminal corrupt frame or throwing listener. */
  const deliveryFailed = `${channel}: failed to deliver an event, continuing with the next one:`;
  /** Weak transport ownership: decoders never retain unrelated or discarded transports. */
  const decoders = new WeakMap<ISubscriptionTransport, Decoder<T>>();

  function invoke(recipient: Recipient<T>, data: T): void {
    if (!recipient.active) return;
    try {
      recipient.listener(data);
    } catch (error) {
      console.error(deliveryFailed, error);
    }
  }

  /**
   * Decode once, retaining the existing mutable callback contract: multiple callers receive
   * independent copies via `clone`, while one caller (or the final live recipient) uses the
   * parsed object directly.
   */
  function fanOut(data: T, targets: Recipient<T> | Recipient<T>[]): void {
    if (!Array.isArray(targets)) {
      invoke(targets, data);
      return;
    }
    let state: S | undefined;
    let prepared = false;
    let last = targets.length - 1;
    for (let index = 0; index <= last; index++) {
      // Earlier callbacks can retire later recipients. Keep the original for the final live one.
      while (last > index && !targets[last]!.active) last--;
      const recipient = targets[index]!;
      if (!recipient.active) continue;
      if (index === last) {
        invoke(recipient, data);
        break;
      }
      if (!prepared) {
        prepared = true;
        state = prepareClone?.(data);
      }
      invoke(recipient, clone(data, state as S));
    }
  }

  function createDecoder(): Decoder<T> {
    const recipients = new Set<Recipient<T>>();
    let sole: Recipient<T> | undefined;
    // Copy-on-write snapshot array reused across multi-listener frames until `add`/`delete`
    // changes membership, avoiding `[...recipients]` per frame while keeping queued targets frozen.
    let recipientsSnapshot: Recipient<T>[] | undefined;
    // Flat FIFO drained by a single async loop instead of a per-frame `queue = queue.then(...)`
    // promise chain: eliminates per-frame promise/closure allocations, releases base64 payloads
    // immediately before awaiting inflate, and drops the backlog in O(1) when all leases retire.
    const pending: (QueuedFrame<T> | undefined)[] = [];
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
            fanOut(await decompressJson<T>(item.data), item.targets);
          } catch (error) {
            console.error(deliveryFailed, error);
          }
        }
      } finally {
        draining = false;
      }
    };

    return {
      add(recipient: Recipient<T>): void {
        recipients.add(recipient);
        sole = recipients.size === 1 ? recipient : undefined;
        recipientsSnapshot = undefined;
      },
      delete(recipient: Recipient<T>): void {
        recipients.delete(recipient);
        sole = recipients.size === 1 ? recipients.values().next().value : undefined;
        recipientsSnapshot = undefined;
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
        const targets = count === 1 ? sole! : (recipientsSnapshot ??= [...recipients]);
        if (canDecompressSync() && !draining) {
          try {
            fanOut(decompressJsonSync<T>(data), targets);
          } catch (error) {
            console.error(deliveryFailed, error);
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

  return (
    config: SubscriptionConfig,
    payload: { type: string },
    listener: (data: T) => void,
    subOptions?: SubscriptionOptions,
  ): Promise<ISubscription> => {
    const identity = subscriptionTransportIdentity(config.transport);
    let decoder = decoders.get(identity);
    if (decoder === undefined) {
      decoder = createDecoder();
      decoders.set(identity, decoder);
    }
    const recipient: Recipient<T> = { listener, active: true };
    decoder.add(recipient);
    let failureSignal: AbortSignal | undefined;
    const retire = (): void => {
      if (!recipient.active) return;
      recipient.active = false;
      decoder.delete(recipient);
      subOptions?.signal?.removeEventListener("abort", retire);
      failureSignal?.removeEventListener("abort", retire);
    };
    subOptions?.signal?.addEventListener("abort", retire, { once: true });
    if (subOptions?.signal?.aborted) retire();
    const subscribeOptions = {
      ...subOptions,
      [ON_TRACKED_UNSUBSCRIBE]: retire,
      onError: (error: TransportError): void => {
        retire();
        subOptions?.onError?.(error);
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
  };
}

/** Whether a captured delivery still has a live lease before queued decoding begins. */
function hasActiveRecipient<T>(targets: Recipient<T> | Recipient<T>[]): boolean {
  if (!Array.isArray(targets)) return targets.active;
  for (let i = 0; i < targets.length; i++) if (targets[i]!.active) return true;
  return false;
}
