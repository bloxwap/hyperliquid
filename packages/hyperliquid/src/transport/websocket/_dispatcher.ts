/**
 * WebSocket request dispatcher: sends `post`, `subscribe`, and `unsubscribe`
 * messages and matches responses by id.
 *
 * @module
 */

import { ReconnectingWebSocket } from "./_reconnectingSocket.ts";
import * as abort from "../_abort.ts";
import { TransportError } from "../_base.ts";
import { DOMException_, Promise_ } from "../_polyfills.ts";
import { redactSignature, UNSERIALIZABLE_REQUEST } from "../_redact.ts";
import type { HyperliquidEventTarget, PostResponse, SubscribeUnsubscribeResponse } from "./_events.ts";
import { isSubset, normalize, normalizedEquals, requestToId, specificity } from "./_id.ts";
import type { WebSocketQuota } from "./_quota.ts";
import { exchangeWireJSON } from "../_wire.ts";
import type { Runtime } from "../runtime.ts";

// =============================================================================
// Errors
// =============================================================================

/**
 * Error thrown when a WebSocket request fails.
 *
 * @example
 * ```ts
 * import { WebSocketRequestError, WebSocketTransport } from "@bloxwap/hyperliquid";
 *
 * const transport = new WebSocketTransport();
 * try {
 *   // Throws on a server rejection, a timeout, an abort, or a lost connection.
 *   await transport.request("info", { type: "allMids" });
 * } catch (error) {
 *   if (error instanceof WebSocketRequestError) {
 *     console.error(error.message, error.request);
 *   }
 * }
 * ```
 */
export class WebSocketRequestError extends TransportError {
  /**
   * The request payload as it went over the wire, if available: a snapshot of the exact
   * serialization the transport sent, with every `signature`/`signatures` value replaced by
   * `"0x<redacted>"` — at any depth, including the `{ type, payload }` envelope this transport
   * wraps exchange requests in and multi-sig `action.signatures` — so logging or forwarding the
   * error cannot leak them. It is always a plain-data copy, never the live object; when the
   * payload could not be serialized at all, it is the constant `"[unserializable request]"`.
   */
  request?: unknown;

  /**
   * Creates a WebSocket request error.
   *
   * The failed request payload goes into `options.request`.
   */
  constructor(message?: string, options?: ErrorOptions & { request?: unknown }) {
    super(message, options);
    this.name = "WebSocketRequestError";
    this.request = redactSignature(options?.request);
  }
}

// =============================================================================
// Internal types
// =============================================================================

/**
 * Outgoing `post` envelope.
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/post-requests
 */
interface PostRequest {
  method: "post";
  id: number;
  request: unknown;
}

/**
 * Outgoing `subscribe` / `unsubscribe` envelope.
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
interface SubscribeUnsubscribeRequest {
  method: "subscribe" | "unsubscribe";
  subscription: unknown;
}

/** Mutable lifecycle shared with the subscription manager for cancelling only unsent attempts. */
export interface RequestLifecycle {
  /** Set before handing the frame to the socket, which may have accepted it even if send throws. */
  sent: boolean;
  /** Aborts this pending request attempt; cleared after settlement. */
  abort?: (reason?: unknown) => void;
}

/**
 * Internal-only precomputation and lifecycle tracking a trusted caller can hand to {@linkcode WebSocketDispatcher.request}.
 * The dispatcher class is not re-exported from the package entry point, so this hint never
 * reaches the public API surface.
 */
export interface RequestHint {
  /**
   * The caller's precomputed `requestToId(payload)` for a `subscribe` / `unsubscribe` request.
   * Valid only when `payload` is already in normalized form (the subscription manager's
   * snapshot): the dispatcher then skips its own normalize of the subscription subtree and
   * builds the envelope id by concatenation. Ignored for `post` requests.
   */
  subscriptionId?: string;
  /** The original exchange payload in the transport-owned {type: "action", payload} envelope. */
  exchangePayload?: unknown;
  /** Optional state for retiring an underlying subscription before its frame reaches the socket. */
  lifecycle?: RequestLifecycle;
}

/** A queued request awaiting its response. */
interface PendingRequest {
  id: number | string;
  /**
   * The wire frame, kept until the connection can actually carry it. It is also the snapshot
   * source for the `request` field of any error this entry produces — the live payload is never
   * stored, so errors never traverse it.
   */
  frame: string;
  sent: boolean;
  /** The trusted caller's state to update when a disconnected request is flushed. */
  lifecycle?: RequestLifecycle;
  /**
   * Echo-matching data for a `subscribe` / `unsubscribe` request: the normalized request
   * envelope (the object form of the entry's string id) and its specificity. Absent for `post`
   * requests, which match on their numeric id.
   *
   * Rewritten subscription responses compare a compatible discriminator bucket by subset.
   * Keeping the normalized envelope here avoids re-parsing ids during candidate matching.
   */
  echo?: {
    /** The normalized request envelope compared against the echo. */
    request: unknown;
    /**
     * {@linkcode specificity} of `request`, the tie-breaker between several subset matches.
     * Only the `_findByEcho` fallback scan consumes it — a rare path, taken solely when the
     * server rewrote the echo — so it is computed lazily on first access (see {@linkcode echoData}).
     */
    readonly specificity: number;
    /** Enqueue order, preserving earliest-first ties across fallback candidate buckets. */
    order: number;
    /** Lazily derived discriminator bucket, reused during removal. */
    indexKey?: string;
  };
  // deno-lint-ignore no-explicit-any
  resolve: (value?: any) => void;
  // deno-lint-ignore no-explicit-any
  reject: (reason?: any) => void;
}

// =============================================================================
// Dispatcher
// =============================================================================

/**
 * Owns the WebSocket request queue and matches server responses back to
 * in-flight requests.
 */
export class WebSocketDispatcher {
  /** Timeout for requests in ms. Set to `null` to disable. */
  timeout: number | null;

  private readonly _socket: ReconnectingWebSocket;
  private _lastId = 0;
  /**
   * Every in-flight request, in the order it was queued — a `Set` so removing a settled entry
   * costs no scan and no memmove, while the iteration order the `open` flush relies on is the
   * insertion order an array gave.
   */
  private readonly _queue: Set<PendingRequest> = new Set();
  /** Index of {@linkcode _queue} by numeric `post` id, so a post response matches in O(1). */
  private readonly _posts: Map<number, PendingRequest> = new Map();
  /**
   * Index of {@linkcode _queue} by string subscription id, in enqueue order per bucket. A
   * verbatim server echo normalizes to exactly that id, so the common case matches with one
   * map lookup instead of an O(queue) subset scan per frame — the scan made a burst of N
   * re-subscription echoes cost N² subset checks.
   */
  private readonly _byEchoId: Map<string, PendingRequest[]> = new Map();
  /**
   * Secondary subset candidates, allocated only after the first rewritten echo. Each pending
   * subscription occupies one method/type/coin/user bucket; absent or non-string discriminators
   * are wildcards. An echo probes the at-most-eight compatible buckets instead of the full queue.
   */
  private _echoCandidates: Map<string, Set<PendingRequest>> | undefined;
  private _lastEchoOrder = 0;
  /**
   * Subscription entries in enqueue order, for the `_findByEcho` head probe. Settled entries are
   * skipped lazily from `_echoHead` and compacted away once they outnumber the live ones, so a
   * request that never settles cannot pin every later settled entry. (The head of `_queue`
   * itself is unusable for this: a `Set` keeps deleted slots ahead of its first live entry until
   * it rehashes, so reaching the head after a burst of settlements costs a scan.)
   */
  private _echoFifo: PendingRequest[] = [];
  private _echoHead = 0;
  /** Subscription entries currently queued; bounds `_echoFifo` against settled garbage. */
  private _echoLive = 0;
  /**
   * Bumped by every disconnect fan-out. `request` compares it across its own `socket.send` to
   * notice a close that fired synchronously inside the send — before its entry was queued, so
   * the fan-out had nothing of this request's to reject.
   */
  private _disconnects = 0;
  /** Shared request-timeout scheduler: at most one armed native timer, however many requests are in flight. */
  private readonly _timeouts: abort.TimeoutWheel;
  /**
   * Abort callbacks to invoke when the socket terminates permanently: every in-flight request that
   * was not already settled by its own signal.
   *
   * One listener on the shared `terminationSignal` plus a `Set` of abort callbacks makes attach
   * and detach O(1), avoiding the O(in-flight) listener-list scans on `AbortSignal`.
   */
  private readonly _terminating: Set<(reason?: unknown) => void> = new Set();
  /**
   * The per-IP outbound message budget, or `undefined` when this dispatcher is not budgeted.
   *
   * Hyperliquid caps messages sent at 2000/minute per IP across every connection, and
   * without pacing the SDK overruns it in one burst: at the 1000-subscription cap a single
   * reconnect re-subscribes everything at once, spending half the minute's budget instantly,
   * and a socket flapping under `maxRetries: Infinity` repeats that — which is why the
   * shared default quota paces outbound messages (see `sharedWebSocketQuota` in `_quota.ts`).
   */
  private readonly _quota: WebSocketQuota | undefined;

  constructor(
    socket: ReconnectingWebSocket,
    hlEvents: HyperliquidEventTarget,
    timeout: number | null,
    quota?: WebSocketQuota,
    runtime?: Partial<Runtime>,
  ) {
    this.timeout = timeout;
    this._socket = socket;
    this._timeouts = new abort.TimeoutWheel(runtime);
    this._quota = quota;

    // --- Hyperliquid event handlers ------------------------------------------
    hlEvents.addEventListener("subscriptionResponse", (event) => this._handleSubscriptionResponse(event.detail));
    hlEvents.addEventListener("post", (event) => this._handlePostResponse(event.detail));
    hlEvents.addEventListener("error", (event) => this._handleErrorEvent(event.detail));

    // --- Socket lifecycle ----------------------------------------------------
    // A rejected unsent request is guaranteed to never reach the server.
    const handleDisconnect = (): void => {
      // Snapshot and empty the queue before rejecting, so nothing observes it half-cleared and
      // the abort/`finally` dequeues these rejections trigger find nothing left to do.
      this._disconnects++;
      const abandoned = [...this._queue];
      this._queue.clear();
      this._posts.clear();
      this._byEchoId.clear();
      this._echoCandidates?.clear();
      this._echoFifo = [];
      this._echoHead = 0;
      this._echoLive = 0;
      for (const entry of abandoned) {
        entry.reject(
          frameError(
            entry.sent ? "WebSocket connection closed" : "WebSocket connection closed before the request was sent",
            entry.frame,
            typeof entry.id === "number",
            entry,
          ),
        );
      }
    };
    socket.addEventListener("close", handleDisconnect);
    socket.addEventListener("error", handleDisconnect);
    socket.addEventListener("open", () => {
      // Everything still queued at this point was held back while disconnected.
      for (const entry of this._queue) {
        entry.sent = true;
        if (entry.lifecycle !== undefined) entry.lifecycle.sent = true;
        this._socket.send(entry.frame);
        // Only `post` entries (numeric id) debit the message budget here: their frame is
        // reaching the socket for the first time and the send-immediately charge in
        // `request` never ran. Subscription entries already paid a token in `acquireSend`
        // at request() time; charging them again would double-count every flushed frame.
        // See the send-immediately branch in `request` for the full charging story.
        if (typeof entry.id === "number") this._quota?.chargeSend();
      }
    });

    // --- Termination fan-out -------------------------------------------------
    // ONE listener on the socket's shared termination signal for this dispatcher's whole life,
    // fanning out to the in-flight requests. See {@linkcode _terminating} for why a per-request
    // listener here was quadratic.
    socket.terminationSignal.addEventListener(
      "abort",
      () => {
        const reason = socket.terminationSignal.reason;
        // Snapshot before aborting: each callback runs its request's `finally`, which deletes
        // from this set while it is being iterated.
        const pending = [...this._terminating];
        this._terminating.clear();
        for (let i = 0; i < pending.length; i++) pending[i]!(reason);
      },
      { once: true },
    );
  }

  // ===========================================================================
  // Public API
  // ===========================================================================

  /**
   * Sends a request and resolves with the matched server response.
   *
   * @param signal Cancels the request from the caller's side.
   * @param hint Internal-only precomputed ids; see {@linkcode RequestHint}.
   */
  async request<T>(
    method: "post" | "subscribe" | "unsubscribe",
    payload: unknown,
    signal?: AbortSignal,
    hint?: RequestHint,
  ): Promise<T> {
    // Lightweight per-request abort state: avoids allocating a DOM AbortController, AbortSignal,
    // and EventTarget listener on every request. An AbortController is materialized lazily ONLY on
    // the rare contended pacing path when the outbound message bucket actually has to wait.
    let aborted = false;
    let abortReason: unknown;
    let pacingController: AbortController | undefined;
    let entry: PendingRequest | undefined;
    const abortRequest = (reason?: unknown): void => {
      if (aborted) return;
      aborted = true;
      abortReason = reason;
      if (pacingController !== undefined) pacingController.abort(reason);
      if (entry !== undefined) {
        // Dequeue synchronously: an `open` flush between the abort and the
        // `finally` microtask must not send a frame the caller saw rejected.
        this._dequeue(entry);
        entry.reject(reason);
      }
    };

    const lifecycle = hint?.lifecycle;
    if (lifecycle !== undefined) {
      lifecycle.abort = (reason?: unknown): void =>
        abortRequest(reason === undefined ? new DOMException_("The operation was aborted.", "AbortError") : reason);
    }
    let timeoutMs = this.timeout; // captured again after pacing, when the timeout is armed
    let timeout: ReturnType<abort.TimeoutWheel["schedule"]> | undefined;

    // Caller signal takes precedence over socket termination when both are already aborted.
    let onSignalAbort: (() => void) | undefined;
    if (signal !== undefined) {
      if (signal.aborted) {
        aborted = true;
        abortReason = signal.reason;
      } else {
        onSignalAbort = (): void => abortRequest(signal.reason);
        signal.addEventListener("abort", onSignalAbort, { once: true });
      }
    }
    if (!aborted) {
      if (this._socket.terminationSignal.aborted) {
        aborted = true;
        abortReason = this._socket.terminationSignal.reason;
      } else {
        this._terminating.add(abortRequest);
      }
    }

    // The one serialization of the request envelope — wire form and error snapshot source.
    let frame: string | undefined;
    try {
      // Pace before arming the request timeout: intentional quota waiting cannot time out.
      // Posts retain their synchronous send path so nonce dispatch order cannot change.
      if (method !== "post" && this._quota !== undefined) {
        if (aborted) {
          // An already-aborted caller must not spend outbound quota budget.
          const terminated =
            this._socket.terminationSignal.aborted && abortReason === this._socket.terminationSignal.reason;
          throw new WebSocketRequestError(
            terminated ? "WebSocket connection permanently terminated" : "Request aborted",
            { cause: abortReason, request: payload },
          );
        }
        if (!this._quota.tryAcquireSend()) {
          // Contended pacing path (rare): materialize an AbortController only when waiting.
          pacingController = new AbortController();
          const paced = this._quota.acquireSend(pacingController.signal);
          if (paced !== undefined) {
            try {
              await paced;
            } catch (error) {
              if (error instanceof TransportError) throw error;
              // The manager owns a normalized snapshot: before serialization it is already
              // safe to attach to this error, unlike arbitrary post payloads.
              const terminated =
                this._socket.terminationSignal.aborted && error === this._socket.terminationSignal.reason;
              throw new WebSocketRequestError(
                terminated ? "WebSocket connection permanently terminated" : "Request aborted",
                { cause: error, request: payload },
              );
            }
          }
          pacingController = undefined;
        }
      }
      if (aborted) throw abortReason;
      timeoutMs = this.timeout;
      if (timeoutMs !== null && Number.isFinite(timeoutMs)) {
        timeout = this._timeouts.schedule({ abort: abortRequest }, timeoutMs);
      }

      // --- Build request envelope --------------------------------------------
      let id: number | string;
      let echo: PendingRequest["echo"];
      if (method === "post") {
        id = ++this._lastId;
        if (hint?.exchangePayload !== undefined) {
          const json = exchangeWireJSON(hint.exchangePayload);
          if (json !== undefined) {
            frame = `{"method":"post","id":${id},"request":{"type":"action","payload":${json}}}`;
          }
        }
        if (frame === undefined) {
          const request: PostRequest = { method, id, request: payload };
          frame = JSON.stringify(request);
        }
      } else if (hint?.subscriptionId !== undefined) {
        // The subscription manager hands over the id it already computed; per the hint contract
        // `payload` is its normalized snapshot, so the normalized envelope is one shallow object
        // and its id plain concatenation — no re-normalize of the subscription subtree.
        id = `{"method":"${method}","subscription":${hint.subscriptionId}}`;
        echo = echoData({ method, subscription: payload });
        // That concatenation is character-for-character what `JSON.stringify(request)` produces.
        frame = id;
      } else {
        const request: SubscribeUnsubscribeRequest = { method, subscription: payload };
        const normalized = normalize(request);
        id = JSON.stringify(normalized);
        echo = echoData(normalized);
        frame = JSON.stringify(request);
      }

      // --- Send or queue -----------------------------------------------------
      const sent = this._socket.readyState === ReconnectingWebSocket.OPEN;
      if (sent) {
        if (lifecycle !== undefined) lifecycle.sent = true;
        const disconnects = this._disconnects;
        this._socket.send(frame);
        // A socket may close or terminate synchronously inside `send`. The fan-outs ran before
        // `entry` existed, so they could only mark this request: settle it here the way they
        // would have, instead of queueing an entry nothing will ever answer or reject.
        if (aborted) throw abortReason;
        if (this._disconnects !== disconnects) {
          throw frameError("WebSocket connection closed", frame, method === "post");
        }
        // The charging story, stated once: every frame debits the message budget exactly
        // one time. `subscribe`/`unsubscribe` paid a token in `tryAcquireSend`/`acquireSend` above,
        // whether the frame goes out here or from the `open` flush. A `post` never waited there,
        // so it debits when its frame reaches the socket — here when connected, in the `open`
        // flush when queued while disconnected.
        if (method === "post") this._quota?.chargeSend();
      }

      const { promise, resolve, reject } = Promise_.withResolvers<T>();
      const pending = (entry = { id, frame, sent, echo, resolve, reject, lifecycle });
      this._enqueue(pending);

      return await promise;
    } catch (error) {
      if (error instanceof TransportError) throw error;
      if (timeout !== undefined && error === timeout.reason) {
        throw frameError(`Request timed out after ${timeoutMs} ms`, frame, method === "post", entry, { cause: error });
      }
      if (this._socket.terminationSignal.aborted && error === this._socket.terminationSignal.reason) {
        throw frameError("WebSocket connection permanently terminated", frame, method === "post", entry, {
          cause: error,
        });
      }
      if (aborted && error === abortReason) {
        throw frameError("Request aborted", frame, method === "post", entry, { cause: error });
      }
      throw frameError(`Unknown error while making a WebSocket request: ${error}`, frame, method === "post", entry, {
        cause: error,
      });
    } finally {
      if (entry) this._dequeue(entry);
      timeout?.cancel();
      if (onSignalAbort !== undefined) signal!.removeEventListener("abort", onSignalAbort);
      // O(1) — this is the detach that used to scan the shared signal's listener list.
      this._terminating.delete(abortRequest);
      if (lifecycle !== undefined) lifecycle.abort = undefined;
    }
  }

  // ===========================================================================
  // Queue
  // ===========================================================================

  /** Queues a request and indexes it by id. */
  private _enqueue(entry: PendingRequest): void {
    this._queue.add(entry);
    if (entry.echo !== undefined) {
      entry.echo.order = ++this._lastEchoOrder;
      this._echoFifo.push(entry);
      this._echoLive++;
      if (this._echoCandidates !== undefined) this._indexEcho(entry);
    }
    if (typeof entry.id === "number") {
      this._posts.set(entry.id, entry);
    } else {
      const bucket = this._byEchoId.get(entry.id);
      if (bucket) bucket.push(entry);
      else this._byEchoId.set(entry.id, [entry]);
    }
  }

  /** Removes a request from the queue and from the id indexes. Idempotent. */
  private _dequeue(entry: PendingRequest): void {
    if (!this._queue.delete(entry)) return;
    if (entry.echo !== undefined) {
      this._echoLive--;
      const fifo = this._echoFifo;
      if (fifo.length - this._echoHead > 2 * this._echoLive + 32) {
        // More settled than live entries past the head: keep only the live ones, in order.
        const queue = this._queue;
        this._echoFifo = fifo.slice(this._echoHead).filter((pending) => queue.has(pending));
        this._echoHead = 0;
      }
    }
    const candidateKey = entry.echo?.indexKey;
    if (candidateKey !== undefined) {
      const candidates = this._echoCandidates?.get(candidateKey);
      candidates?.delete(entry);
      if (candidates?.size === 0) this._echoCandidates?.delete(candidateKey);
    }
    // Post ids are handed out by `++this._lastId`, so no later entry can hold this one.
    if (typeof entry.id === "number") {
      this._posts.delete(entry.id);
    } else {
      const bucket = this._byEchoId.get(entry.id);
      if (bucket) {
        const index = bucket.indexOf(entry);
        if (index !== -1) bucket.splice(index, 1);
        if (bucket.length === 0) this._byEchoId.delete(entry.id);
      }
    }
  }

  /** The earliest-enqueued subscription entry still in flight, skipping settled ones. */
  private _oldestSubscription(): PendingRequest | undefined {
    const fifo = this._echoFifo;
    let head = this._echoHead;
    while (head < fifo.length && !this._queue.has(fifo[head]!)) head++;
    if (head === fifo.length) {
      // Everything enqueued so far has settled: start the next burst from an empty array.
      if (head > 0) {
        this._echoFifo = [];
        this._echoHead = 0;
      }
      return undefined;
    }
    this._echoHead = head;
    return fifo[head];
  }

  /** Adds one subscription to the secondary subset index. */
  private _indexEcho(entry: PendingRequest): void {
    if (entry.echo === undefined) return;
    const key = (entry.echo.indexKey ??= echoIndexKey(entry.echo.request));
    const bucket = this._echoCandidates!.get(key);
    if (bucket === undefined) this._echoCandidates!.set(key, new Set([entry]));
    else bucket.add(entry);
  }

  // ===========================================================================
  // Event handlers
  // ===========================================================================

  private _handleSubscriptionResponse(detail: SubscribeUnsubscribeResponse): void {
    const pending = this._findByEcho(detail);
    if (pending === undefined) return;
    // Dequeue at settlement rather than in the request's `finally` microtask: a frame delivered
    // in the same task (a burst of echoes) must see the next in-flight request at the queue
    // head, not this already-settled one, and an `open` flush must not resend its frame.
    this._dequeue(pending);
    pending.resolve(detail);
  }

  private _handlePostResponse(detail: PostResponse): void {
    const pending = this._posts.get(detail.id);
    if (!pending) return;

    // The response frame is a trusted contract, but a frame that breaks it must reject the
    // request with a descriptive error — never resolve `undefined` (upstream nktkas#50: an
    // `undefined` resolution surfaced as a TypeError deep in the exchange client) and never
    // throw out of this listener (the guarded dispatch would swallow the throw and the
    // request would hang until the timeout).
    const response = detail.response as { type?: unknown; payload?: unknown } | null | undefined;
    const malformed = (): WebSocketRequestError =>
      frameError(
        `Malformed post response: ${JSON.stringify(detail)}`,
        pending.frame,
        typeof pending.id === "number",
        pending,
      );

    if (typeof response !== "object" || response === null || typeof response.type !== "string") {
      pending.reject(malformed());
      return;
    }

    if (response.type === "error") {
      const message = typeof response.payload === "string" ? response.payload : malformed().message;
      pending.reject(frameError(message, pending.frame, typeof pending.id === "number", pending));
      return;
    }
    if (response.type === "info") {
      const payload = response.payload as { data?: unknown } | null | undefined;
      if (typeof payload === "object" && payload !== null && payload.data !== undefined) {
        pending.resolve(payload.data);
      } else {
        pending.reject(malformed());
      }
      return;
    }
    if (response.type === "action") {
      // The payload resolved with is itself an envelope ({status, response}): validate the
      // nested level too, so a payload without a usable inner response cannot hand
      // `undefined` to the exchange client one level deeper (same nktkas#50 class).
      const payload = response.payload as { status?: unknown; response?: unknown } | null | undefined;
      const inner = typeof payload === "object" && payload !== null ? payload.response : undefined;
      const innerUsable =
        typeof inner === "string" ||
        (typeof inner === "object" && inner !== null && typeof (inner as { type?: unknown }).type === "string");
      if (
        typeof payload === "object" &&
        payload !== null &&
        (payload.status === "ok" || payload.status === "err") &&
        innerUsable
      ) {
        pending.resolve(payload);
      } else {
        pending.reject(malformed());
      }
      return;
    }
    pending.reject(
      frameError(
        `Unknown post response type "${response.type}"`,
        pending.frame,
        typeof pending.id === "number",
        pending,
      ),
    );
  }

  private _handleErrorEvent(detail: string): void {
    // Reject by the trailing id, e.g. `too many pending post requests id=1234`.
    const idMatch = detail.match(/id=(\d+)$/);
    if (idMatch) {
      this._reject(this._posts.get(parseInt(idMatch[1], 10)), detail);
      return;
    }

    // The remaining heuristics match by the request echoed in the message body; an embedded
    // `{…}` body is valid JSON by the server contract, but a malformed one must not throw out
    // of the event listener — it simply matches nothing, like a body-less message.
    const requestMatch = detail.match(/{.*}/)?.[0];
    if (!requestMatch) return;
    let parsedRequest: Record<string, unknown>;
    try {
      parsedRequest = JSON.parse(requestMatch) as Record<string, unknown>;
    } catch {
      return;
    }

    // A `post` envelope echo carries a numeric id.
    if (typeof parsedRequest.id === "number") {
      this._reject(this._posts.get(parsedRequest.id), detail);
      return;
    }

    // A `subscribe` / `unsubscribe` envelope echo carries the subscription.
    if (typeof parsedRequest.subscription === "object" && parsedRequest.subscription !== null) {
      this._reject(this._findByEcho(parsedRequest), detail);
      return;
    }

    // These prefixes echo only the subscription payload, without an envelope.
    if (detail.startsWith("Already subscribed") || detail.startsWith("Invalid subscription")) {
      this._reject(this._findByEcho({ method: "subscribe", subscription: parsedRequest }), detail);
      return;
    }
    if (detail.startsWith("Already unsubscribed")) {
      this._reject(this._findByEcho({ method: "unsubscribe", subscription: parsedRequest }), detail);
    }
  }

  /** Rejects `pending`, when found, with the server text as the message. */
  private _reject(pending: PendingRequest | undefined, detail: string): void {
    pending?.reject(frameError(detail, pending.frame, typeof pending.id === "number", pending));
  }

  /**
   * Finds the pending request matching an echoed body.
   *
   * The server usually echoes the request verbatim, so the echo's normalized form is
   * byte-identical to the pending entry's id and a bucket lookup answers in O(1). The server
   * can also normalize the echo — fields can be added to the payload and unknown ones dropped —
   * in which case compatible secondary buckets are searched by subset. Among several subset
   * matches the most specific pending wins: when one in-flight payload is a subset of another,
   * the looser one must not swallow the echo meant for the stricter one.
   */
  private _findByEcho(echo: unknown): PendingRequest | undefined {
    // Bucket order is enqueue order and every entry in a bucket shares one normalized request,
    // hence one specificity — so the first match here is exactly what the scan below would pick
    // (a same-specificity tie goes to the earliest enqueued). The subset check is a formality:
    // an id collision implies equal normalized forms, which always subset-match.
    //
    // Fast path: a verbatim echo of a normalized request reserializes to exactly the pending
    // entry's id, so one plain stringify answers the bucket lookup and skips both `normalize`
    // and `isSubset` (two identical normalized JSON strings are guaranteed deep-equal).
    const exactBucket = this._byEchoId.get(JSON.stringify(echo));
    if (exactBucket !== undefined) {
      for (let i = 0; i < exactBucket.length; i++) {
        const pending = exactBucket[i]!;
        if (pending.echo !== undefined) return pending;
      }
    }
    // Head probe, ahead of the normalized lookup: the server answers in request order, so during
    // a (re)subscribe burst the echo almost always belongs to the OLDEST in-flight subscription.
    // When `normalizedEquals` proves the echo's normalized id equals that entry's id, the lookup
    // below would pick it too — it is the earliest subscription in flight, hence the earliest of
    // that id's bucket, and `normalizedEquals` implies the `isSubset` check. This spares the
    // normalize-and-stringify and the subset walk on every echo whose key order differs from the
    // SDK's sorted one, which is what the server's echoes (`type` first) look like. A mismatch
    // falls through unchanged.
    const head = this._oldestSubscription();
    if (head !== undefined && normalizedEquals(head.echo!.request, echo)) return head;
    const normBucket = this._byEchoId.get(requestToId(echo));
    if (normBucket !== undefined) {
      for (let i = 0; i < normBucket.length; i++) {
        const pending = normBucket[i]!;
        if (pending.echo !== undefined && isSubset(pending.echo.request, echo)) return pending;
      }
    }

    if (this._echoCandidates === undefined) {
      this._echoCandidates = new Map();
      for (const pending of this._queue) this._indexEcho(pending);
    }
    const [method, type, coin, user] = echoDiscriminators(echo);
    let best: PendingRequest | undefined;
    let bestSpecificity = -1;
    // An omitted discriminator in a pending request can match any echoed value. Probe both
    // the echoed atom and its wildcard, never excluding a possible generic subset match.
    for (const candidateType of type === undefined ? [undefined] : [type, undefined]) {
      for (const candidateCoin of coin === undefined ? [undefined] : [coin, undefined]) {
        for (const candidateUser of user === undefined ? [undefined] : [user, undefined]) {
          const bucket = this._echoCandidates.get(
            JSON.stringify([method, candidateType, candidateCoin, candidateUser]),
          );
          if (bucket === undefined) continue;
          for (const pending of bucket) {
            if (!isSubset(pending.echo!.request, echo)) continue;
            const score = pending.echo!.specificity;
            if (score > bestSpecificity || (score === bestSpecificity && pending.echo!.order < best!.echo!.order)) {
              best = pending;
              bestSpecificity = score;
            }
          }
        }
      }
    }
    return best;
  }
}

/**
 * Builds an entry's echo-matching data with `specificity` deferred: the only consumer is the
 * `_findByEcho` fallback scan, which runs solely when the server rewrote the echo, so a
 * verbatim echo never pays the leaf count. The first access computes and caches it.
 */
function echoData(request: unknown): NonNullable<PendingRequest["echo"]> {
  let cached: number | undefined;
  return {
    request,
    order: 0,
    // Accessor names bind nothing in the body scope: `specificity` here is the `_id.ts` import.
    get specificity(): number {
      return (cached ??= specificity(request));
    },
  };
}

/**
 * Builds the {@linkcode WebSocketRequestError} a settled-by-failure entry rejects with.
 *
 * The snapshot is plain data (`JSON.parse` output or a {@linkcode jsonClone} of it), and
 * `redactSignature` rewrites only values under keys named exactly `signature`/`signatures` —
 * characters `JSON.stringify` never escapes — so a frame without the substring `"signature`
 * provably carries no such key and redaction would return the snapshot by reference untouched.
 * In that case the error is built without `request` in options (redacting `undefined` is free)
 * and the snapshot is assigned directly, skipping the redaction walk — its WeakMap, WeakSet,
 * holder and stack allocations included — on exactly the frames that cannot contain a signature.
 * The result is indistinguishable from the constructor path: same message, same own `request`
 * data property, same `name`, and `cause` present in options exactly when the caller passes
 * `withCause` — the same `{ cause: error }` the hand-built options carried, even when the caught
 * value is itself `undefined`, so `"cause" in error` is unchanged on every path.
 */
function frameError(
  message: string,
  frame: string | undefined,
  post: boolean,
  entry?: PendingRequest,
  withCause?: { cause: unknown },
): WebSocketRequestError {
  const options: ErrorOptions & { request?: unknown } = withCause === undefined ? {} : { cause: withCause.cause };
  const error = new WebSocketRequestError(message, options);
  if (frame === undefined) {
    error.request = UNSERIALIZABLE_REQUEST;
    return error;
  }
  // Materialize and redact `error.request` lazily on first read: an abrupt disconnect with
  // 100 in-flight signed orders otherwise pays `JSON.parse` + recursive `redactSignature`
  // synchronously across the entire queue even when callers only retry on the error. The wire
  // frame is immutable and never stored on a public property; once materialized (or overwritten)
  // the closure drops its references and replaces the accessor with a plain own data property.
  let rawFrame: string | undefined = frame;
  let echoSub: unknown =
    !post && entry?.echo !== undefined && entry.frame === entry.id
      ? (entry.echo.request as SubscribeUnsubscribeRequest).subscription
      : undefined;
  Object.defineProperty(error, "request", {
    enumerable: true,
    configurable: true,
    get(): unknown {
      const f = rawFrame!;
      const sub = echoSub;
      rawFrame = undefined;
      echoSub = undefined;
      const snapshot = payloadSnapshot(f, post, sub);
      const value = f.includes('"signature') ? redactSignature(snapshot) : snapshot;
      Object.defineProperty(this, "request", { value, writable: true, enumerable: true, configurable: true });
      return value;
    },
    set(value: unknown): void {
      rawFrame = undefined;
      echoSub = undefined;
      Object.defineProperty(this, "request", { value, writable: true, enumerable: true, configurable: true });
    },
  });
  return error;
}

/**
 * The payload as the one wire serialization produced it, for the `request` field of dispatcher
 * errors: always a plain-data snapshot, never the live object. `post` envelopes carry it under
 * `request`, subscription envelopes under `subscription` — and a post always parses: the frame
 * is its only copy.
 *
 * A subscription entry whose frame IS its string id — the subscription-manager hint path, where
 * the frame is literally the serialization of the normalized envelope `entry.echo.request` —
 * already holds the parsed subscription (`echoSub`), so {@linkcode jsonClone} copies that subtree
 * instead of re-parsing the frame. The echo object is SHARED with the subscription manager's
 * `SubscriptionState.payload`, so the copy is mandatory (the error must never hand out the live
 * object), and it is taken only when the clone is provably identical to what
 * `JSON.parse(frame).subscription` would produce; anything else falls back to the parse.
 */
function payloadSnapshot(frame: string, post: boolean, echoSub: unknown): unknown {
  if (echoSub !== undefined) {
    const cloned = jsonClone(echoSub);
    if (cloned !== NOT_JSON) return cloned;
  }
  const parsed = JSON.parse(frame) as Record<string, unknown>;
  return post ? parsed.request : parsed.subscription;
}

/** Reads only safe pruning discriminators; non-string fields stay in a generic bucket. */
function echoDiscriminators(
  request: unknown,
): [string | undefined, string | undefined, string | undefined, string | undefined] {
  const envelope = request as { method?: unknown; subscription?: unknown } | null;
  const subscription = envelope?.subscription as Record<string, unknown> | null | undefined;
  const atom = (value: unknown): string | undefined =>
    typeof value === "string" ? (/^0x[0-9a-f]+$/i.test(value) ? value.toLowerCase() : value) : undefined;
  return [atom(envelope?.method), atom(subscription?.type), atom(subscription?.coin), atom(subscription?.user)];
}

/** The single secondary bucket occupied by a normalized pending request. */
function echoIndexKey(request: unknown): string {
  return JSON.stringify(echoDiscriminators(request));
}

/**
 * Sentinel {@linkcode jsonClone} returns for a value it cannot prove identical to its
 * `JSON.parse(JSON.stringify(...))` round-trip: the caller falls back to parsing the frame.
 */
const NOT_JSON: unique symbol = Symbol();

/**
 * Deep-copies plain JSON data into a fresh object, enumerating keys in `Object.keys` order —
 * exactly the order `JSON.parse(JSON.stringify(value))` produces for round-trippable data, so a
 * successful clone is byte-for-byte the parse of the serialization. Returns {@linkcode NOT_JSON}
 * the moment it meets anything that would not round-trip identically: non-finite numbers, `-0`,
 * `undefined` anywhere (array elements included), functions, symbols, bigints, sparse-array
 * holes, objects whose prototype is not `Object.prototype` or `null`, arrays whose prototype is
 * not `Array.prototype`, any `toJSON` key, or any own `__proto__` key.
 *
 * Measured in Bun on the typical tiny subscription payload
 * (`{"method":"subscribe","subscription":{"coin":"BTC","type":"l2Book"}}`): ~24-32 ns vs
 * ~140-152 ns for `JSON.parse(frame).subscription` — the clone walks four small nodes instead of
 * re-scanning the frame string. Cycles cannot occur: the input is `normalize()` output or
 * `JSON.parse` output, both acyclic by construction (and `normalize` itself recurses, so any
 * depth the clone meets is a depth the pipeline already survived).
 */
function jsonClone(value: unknown): unknown {
  switch (typeof value) {
    case "string":
    case "boolean":
      return value;
    case "number":
      // JSON.stringify emits non-finite numbers and -0 as `null`/`0`: not identity-preserving.
      return Number.isFinite(value) && !Object.is(value, -0) ? value : NOT_JSON;
    case "object": {
      if (value === null) return null;
      if (Array.isArray(value)) {
        if (Object.getPrototypeOf(value) !== Array.prototype) return NOT_JSON;
        const copy: unknown[] = new Array(value.length);
        for (let i = 0; i < value.length; i++) {
          // A hole serializes as `null`; an undefined element does too. Neither round-trips.
          if (!(i in value)) return NOT_JSON;
          const item = jsonClone(value[i]);
          if (item === NOT_JSON) return NOT_JSON;
          copy[i] = item;
        }
        return copy;
      }
      const proto = Object.getPrototypeOf(value);
      // A `toJSON` (own or inherited) would rewrite the serialization; with the prototype
      // restricted to Object.prototype/null, only an own one can exist.
      if ((proto !== Object.prototype && proto !== null) || "toJSON" in value) return NOT_JSON;
      const source = value as Record<string, unknown>;
      const copy: Record<string, unknown> = {};
      for (const key of Object.keys(source)) {
        // Falling back beats replaying normalize()'s defineProperty dance for the one key with
        // a setter on Object.prototype; JSON.parse handles it correctly.
        if (key === "__proto__") return NOT_JSON;
        const item = jsonClone(source[key]);
        if (item === NOT_JSON) return NOT_JSON;
        copy[key] = item;
      }
      return copy;
    }
    default:
      // undefined, function, symbol, bigint: none survive a JSON round-trip as themselves.
      return NOT_JSON;
  }
}
