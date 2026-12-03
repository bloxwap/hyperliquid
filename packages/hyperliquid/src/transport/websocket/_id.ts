/**
 * Identity-formation utilities for WebSocket request matching.
 * @module
 */

/** Matches a `0x`-prefixed hex string. */
const HEX_REGEX = /^0x[0-9a-f]+$/i;
/** Matches any uppercase ASCII letter; lets hex normalization skip `toLowerCase()` when already lowercase. */
const HAS_UPPERCASE = /[A-Z]/;

/** True when `str` is a `0x`-prefixed hex string. */
function isHexString(str: string): boolean {
  if (str.length <= 2 || str.charCodeAt(0) !== 48 /* "0" */) return false;
  const second = str.charCodeAt(1);
  // 120 = 'x', 88 = 'X'
  return (second === 120 || second === 88) && HEX_REGEX.test(str);
}

/**
 * Builds a stable string identifier from an arbitrary value: payloads with
 * the same logical content produce the same id.
 *
 * Sorts object keys recursively and lowercases hex addresses.
 *
 * @example
 * ```ts ignore
 * requestToId({ user: "0xAbC123", type: "userFills" });
 * // => '{"type":"userFills","user":"0xabc123"}'
 * ```
 */
export function requestToId(value: unknown): string {
  return JSON.stringify(normalize(value));
}

/**
 * Counts the leaf values in `value`; a higher count means a more specific payload.
 *
 * @example
 * ```ts ignore
 * specificity({ type: "candle", coin: "ETH", interval: "1m" });
 * // => 3
 * ```
 */
export function specificity(value: unknown): number {
  if (typeof value !== "object" || value === null) return 1;
  if (Array.isArray(value)) {
    let sum = 0;
    for (let i = 0; i < value.length; i++) sum += specificity(value[i]);
    return sum;
  }
  let sum = 0;
  for (const key in value) {
    if (Object.hasOwn(value, key)) sum += specificity((value as Record<string, unknown>)[key]);
  }
  return sum;
}

/**
 * Returns true if every field of `subset` is present in `superset` with an equal value.
 *
 * @example
 * ```ts ignore
 * isSubset({ coin: "BTC" }, { coin: "BTC", nSigFigs: null }); // => true
 * isSubset({ coin: "BTC", nSigFigs: 5 }, { coin: "BTC" }); // => false
 * ```
 */
export function isSubset(subset: unknown, superset: unknown): boolean {
  // Strings: compare hex addresses case-insensitively, others strictly
  if (typeof subset === "string" && typeof superset === "string") {
    if (subset === superset) return true;
    return isHexString(subset) && isHexString(superset) && subset.toLowerCase() === superset.toLowerCase();
  }

  // Primitives or type mismatch
  if (typeof subset !== "object" || typeof superset !== "object" || subset === null || superset === null) {
    return subset === superset;
  }

  // Arrays: must match element by element
  if (Array.isArray(subset)) {
    if (!Array.isArray(superset) || subset.length !== superset.length) return false;
    for (let i = 0; i < subset.length; i++) {
      if (!isSubset(subset[i], superset[i])) return false;
    }
    return true;
  }

  // Objects: all keys in subset must exist in superset with matching values
  const sub = subset as Record<string, unknown>;
  const sup = superset as Record<string, unknown>;
  for (const key in sub) {
    if (!Object.hasOwn(sub, key)) continue;
    if (!(key in sup) || !isSubset(sub[key], sup[key])) return false;
  }
  return true;
}

/** Recursively sorts object keys and lowercases hex strings. */
export function normalize(value: unknown): unknown {
  if (typeof value === "string") {
    return isHexString(value) && HAS_UPPERCASE.test(value) ? value.toLowerCase() : value;
  }
  if (Array.isArray(value)) {
    const len = value.length;
    const out = new Array<unknown>(len);
    for (let i = 0; i < len; i++) out[i] = normalize(value[i]);
    return out;
  }
  if (typeof value === "object" && value !== null) {
    const keys = Object.keys(value);
    const len = keys.length;
    if (len === 2) {
      if (keys[0]! > keys[1]!) {
        const tmp = keys[0]!;
        keys[0] = keys[1]!;
        keys[1] = tmp;
      }
    } else if (len === 3) {
      let a = keys[0]!;
      let b = keys[1]!;
      let c = keys[2]!;
      if (a > b) {
        const t = a;
        a = b;
        b = t;
      }
      if (b > c) {
        const t = b;
        b = c;
        c = t;
        if (a > b) {
          const t2 = a;
          a = b;
          b = t2;
        }
      }
      keys[0] = a;
      keys[1] = b;
      keys[2] = c;
    } else if (len > 3) {
      keys.sort();
    }
    const obj = value as Record<string, unknown>;
    const result: Record<string, unknown> = {};
    for (let i = 0; i < len; i++) {
      const key = keys[i]!;
      const item = normalize(obj[key]);
      // Drop `undefined`-valued keys, matching what `JSON.stringify` does to this object on its
      // way to the wire. Keeping them would leave the id and the echo carrying a field the server
      // never receives and so can never echo back — and `isSubset` requires every key of the
      // pending request to be present in the response, so such a subscription could never be
      // matched to its own confirmation. A payload built as `{ dex: params.dex || undefined }`
      // is the shape that hits this.
      if (item === undefined) continue;
      // `__proto__` is the one key with a setter on `Object.prototype`: plain assignment would
      // invoke it and silently drop an own `__proto__` key a `JSON.parse`d payload can carry,
      // collapsing two logically distinct payloads onto the same id. Define it as a data
      // property instead; every other key shadows its prototype member on assignment.
      if (key === "__proto__") {
        Object.defineProperty(result, key, { value: item, writable: true, enumerable: true, configurable: true });
      } else {
        result[key] = item;
      }
    }
    return result;
  }
  return value;
}
