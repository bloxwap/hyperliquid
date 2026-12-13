import type { ISubscription, TransportError } from "../../../../transport/_base.ts";
import type { SubscriptionConfig, SubscriptionOptions } from "./_config.ts";
import { canDecompressSync, decompressJson, decompressJsonSync } from "./_decompress.ts";
import { ON_TRACKED_UNSUBSCRIBE } from "./_identity.ts";

/** Preserve wire order even in browsers where inflation is asynchronous. */
export async function compressed<T>(
  config: SubscriptionConfig,
  channel: "pac" | "sac",
  listener: (data: T) => void,
  options?: SubscriptionOptions,
): Promise<ISubscription> {
  let active = true;
  let queue: Promise<void> | undefined;
  const retire = (): void => {
    active = false;
  };
  const live = (): boolean => active && !options?.signal?.aborted;
  const deliver = (value: T): void => {
    if (!live()) return;
    try {
      listener(value);
    } catch (error) {
      console.error(channel, error);
    }
  };
  const failed = (error: unknown): void => {
    if (live()) {
      try {
        if (options?.onDecodeError) options.onDecodeError(error);
        else console.error(channel, error);
      } catch (cause) {
        console.error(channel, cause);
      }
    }
  };
  const subscription = await config.transport.subscribe<string>(
    channel,
    { type: channel },
    (event) => {
      const data = event.detail;
      if (!live()) return;
      if (canDecompressSync() && !queue) {
        try {
          deliver(decompressJsonSync<T>(data));
        } catch (error) {
          failed(error);
        }
        return;
      }
      queue = (queue ?? Promise.resolve())
        .then(async () => {
          if (live()) deliver(await decompressJson<T>(data));
        })
        .catch(failed);
    },
    {
      ...options,
      [ON_TRACKED_UNSUBSCRIBE]: retire,
      onError(error: TransportError): void {
        retire();
        options?.onError?.(error);
      },
    } as SubscriptionOptions,
  );
  return {
    failureSignal: subscription.failureSignal,
    unsubscribe(): Promise<void> {
      retire();
      return subscription.unsubscribe();
    },
  };
}
