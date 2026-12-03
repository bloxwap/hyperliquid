/**
 * Mock transport for offline Subscription API tests.
 *
 * Records every `subscribe(...)` call — channel, validated payload, wrapped listener and
 * options — and resolves with a stub {@linkcode ISubscription}, so tests can assert exactly
 * what the API layer sent and replay synthetic events through the captured listener. `unsubscribe()`
 * calls on the issued handles are counted on {@linkcode MockSubscriptionTransport.unsubscribeCalls}.
 *
 * Event delivery mirrors the production WebSocket path: frames are filtered by the same
 * {@linkcode payloadEventType} / {@linkcode getChannelRoute} routing table the
 * `HyperliquidEventTarget` dispatches with, so a subscription only sees frames that would reach
 * it on a real socket. Residual method-level filters (interval,
 * dex, user when the route is coarser) still run inside the captured listener.
 *
 * @module
 */

import type { ISubscription, ISubscriptionTransport, TransportError } from "@bloxwap/hyperliquid";
import { getChannelRoute, KEY_SEPARATOR, payloadEventType } from "../../../src/transport/websocket/_routing.ts";

/**
 * Whether a frame body on `channel` reaches a listener on the routed `eventType`, by the same
 * rule `HyperliquidEventTarget` dispatches with: the compound slot (primary + secondary key) and,
 * for compound routes, also the primary-only slot.
 */
function routedDelivery(channel: string, eventType: string, detail: unknown): boolean {
  const route = getChannelRoute(channel);
  if (route === undefined) return false;
  const key = route.fromEvent(detail);
  if (key === undefined) return false;
  const primary = channel + KEY_SEPARATOR + key;
  if (eventType === primary) return true;
  const secondary = route.secondaryEvent?.(detail);
  return secondary !== undefined && eventType === primary + KEY_SEPARATOR + secondary;
}

/** Subscription options as seen by the transport. */
export interface MockSubscribeOptions {
  signal?: AbortSignal;
  onError?: (error: TransportError) => void;
}

/** One recorded subscription, after request-schema validation (so `type` is always set). */
export interface MockSubscribeCall {
  channel: string;
  payload: unknown;
  listener: (data: CustomEvent<unknown>) => void;
  options?: MockSubscribeOptions;
  /**
   * Event type the production transport would attach this listener to — the routed type when the
   * channel is keyable, the bare channel otherwise. Computed once at subscribe time.
   */
  eventType: string;
}

/** An {@linkcode ISubscriptionTransport} that records subscriptions instead of opening a socket. */
export class MockSubscriptionTransport implements ISubscriptionTransport {
  readonly calls: MockSubscribeCall[] = [];
  /** Number of `unsubscribe()` calls across every handle this transport issued. */
  unsubscribeCalls = 0;
  /** Extra properties merged into every issued handle (e.g. a transport-provided `failureSignal`). */
  handleExtras?: Partial<ISubscription>;

  subscribe<T>(
    channel: string,
    payload: unknown,
    listener: (data: CustomEvent<T>) => void,
    options?: MockSubscribeOptions,
  ): Promise<ISubscription> {
    this.calls.push({
      channel,
      payload,
      listener: listener as (data: CustomEvent<unknown>) => void,
      options,
      eventType: payloadEventType(channel, payload),
    });
    return Promise.resolve({
      ...this.handleExtras,
      unsubscribe: () => {
        this.unsubscribeCalls++;
        return Promise.resolve();
      },
    });
  }

  /**
   * Replays a server event to the listener captured by the `index`-th subscribe call (default: last).
   *
   * When the subscription is on a routed type, a frame whose route key does not match is dropped —
   * the same filter {@linkcode HyperliquidEventTarget} applies on a live socket.
   */
  emit(detail: unknown, index: number = this.calls.length - 1): void {
    const call = this.calls[index];
    // Bare-channel subscriptions (unrouted channels, or payloads missing the key) receive every
    // frame on the channel. Routed subscriptions only receive frames that hash to the same type.
    if (call.eventType !== call.channel && !routedDelivery(call.channel, call.eventType, detail)) return;
    call.listener({ detail } as CustomEvent<unknown>);
  }
}
