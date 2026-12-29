/**
 * Typed event target for Hyperliquid WebSocket messages.
 *
 * The frame types below are a trusted contract with the server: handlers
 * consume them without re-validating the shape.
 *
 * @module
 */

import { type ChannelRoute, getChannelRoute, KEY_SEPARATOR } from "./_routing.ts";

/**
 * Confirmation frame of a `subscribe` / `unsubscribe` request.
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions
 */
export interface SubscribeUnsubscribeResponse {
  method: "subscribe" | "unsubscribe";
  /** Subscription payload echoed by the server: normalized, possibly with server-added fields. */
  subscription: unknown;
}

/**
 * Response frame of a `post` request.
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/post-requests
 */
export interface PostResponse {
  id: number;
  response:
    | {
        type: "info";
        payload: { type: string; data: unknown };
      }
    | {
        type: "action";
        payload: {
          status: "ok" | "err";
          response: { type: string; data?: unknown } | string;
        };
      }
    | {
        type: "error";
        /** Error message, e.g. "Cannot track more than 15 total users." */
        payload: string;
      };
}

/**
 * Block summary pushed by the explorer RPC.
 */
interface BlockDetails {
  blockTime: number;
  hash: string;
  height: number;
  numTxs: number;
  proposer: string;
}

/**
 * Transaction details pushed by the explorer RPC.
 */
interface TxDetails {
  action: {
    type: string;
    [key: string]: unknown;
  };
  block: number;
  error: string | null;
  hash: string;
  time: number;
  user: string;
}

/** Base system events and dynamic channel events for the Hyperliquid WebSocket API. */
interface HyperliquidEventMap {
  subscriptionResponse: CustomEvent<SubscribeUnsubscribeResponse>;
  post: CustomEvent<PostResponse>;
  /** Error text; any embedded `{…}` body is valid JSON. */
  error: CustomEvent<string>;
  pong: CustomEvent<undefined>;
  explorerBlock_: CustomEvent<BlockDetails[]>;
  explorerTxs_: CustomEvent<TxDetails[]>;
  [key: string]: CustomEvent<any>;
}

/** The compact-JSON prefix of a `{ channel, ... }` envelope, as the server writes it. */
const CHANNEL_PREFIX = '{"channel":"';

/** Matches the `{ channel, data? }` envelope; `pong` is the only frame without `data`. */
function isHyperliquidEvent(msg: unknown): msg is { channel: string; data?: unknown } {
  return typeof msg === "object" && msg !== null && "channel" in msg && typeof msg.channel === "string";
}

// The explorer RPC pushes raw arrays without a { channel, data } envelope:
// detect them by shape and route them to synthetic "_"-suffixed channels.
function isExplorerBlockEvent(msg: unknown): msg is BlockDetails[] {
  return (
    Array.isArray(msg) &&
    msg.length > 0 &&
    typeof msg[0] === "object" &&
    msg[0] !== null &&
    "blockTime" in msg[0] &&
    "hash" in msg[0] &&
    "height" in msg[0] &&
    "numTxs" in msg[0] &&
    "proposer" in msg[0]
  );
}

function isExplorerTxsEvent(msg: unknown): msg is TxDetails[] {
  return (
    Array.isArray(msg) &&
    msg.length > 0 &&
    typeof msg[0] === "object" &&
    msg[0] !== null &&
    "action" in msg[0] &&
    "block" in msg[0] &&
    "error" in msg[0] &&
    "hash" in msg[0] &&
    "time" in msg[0] &&
    "user" in msg[0]
  );
}

/**
 * Listens for WebSocket messages and re-dispatches them as typed Hyperliquid events.
 *
 * Only `removeEventListener` is typed here; `addEventListener` carries its typed overload on the
 * class itself, because it needs a body (see {@linkcode HyperliquidEventTarget.addEventListener})
 * and a member cannot be declared on both the class and its merged interface.
 *
 * @example
 * ```ts ignore
 * const hlEvents = new HyperliquidEventTarget(socket);
 * hlEvents.addEventListener("l2Book", (event) => {
 *   event.detail; // data of every '{"channel":"l2Book","data":{...}}' frame
 * });
 * ```
 */
export interface HyperliquidEventTarget {
  removeEventListener<K extends keyof HyperliquidEventMap>(
    type: K,
    listener: ((event: HyperliquidEventMap[K]) => void) | EventListenerObject | null,
    options?: boolean | EventListenerOptions,
  ): void;
}

/**
 * Lightweight event shell handed to listeners. Only `type` and `detail` are populated — every
 * Hyperliquid consumer in this package (and every public subscription listener) reads those two
 * fields and nothing else. Reusing one shell per target avoids a `CustomEvent` allocation on every
 * frame; listeners must not retain the object across turns (treat it as valid only during the call).
 */
interface EventShell {
  type: string;
  detail: unknown;
}

/**
 * Listeners registered for one event type: the listener itself while there is exactly one, a
 * copy-on-write array once there are more.
 */
type Listeners = EventListenerOrEventListenerObject | EventListenerOrEventListenerObject[];

/** Stored registration slot for a concrete event type (preserves `event.type` without re-concatenating). */
interface EventSlot {
  readonly type: string;
  listeners: Listeners | undefined;
}

/** Per-channel dispatch table avoiding string concatenation and intern-cache lookups on every frame. */
interface ChannelDispatch {
  readonly route: ChannelRoute | undefined;
  bare: EventSlot | undefined;
  primary: Map<string, EventSlot> | undefined;
  compound: Map<string, Map<string, EventSlot>> | undefined;
}

/**
 * Re-dispatches every frame as a typed event.
 *
 * On the channels `_routing.ts` can key, the frame goes out on its routed type so a subscription
 * only runs for the frames it asked for; it additionally goes out on the bare channel whenever
 * something is listening there, which keeps broadcast semantics for unroutable frames, unrouted
 * channels and unkeyed subscriptions.
 *
 * Dispatch is implemented with a direct per-channel table rather than `EventTarget.dispatchEvent`:
 * a `CustomEvent` per frame and string-interned key composition were the dominant costs of
 * multi-subscription fan-out after routing already cut invocations to one. Listeners still receive
 * an object with `type` and `detail` (the only fields they read); throws are swallowed per listener
 * so one bad callback cannot starve the rest or kill the process (Bun/Node raise uncaught listener
 * errors, unlike the DOM).
 */
export class HyperliquidEventTarget {
  /**
   * Package-internal activity hook, called on every inbound frame before channel filtering or
   * JSON parsing so the keep-alive watchdog can skip pings on active sockets without attaching
   * a public `"message"` listener (which would force `MessageEvent` allocations on the hot path).
   */
  _onActivity: (() => void) | undefined = undefined;

  /** Direct per-channel dispatch table: channel name -> bare, primary, and compound listener slots. */
  private readonly _channels: Map<string, ChannelDispatch> = new Map();

  /**
   * Lazily allocated map of `{ once: true }` wrappers (`type -> originalListener -> wrapper`),
   * so `removeEventListener(type, originalListener)` can cancel an unfired once-listener and
   * duplicate registrations with the same original listener are suppressed per `EventTarget`.
   */
  private _onceWrappers: Map<string, Map<EventListenerOrEventListenerObject, EventListener>> | undefined;

  /**
   * Single recycled event shell. Filled in immediately before each listener call and valid only for
   * the duration of that call — see {@linkcode EventShell}. Re-entrant `_emit` allocates a fresh
   * shell while `_shellBusy` is true so nested dispatch cannot clobber the outer event.
   */
  private readonly _shell: EventShell = { type: "", detail: undefined };
  private _shellBusy = false;

  /**
   * Bumped by every registration change. `_emitSlot` snapshots it and re-checks liveness only when
   * it moves, so the common dispatch (nobody subscribes or unsubscribes from inside a callback)
   * pays one integer compare per listener instead of a lookup.
   */
  private _generation = 0;

  /**
   * 64-slot direct-mapped cache of `"<channel>\""` suffixes (starting right after `{"channel":"`)
   * for channels currently in {@linkcode _channels}. Cleared whenever a channel leaves `_channels`,
   * so a cache hit proves the channel is listened without slicing or hashing — even under
   * interleaved multi-channel firehoses where a single-slot cache misses every frame.
   */
  private readonly _listenedPrefixes: (string | undefined)[] = new Array(64);

  addEventListener<K extends keyof HyperliquidEventMap>(
    type: K,
    listener: ((event: HyperliquidEventMap[K]) => void) | EventListenerObject | null,
    options?: boolean | AddEventListenerOptions,
  ): void;
  /** Registers `listener` in the direct per-channel dispatch table. */
  addEventListener(
    type: string,
    listener: EventListenerOrEventListenerObject | null,
    options?: boolean | AddEventListenerOptions,
  ): void {
    if (listener === null) return;
    // Per the DOM's "add an event listener": an already-aborted signal makes the whole call a
    // no-op — it must neither register nor disturb an existing registration of `listener`.
    const signal = typeof options === "object" && options !== null ? options.signal : undefined;
    if (signal?.aborted) return;

    const existingOnce = this._onceWrappers?.get(type)?.get(listener);
    if (existingOnce !== undefined) return; // already registered as a once-listener

    // `once` is rare on this path (the package never uses it for Hyperliquid frames) but the
    // EventTarget contract still requires it: wrap so the first firing removes the wrapper, and
    // track it so `removeEventListener(type, listener)` detaches it before firing.
    let registered: EventListenerOrEventListenerObject = listener;
    if (typeof options === "object" && options !== null && options.once === true) {
      if (this._hasRegistered(type, listener)) return; // already registered directly
      const onceWrapper: EventListener = (event: Event): void => {
        const byType = this._onceWrappers?.get(type);
        if (byType !== undefined) {
          byType.delete(listener);
          if (byType.size === 0) this._onceWrappers!.delete(type);
        }
        this._removeRegistered(type, onceWrapper);
        if (typeof listener === "function") listener.call(this, event);
        else listener.handleEvent(event);
      };
      this._onceWrappers ??= new Map();
      let byType = this._onceWrappers.get(type);
      if (byType === undefined) {
        byType = new Map();
        this._onceWrappers.set(type, byType);
      }
      byType.set(listener, onceWrapper);
      registered = onceWrapper;
    }

    this._addRegistered(type, registered);

    // AbortSignal (when provided) detaches the same way EventTarget would.
    if (signal !== undefined) {
      signal.addEventListener("abort", () => this.removeEventListener(type, listener), { once: true });
    }
  }

  /** Returns the existing slot for `type`, or `undefined` if none is registered. */
  private _getSlot(type: string): EventSlot | undefined {
    const sep1 = type.indexOf(KEY_SEPARATOR);
    if (sep1 === -1) return this._channels.get(type)?.bare;
    const channel = type.slice(0, sep1);
    const dispatch = this._channels.get(channel);
    if (dispatch === undefined) return undefined;
    if (dispatch.route?.secondaryEvent !== undefined) {
      const sep2 = type.indexOf(KEY_SEPARATOR, sep1 + 1);
      if (sep2 !== -1) {
        return dispatch.compound?.get(type.slice(sep1 + 1, sep2))?.get(type.slice(sep2 + 1));
      }
    }
    return dispatch.primary?.get(type.slice(sep1 + 1));
  }

  /** Whether `listener` is currently registered in the slot for `type`. */
  private _hasRegistered(type: string, listener: EventListenerOrEventListenerObject): boolean {
    const entry = this._getSlot(type)?.listeners;
    if (entry === undefined) return false;
    return Array.isArray(entry) ? entry.indexOf(listener) !== -1 : entry === listener;
  }

  /**
   * Registers `listener` for `type`, ignoring an exact duplicate the way `EventTarget` does.
   * Writes a fresh array rather than mutating in place so an in-flight `_emitSlot` keeps walking
   * the registration list it started with.
   */
  private _addRegistered(type: string, listener: EventListenerOrEventListenerObject): void {
    const sep1 = type.indexOf(KEY_SEPARATOR);
    const channel = sep1 === -1 ? type : type.slice(0, sep1);
    let dispatch = this._channels.get(channel);
    if (dispatch === undefined) {
      dispatch = { route: getChannelRoute(channel), bare: undefined, primary: undefined, compound: undefined };
      this._channels.set(channel, dispatch);
    }

    let slot: EventSlot | undefined;
    if (sep1 === -1) {
      slot = dispatch.bare;
      if (slot === undefined) {
        dispatch.bare = { type, listeners: listener };
        this._generation++;
        return;
      }
    } else if (dispatch.route?.secondaryEvent !== undefined) {
      const sep2 = type.indexOf(KEY_SEPARATOR, sep1 + 1);
      if (sep2 !== -1) {
        const primaryKey = type.slice(sep1 + 1, sep2);
        const secondaryKey = type.slice(sep2 + 1);
        dispatch.compound ??= new Map();
        let bySecondary = dispatch.compound.get(primaryKey);
        if (bySecondary === undefined) {
          bySecondary = new Map();
          dispatch.compound.set(primaryKey, bySecondary);
        }
        slot = bySecondary.get(secondaryKey);
        if (slot === undefined) {
          bySecondary.set(secondaryKey, { type, listeners: listener });
          this._generation++;
          return;
        }
      } else {
        const primaryKey = type.slice(sep1 + 1);
        dispatch.primary ??= new Map();
        slot = dispatch.primary.get(primaryKey);
        if (slot === undefined) {
          dispatch.primary.set(primaryKey, { type, listeners: listener });
          this._generation++;
          return;
        }
      }
    } else {
      const primaryKey = type.slice(sep1 + 1);
      dispatch.primary ??= new Map();
      slot = dispatch.primary.get(primaryKey);
      if (slot === undefined) {
        dispatch.primary.set(primaryKey, { type, listeners: listener });
        this._generation++;
        return;
      }
    }

    const entry = slot.listeners;
    if (entry === undefined) {
      slot.listeners = listener;
      this._generation++;
      return;
    }
    if (!Array.isArray(entry)) {
      if (entry === listener) return; // duplicate registration is a no-op
      slot.listeners = [entry, listener];
      this._generation++;
      return;
    }
    if (entry.indexOf(listener) !== -1) return;
    slot.listeners = [...entry, listener];
    this._generation++;
  }

  /** Removes a previously registered listener by identity (including `{ once: true }` listeners). */
  removeEventListener(
    type: string,
    listener: EventListenerOrEventListenerObject | null,
    _options?: boolean | EventListenerOptions,
  ): void {
    if (listener === null) return;
    const byType = this._onceWrappers?.get(type);
    if (byType !== undefined) {
      const wrapper = byType.get(listener);
      if (wrapper !== undefined) {
        byType.delete(listener);
        if (byType.size === 0) this._onceWrappers!.delete(type);
        this._removeRegistered(type, wrapper);
        return;
      }
    }
    this._removeRegistered(type, listener);
  }

  /** Removes `listener` from its dispatch slot and cleans up empty maps. */
  private _removeRegistered(type: string, listener: EventListenerOrEventListenerObject): void {
    const sep1 = type.indexOf(KEY_SEPARATOR);
    const channel = sep1 === -1 ? type : type.slice(0, sep1);
    const dispatch = this._channels.get(channel);
    if (dispatch === undefined) return;

    let slot: EventSlot | undefined;
    let primaryKey: string | undefined;
    let secondaryKey: string | undefined;
    if (sep1 === -1) {
      slot = dispatch.bare;
    } else if (dispatch.route?.secondaryEvent !== undefined) {
      const sep2 = type.indexOf(KEY_SEPARATOR, sep1 + 1);
      if (sep2 !== -1) {
        primaryKey = type.slice(sep1 + 1, sep2);
        secondaryKey = type.slice(sep2 + 1);
        slot = dispatch.compound?.get(primaryKey)?.get(secondaryKey);
      } else {
        primaryKey = type.slice(sep1 + 1);
        slot = dispatch.primary?.get(primaryKey);
      }
    } else {
      primaryKey = type.slice(sep1 + 1);
      slot = dispatch.primary?.get(primaryKey);
    }
    if (slot === undefined || slot.listeners === undefined) return;

    const entry = slot.listeners;
    if (!Array.isArray(entry)) {
      if (entry !== listener) return;
      slot.listeners = undefined;
      if (sep1 === -1) {
        dispatch.bare = undefined;
      } else if (secondaryKey !== undefined) {
        const bySecondary = dispatch.compound!.get(primaryKey!)!;
        bySecondary.delete(secondaryKey);
        if (bySecondary.size === 0) {
          dispatch.compound!.delete(primaryKey!);
          if (dispatch.compound!.size === 0) dispatch.compound = undefined;
        }
      } else {
        dispatch.primary!.delete(primaryKey!);
        if (dispatch.primary!.size === 0) dispatch.primary = undefined;
      }
      if (dispatch.bare === undefined && dispatch.primary === undefined && dispatch.compound === undefined) {
        this._channels.delete(channel);
        this._listenedPrefixes.fill(undefined);
      }
      this._generation++;
      return;
    }

    const i = entry.indexOf(listener);
    if (i === -1) return;
    // Copy-on-write: an `_emitSlot` walking the old array must not see it shrink mid-dispatch.
    if (entry.length === 2) slot.listeners = entry[i === 0 ? 1 : 0]!;
    else slot.listeners = [...entry.slice(0, i), ...entry.slice(i + 1)];
    this._generation++;
  }

  /**
   * Invokes every listener registered in `slot` with a recycled shell carrying `detail`.
   * Re-entrant dispatches allocate a fresh shell so nested frames cannot clobber the outer event.
   */
  private _emitSlot(slot: EventSlot, detail: unknown): void {
    const entry = slot.listeners;
    if (entry === undefined) return;

    const reused = !this._shellBusy;
    let shell: EventShell;
    if (reused) {
      this._shellBusy = true;
      shell = this._shell;
      shell.type = slot.type;
      shell.detail = detail;
    } else {
      shell = { type: slot.type, detail };
    }
    // Cast: listeners are typed as CustomEvent handlers but only ever read `type`/`detail`.
    const event = shell as unknown as Event;

    try {
      if (typeof entry === "function") {
        try {
          entry.call(this, event);
        } catch {
          // Swallowed: one bad listener (or one bad frame) must not abort the dispatch.
        }
        return;
      }
      if (!Array.isArray(entry)) {
        try {
          entry.handleEvent(event);
        } catch {
          // Swallowed: see above.
        }
        return;
      }

      const generation = this._generation;
      for (let i = 0; i < entry.length; i++) {
        const listener = entry[i]!;
        // An earlier callback in this same dispatch may have unsubscribed this one; `EventTarget`
        // would not deliver to it. The generation check keeps the common case (no registration
        // change mid-dispatch) at one integer compare.
        if (this._generation !== generation) {
          const current = slot.listeners;
          if (current === undefined) continue;
          if (Array.isArray(current) ? current.indexOf(listener) === -1 : current !== listener) continue;
        }
        try {
          if (typeof listener === "function") listener.call(this, event);
          else listener.handleEvent(event);
        } catch {
          // Swallowed: one bad listener must not starve the remaining ones.
        }
      }
    } finally {
      if (reused) {
        shell.detail = undefined;
        this._shellBusy = false;
      }
    }
  }

  constructor(socket: WebSocket) {
    const internal = socket as { _onFrame?: ((data: unknown) => void) | undefined };
    if ("_onFrame" in internal) {
      // `ReconnectingWebSocket` exposes a direct frame hook: taking it skips a `MessageEvent`
      // allocation and an `EventTarget.dispatchEvent` per frame, on the hottest path in the SDK.
      internal._onFrame = (data: unknown): void => this._handleFrame(data);
    } else {
      // Any other `WebSocket` (including test doubles) still works through the standard event.
      socket.addEventListener("message", (event) => this._handleFrame(event.data));
    }
  }

  /**
   * True only when `text` is provably a `{ channel, ... }` envelope whose channel has no listener,
   * i.e. when parsing it could only end in the early return of {@linkcode _handleFrame}.
   *
   * The server writes compact JSON with `channel` as the first key, so the channel is read straight
   * off a `{"channel":"` prefix. Anything that prefix read could get wrong falls back to the full
   * parse instead:
   * - no exact prefix (whitespace, another first key, an explorer array): not peeked at all;
   * - a backslash inside the peeked value: escapes would make the raw text differ from the string;
   * - a later `"channel"` key, or any `\u` escape (which could spell one): a duplicate key would
   *   override the first in `JSON.parse`.
   *
   * A peeked channel WITH a listener costs only the prefix check, a short slice and one lookup —
   * the scans for later keys run only on the skip path. Malformed text after the prefix is
   * dropped either way: the parse would throw and the frame would be ignored too.
   */
  private _isUnlistenedChannelFrame(text: string): boolean {
    if (text.length < CHANNEL_PREFIX.length + 2 || !text.startsWith(CHANNEL_PREFIX)) return false;
    // Direct-mapped lookup by the first two characters after `{"channel":"` avoids slicing and
    // hashing on every listened frame, including interleaved multi-channel traffic.
    const slot = (text.charCodeAt(CHANNEL_PREFIX.length) * 13 + text.charCodeAt(CHANNEL_PREFIX.length + 1)) & 63;
    const cached = this._listenedPrefixes[slot];
    if (cached !== undefined && text.startsWith(cached, CHANNEL_PREFIX.length)) return false;

    const end = text.indexOf('"', CHANNEL_PREFIX.length);
    if (end === -1) return false;
    const channel = text.slice(CHANNEL_PREFIX.length, end);
    if (channel.includes("\\")) return false;
    if (this._channels.has(channel)) {
      // Through the closing quote, so `l2Book` never matches a frame on `l2BookX`.
      this._listenedPrefixes[slot] = text.slice(CHANNEL_PREFIX.length, end + 1);
      return false;
    }
    return text.indexOf('"channel"', end) === -1 && text.indexOf("\\u", end) === -1;
  }

  /** Parses one raw inbound frame and dispatches it to the listeners that asked for it. */
  private _handleFrame(data: unknown): void {
    this._onActivity?.();
    // A frame on a channel nobody listens to — the SDK's own consumers (`subscriptionResponse`,
    // `post`, `error`, `pong`) included, since they register here like any listener — would be
    // parsed only to be dropped below. Skip the parse when the channel can be read off the raw
    // text unambiguously (see `_isUnlistenedChannelFrame`).
    if (typeof data === "string" && this._isUnlistenedChannelFrame(data)) return;

    let msg: unknown;
    try {
      msg = JSON.parse(data as string);
    } catch {
      return; // Ignore non-JSON frames
    }

    if (isHyperliquidEvent(msg)) {
      const channel = msg.channel;
      const dispatch = this._channels.get(channel);
      if (dispatch === undefined) return;
      const payload = msg.data;
      const route = dispatch.route;
      if (route !== undefined) {
        const generation = this._generation;
        const key = route.fromEvent(payload);
        if (key !== undefined) {
          if (route.secondaryEvent !== undefined) {
            // Read both discriminators before any user callback can mutate the shared payload.
            const secondary = route.secondaryEvent(payload);
            if (secondary !== undefined && dispatch.compound !== undefined) {
              const compoundSlot = dispatch.compound.get(key)?.get(secondary);
              if (compoundSlot !== undefined) this._emitSlot(compoundSlot, payload);
            }
            if (dispatch.primary !== undefined) {
              const primarySlot = dispatch.primary.get(key);
              if (primarySlot !== undefined) this._emitSlot(primarySlot, payload);
            }
          } else if (dispatch.primary !== undefined) {
            const primarySlot = dispatch.primary.get(key);
            if (primarySlot !== undefined) this._emitSlot(primarySlot, payload);
          }
        }
        // Keep existing behavior if a routed callback registered/removed a bare-channel listener mid-frame.
        const bare = (this._generation === generation ? dispatch : this._channels.get(channel))?.bare;
        if (bare !== undefined) this._emitSlot(bare, payload);
        return;
      }
      const bare = dispatch.bare;
      if (bare !== undefined) this._emitSlot(bare, payload);
    } else if (isExplorerBlockEvent(msg)) {
      const bare = this._channels.get("explorerBlock_")?.bare;
      if (bare !== undefined) this._emitSlot(bare, msg);
    } else if (isExplorerTxsEvent(msg)) {
      const bare = this._channels.get("explorerTxs_")?.bare;
      if (bare !== undefined) this._emitSlot(bare, msg);
    }
  }
}
