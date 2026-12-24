/** Weak registry of SDK-owned immutable L1 action payloads for serialization reuse. @module */

/** Cached serialized bytes and optional Keccak checkpoint for an immutable L1 action payload. */
export interface L1ActionCacheEntry {
  bytes?: Uint8Array;
  hashTail?: (tail: Uint8Array) => Uint8Array;
}

/** Weak ownership keeps both the payload and its encoded bytes collectable. */
export const immutableL1Actions: WeakMap<object, L1ActionCacheEntry> = new WeakMap();

/**
 * Register only a recursively copied/frozen plain payload owned by an SDK builder.
 * A shallow Object.freeze on a caller's object does not establish this invariant.
 * No serialization is paid until the action is actually signed.
 */
export function registerImmutableL1Action(action: Readonly<Record<string, unknown>>): void {
  immutableL1Actions.set(action, {});
}
