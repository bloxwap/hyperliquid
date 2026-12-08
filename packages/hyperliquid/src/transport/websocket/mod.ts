/**
 * WebSocket transport for {@link https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions | subscriptions}
 * and {@link https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/post-requests | POST requests}.
 *
 * Use {@link WebSocketTransport} for real-time subscriptions and for lower-latency API requests.
 *
 * @example
 * ```ts
 * import { SubscriptionClient, WebSocketTransport } from "@bloxwap/hyperliquid";
 *
 * const transport = new WebSocketTransport();
 * const client = new SubscriptionClient({ transport });
 *
 * const subscription = await client.allMids((data) => {
 *   console.log(data.mids);
 * });
 *
 * await subscription.unsubscribe();
 * ```
 *
 * @module
 */

import { ReconnectingWebSocket, type ReconnectingWebSocketOptions } from "./_reconnectingSocket.ts";
import type { IRequestTransport, ISubscription, ISubscriptionTransport } from "../_base.ts";
import { WebSocketConnectionEvents, type WebSocketConnectionState } from "./_connectionState.ts";
import { WebSocketDispatcher, WebSocketRequestError } from "./_dispatcher.ts";
import { HyperliquidEventTarget } from "./_events.ts";
import { WebSocketKeepAlive, type WebSocketKeepAliveOptions } from "./_keepAlive.ts";
import {
  sharedWebSocketQuota,
  WebSocketQuota,
  type WebSocketQuotaOptions,
  type WebSocketRateLimitOptions,
} from "./_quota.ts";
import { WebSocketSubscriptionManager } from "./_subscriptionManager.ts";
import { resolveTransportIsTestnet } from "../_network.ts";
import { resolveRuntime, type Runtime } from "../runtime.ts";

export { WebSocketQuota, type WebSocketQuotaOptions, type WebSocketRateLimitOptions, WebSocketRequestError };
export {
  WebSocketConnectionEvents,
  type WebSocketConnectionEventMap,
  type WebSocketConnectionState,
} from "./_connectionState.ts";

/** Configuration options for the WebSocket transport layer. */
export interface WebSocketTransportOptions {
  /**
   * Clock, timer, and jitter overrides for this transport's reconnects, request timeouts, and
   * keep-alive. Missing members fall back to the platform; resolved once at construction.
   *
   * The default shared {@linkcode WebSocketQuota} keeps the platform clock: pass a
   * {@linkcode quota} built with the same runtime to drive connection and message budgets too.
   */
  runtime?: Partial<Runtime>;
  /**
   * Creates the underlying sockets in place of the global `WebSocket`, which is left untouched.
   *
   * Default: `new WebSocket(url, protocols)`, read from the global at connection time.
   */
  webSocketFactory?: (url: string, protocols?: string | string[]) => WebSocket;
  /**
   * Indicates this transport uses testnet endpoint.
   *
   * When omitted, a known Hyperliquid {@linkcode url} selects the network
   * (`api.hyperliquid.xyz` and `rpc.hyperliquid.xyz` are mainnet,
   * `api.hyperliquid-testnet.xyz` and `rpc.hyperliquid-testnet.xyz` are testnet), which also
   * selects the shared WebSocket quota. An explicit value that disagrees with one of those
   * hosts throws. Any other host — a proxy, a local node — is not checked.
   *
   * Default: `false`, or the network derived from a known Hyperliquid URL
   */
  isTestnet?: boolean;
  /**
   * Custom WebSocket endpoint for API and Subscription requests.
   * - Mainnet:
   *   - API: `wss://api.hyperliquid.xyz/ws`
   *   - Explorer: `wss://rpc.hyperliquid.xyz/ws`
   * - Testnet:
   *   - API: `wss://api.hyperliquid-testnet.xyz/ws`
   *   - Explorer: `wss://rpc.hyperliquid-testnet.xyz/ws`
   *
   * Default: `wss://api.hyperliquid.xyz/ws` for mainnet, `wss://api.hyperliquid-testnet.xyz/ws` for testnet
   */
  url?: string | URL;
  /**
   * Timeout for requests in ms. Set to `null` to disable.
   *
   * Default: `10_000`
   */
  timeout?: number | null;
  /** Reconnection policy configuration for closed connections. */
  reconnect?: ReconnectingWebSocketOptions;
  /** Keep-alive ping/pong watchdog configuration. */
  keepAlive?: WebSocketKeepAliveOptions;
  /**
   * Enable automatic re-subscription to Hyperliquid subscription after reconnection.
   *
   * Default: `true`
   */
  resubscribe?: boolean;
  /**
   * The per-IP budget this transport draws from: subscriptions, unique users, and outbound
   * messages.
   *
   * Hyperliquid scopes every WebSocket limit to the client IP rather than to the connection,
   * so by default all transports on the same network share one {@linkcode WebSocketQuota} and
   * the guards count what the server counts. The shared default also paces outbound messages
   * against the documented 2000/minute budget: `subscribe`/`unsubscribe` frames wait for a
   * token when the budget is spent, while `post` frames and keep-alive pings only ever debit
   * it, so pacing can delay subscription traffic but never an order.
   *
   * Pass an instance to override the default — a process behind several egress IPs needs one
   * quota per IP, a test usually wants isolation, and a directly constructed
   * `new WebSocketQuota()` (no `rateLimit`) is the opt-out from pacing: it keeps the
   * subscription and unique-user guards but never delays a frame client-side.
   *
   * @example Opt out of outbound message pacing (accounting only; nothing waits)
   * ```ts
   * import { WebSocketQuota, WebSocketTransport } from "@bloxwap/hyperliquid";
   *
   * const transport = new WebSocketTransport({ quota: new WebSocketQuota() });
   * ```
   *
   * Default: {@linkcode sharedWebSocketQuota} for this network
   */
  quota?: WebSocketQuota;
}

/** Mainnet API WebSocket URL. */
export const MAINNET_API_WS_URL = "wss://api.hyperliquid.xyz/ws";
/** Testnet API WebSocket URL. */
export const TESTNET_API_WS_URL = "wss://api.hyperliquid-testnet.xyz/ws";
/** Mainnet RPC WebSocket URL. */
export const MAINNET_RPC_WS_URL = "wss://rpc.hyperliquid.xyz/ws";
/** Testnet RPC WebSocket URL. */
export const TESTNET_RPC_WS_URL = "wss://rpc.hyperliquid-testnet.xyz/ws";

/** Pending caller awaiting {@linkcode WebSocketTransport.ready}. */
interface ReadyWaiter {
  resolve: () => void;
  reject: (reason?: unknown) => void;
  signal?: AbortSignal;
  onAbort?: () => void;
}

/**
 * WebSocket transport for the Hyperliquid API.
 *
 * @example
 * ```ts
 * import { WebSocketTransport } from "@bloxwap/hyperliquid";
 *
 * const transport = new WebSocketTransport();
 * const mids = await transport.request("info", { type: "allMids" });
 * transport.close();
 * ```
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/post-requests
 */
export class WebSocketTransport implements IRequestTransport<"info" | "exchange">, ISubscriptionTransport {
  /**
   * Indicates this transport uses testnet endpoint.
   *
   * Resolved at construction from {@linkcode WebSocketTransportOptions.isTestnet} and `url`
   * when that URL is a known Hyperliquid host. The shared quota is keyed by this value.
   */
  readonly isTestnet: boolean;
  /** The WebSocket that is used for communication. */
  readonly socket: ReconnectingWebSocket;
  /** Enable automatic re-subscription to Hyperliquid subscription after reconnection. */
  get resubscribe(): boolean {
    return this._subscriptionManager.resubscribe;
  }
  set resubscribe(value: boolean) {
    this._subscriptionManager.resubscribe = value;
  }
  /** Timeout for requests in ms. Set to `null` to disable. */
  get timeout(): number | null {
    return this._dispatcher.timeout;
  }
  set timeout(value: number | null) {
    this._dispatcher.timeout = value;
  }

  /** Current connection lifecycle state; transitions are dispatched on {@linkcode WebSocketTransport.events}. */
  get connectionState(): WebSocketConnectionState {
    return this.events.state;
  }

  /** The per-IP budget this transport draws from; shared with every transport that was not given its own. */
  readonly quota: WebSocketQuota;

  /**
   * Connection lifecycle events: dispatches `connectionstatechange`
   * (`CustomEvent<{@linkcode WebSocketConnectionState}>`) on every transition — `connecting`,
   * `connected`, `reconnecting`, `disconnected`.
   *
   * @example
   * ```ts
   * import { WebSocketTransport } from "@bloxwap/hyperliquid";
   *
   * const transport = new WebSocketTransport();
   * transport.events.addEventListener("connectionstatechange", (event) => {
   *   console.log(event.detail);
   * });
   * ```
   */
  readonly events: WebSocketConnectionEvents;

  private readonly _hlEvents: HyperliquidEventTarget;
  private readonly _dispatcher: WebSocketDispatcher;
  private readonly _subscriptionManager: WebSocketSubscriptionManager;
  private readonly _readyWaiters: Set<ReadyWaiter> = new Set();
  private _readyListening = false;
  private readonly _onReadyOpen: () => void;
  private readonly _onReadyTerminated: () => void;

  /**
   * Creates the transport and immediately starts connecting.
   *
   * @throws {TypeError} When `isTestnet` disagrees with a known Hyperliquid `url`.
   */
  constructor(options?: WebSocketTransportOptions) {
    // Before the quota and the socket: a mismatch must not open a connection or take a slot
    // on the wrong network's shared budget.
    this.isTestnet = resolveTransportIsTestnet("WebSocketTransport", options?.isTestnet, [
      { name: "url", url: options?.url },
    ]);
    this.quota = options?.quota ?? sharedWebSocketQuota(this.isTestnet);
    // Resolved once and shared by the socket, dispatcher, and keep-alive.
    const runtime = resolveRuntime(options?.runtime ?? options?.reconnect?.runtime);

    this.socket = new ReconnectingWebSocket(
      options?.url ?? (this.isTestnet ? TESTNET_API_WS_URL : MAINNET_API_WS_URL),
      {
        ...options?.reconnect,
        runtime,
        webSocketFactory: options?.webSocketFactory ?? options?.reconnect?.webSocketFactory,
        acquireConnection: (signal: AbortSignal): (() => void) | Promise<() => void> =>
          this.quota.acquireConnection(signal),
      },
    );
    this.events = new WebSocketConnectionEvents(this.socket);

    this._hlEvents = new HyperliquidEventTarget(this.socket);
    this._dispatcher = new WebSocketDispatcher(
      this.socket,
      this._hlEvents,
      options?.timeout === undefined ? 10_000 : options.timeout,
      this.quota,
      runtime,
    );
    // The keep-alive watchdog is fully self-contained: it exposes no API and drives itself from the
    // socket's own "open"/"close"/"error" events, which keep it reachable. Nothing to hold on to.
    new WebSocketKeepAlive(this.socket, this._hlEvents, options?.keepAlive, this.quota, runtime);
    this._subscriptionManager = new WebSocketSubscriptionManager(
      this.socket,
      this._dispatcher,
      this._hlEvents,
      options?.resubscribe ?? true,
      this.quota,
    );

    // One shared pair of socket listeners fans out to all concurrent `ready()` callers and
    // detaches as soon as the waiter set empties, avoiding per-caller AbortController and
    // EventTarget listener churn during startup and reconnect bursts.
    this._onReadyOpen = (): void => {
      this._detachReadyListeners();
      const waiters = [...this._readyWaiters];
      this._readyWaiters.clear();
      for (const waiter of waiters) {
        if (waiter.onAbort !== undefined) waiter.signal!.removeEventListener("abort", waiter.onAbort);
        waiter.resolve();
      }
    };
    this._onReadyTerminated = (): void => {
      this._detachReadyListeners();
      const waiters = [...this._readyWaiters];
      this._readyWaiters.clear();
      const reason = this.socket.terminationSignal.reason;
      for (const waiter of waiters) {
        if (waiter.onAbort !== undefined) waiter.signal!.removeEventListener("abort", waiter.onAbort);
        waiter.reject(new WebSocketRequestError("Failed to establish WebSocket connection", { cause: reason }));
      }
    };
  }

  private _detachReadyListeners(): void {
    this._readyListening = false;
    this.socket.removeEventListener("open", this._onReadyOpen);
    this.socket.terminationSignal.removeEventListener("abort", this._onReadyTerminated);
  }

  /**
   * Sends a request to the Hyperliquid API via WebSocket.
   *
   * The `explorer` endpoint is HTTP-only and not supported by this transport.
   *
   * @param endpoint The API endpoint to send the request to.
   * @param payload The payload to send with the request.
   * @param signal {@link https://developer.mozilla.org/en-US/docs/Web/API/AbortSignal | AbortSignal} to cancel the request.
   * @return A promise that resolves with the parsed response payload.
   *
   * @throws {WebSocketRequestError} An error that occurs when a WebSocket request fails.
   *
   * @example
   * ```ts
   * import { WebSocketTransport } from "@bloxwap/hyperliquid";
   *
   * const transport = new WebSocketTransport();
   * const mids = await transport.request("info", { type: "allMids" });
   * ```
   */
  request<T>(endpoint: "info" | "exchange", payload: unknown, signal?: AbortSignal): Promise<T> {
    const wrapped = { type: endpoint === "exchange" ? "action" : endpoint, payload };
    return this._dispatcher.request<T>(
      "post",
      wrapped,
      signal,
      endpoint === "exchange" ? { exchangePayload: payload } : undefined,
    );
  }

  /**
   * Subscribes to a Hyperliquid event channel.
   *
   * On the channels that carry a discriminator in both the payload and the frame — `coin` for
   * `l2Book`, `user` for `userFills`, and so on — the listener receives only the frames matching
   * this `payload`, instead of every frame on the channel. Channels without such a discriminator
   * (`allMids`, `userEvents`, anything unrecognized) still deliver every frame, and so does a
   * payload that carries none. A frame missing the discriminator reaches only those unkeyed
   * subscriptions — it is a frame the API's own per-channel filters discard anyway.
   *
   * @param channel The event channel to listen to.
   * @param payload The payload to send with the subscription request.
   * @param listener The function to call when the event is dispatched.
   * @param options Subscription options; see {@linkcode WebSocketSubscriptionManager.subscribe}.
   * @return A promise that resolves with a subscription handle once the server confirms the
   *         subscription. On this transport the handle always carries a `failureSignal`, which
   *         aborts with the same failure `onError` reports — and never on a voluntary
   *         `unsubscribe()` — so a subscriber without `onError` still observes a dying feed.
   *
   * @throws {WebSocketRequestError} An error that occurs when the subscription request fails.
   *
   * @example
   * ```ts
   * import { WebSocketTransport } from "@bloxwap/hyperliquid";
   *
   * const transport = new WebSocketTransport();
   * const subscription = await transport.subscribe("allMids", { type: "allMids" }, (event) => {
   *   console.log(event.detail);
   * });
   *
   * await subscription.unsubscribe();
   * ```
   */
  subscribe<T>(
    channel: string,
    payload: unknown,
    listener: (data: CustomEvent<T>) => void,
    options?: {
      /** Stops waiting for the confirmation and detaches the listener. */
      signal?: AbortSignal;
      /**
       * Callback invoked at most once per `subscribe()` call, when an already confirmed subscription fails:
       * - the server rejects a re-subscription after a reconnect;
       * - the connection is permanently terminated;
       * - the connection goes down while re-subscription is disabled.
       *
       * When several calls share one underlying subscription, every caller's callback fires.
       * Failures before the confirmation reject the `subscribe()` promise instead.
       * After the callback fires, the subscription is removed and no further events or errors follow.
       * The same failure also aborts the resolved handle's `failureSignal`.
       */
      onError?: (error: WebSocketRequestError) => void;
    },
  ): Promise<ISubscription> {
    return this._subscriptionManager.subscribe(channel, payload, listener, options);
  }

  /**
   * Waits until the WebSocket connection is ready.
   *
   * @param signal Stops waiting for the connection; the connection itself keeps establishing.
   * @return A promise that resolves once the connection is open.
   *
   * @throws {WebSocketRequestError} When the connection is permanently terminated, or when `signal` aborts the waiting.
   *
   * @example
   * ```ts
   * import { WebSocketTransport } from "@bloxwap/hyperliquid";
   *
   * const transport = new WebSocketTransport();
   * await transport.ready(AbortSignal.timeout(5_000));
   * ```
   */
  ready(signal?: AbortSignal): Promise<void> {
    if (signal?.aborted) {
      return Promise.reject(
        new WebSocketRequestError("Waiting for the connection was aborted", { cause: signal.reason }),
      );
    }
    if (this.socket.terminationSignal.aborted) {
      return Promise.reject(
        new WebSocketRequestError("Failed to establish WebSocket connection", {
          cause: this.socket.terminationSignal.reason,
        }),
      );
    }
    if (this.socket.readyState === ReconnectingWebSocket.OPEN) return Promise.resolve();

    return new Promise((resolve, reject) => {
      const waiter: ReadyWaiter = { resolve, reject };
      if (signal !== undefined) {
        const onAbort = (): void => {
          this._readyWaiters.delete(waiter);
          if (this._readyWaiters.size === 0) this._detachReadyListeners();
          reject(new WebSocketRequestError("Waiting for the connection was aborted", { cause: signal.reason }));
        };
        waiter.signal = signal;
        waiter.onAbort = onAbort;
        signal.addEventListener("abort", onAbort, { once: true });
      }
      this._readyWaiters.add(waiter);
      if (!this._readyListening) {
        this._readyListening = true;
        this.socket.addEventListener("open", this._onReadyOpen);
        this.socket.terminationSignal.addEventListener("abort", this._onReadyTerminated);
      }
    });
  }

  /**
   * Permanently closes the WebSocket connection.
   *
   * @example
   * ```ts
   * import { WebSocketTransport } from "@bloxwap/hyperliquid";
   *
   * const transport = new WebSocketTransport();
   * transport.close();
   * ```
   */
  close(): void {
    // socket.close() terminates synchronously on every path: when it returns,
    // the termination signal is already aborted — there is nothing to await.
    //
    // Subscribing to the final "close" event instead would deadlock in one
    // case: when this method runs inside a "close" listener, the socket treats
    // the event being dispatched as its final one and never fires another, so
    // a listener added here would never be invoked.
    this.socket.close();
  }
}
