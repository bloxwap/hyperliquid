/**
 * Characterization tests for the identity-formation utilities used to match
 * WebSocket requests with their server echoes.
 * @module
 */

import { describe, test } from "bun:test";
import { assert, assertEquals, assertFalse } from "@jsr/std__assert";
import {
  isSubset,
  normalize,
  normalizedEquals,
  requestToId,
  specificity,
} from "../../../src/transport/websocket/_id.ts";

describe("requestToId", () => {
  test("sorts object keys recursively", () => {
    assertEquals(requestToId({ b: 1, a: { d: 2, c: 3 } }), requestToId({ a: { c: 3, d: 2 }, b: 1 }));
  });

  test("lowercases hex strings, including nested ones", () => {
    assertEquals(requestToId({ user: "0xABCDEF", list: ["0x0A"] }), requestToId({ user: "0xabcdef", list: ["0x0a"] }));
  });

  test("treats non-hex strings as case-sensitive", () => {
    assert(requestToId({ coin: "ETH" }) !== requestToId({ coin: "eth" }));
  });

  test("keeps array order significant", () => {
    assert(requestToId([1, 2]) !== requestToId([2, 1]));
  });

  test("drops undefined-valued keys, matching what reaches the wire", () => {
    // `JSON.stringify` omits an `undefined` value, so a payload built as
    // `{ dex: params.dex || undefined }` goes out as `{"type":"allMids"}`. Keeping the key in the
    // normalized form left the pending request demanding a field the server can never echo back,
    // and `isSubset` then refused to match the subscription to its own confirmation — `allMids()`
    // never resolved. The normalized form has to describe what was actually sent.
    assertEquals(requestToId({ type: "allMids", dex: undefined }), requestToId({ type: "allMids" }));
    assertEquals(requestToId({ type: "allMids", dex: undefined }), '{"type":"allMids"}');
    assert(isSubset(normalize({ type: "allMids", dex: undefined }), { type: "allMids" }));
  });

  test("keeps an own __proto__ key from a parsed payload", () => {
    const payload = JSON.parse('{"type":"l2Book","__proto__":{"coin":"BTC"}}') as Record<string, unknown>;
    assertEquals(requestToId(payload), '{"__proto__":{"coin":"BTC"},"type":"l2Book"}');
  });

  test("payloads differing only in __proto__ get different ids", () => {
    const withProto = JSON.parse('{"a":1,"__proto__":2}');
    const withoutProto = JSON.parse('{"a":1}');
    assert(requestToId(withProto) !== requestToId(withoutProto));
  });

  test("normalizing a __proto__ payload does not pollute plain objects", () => {
    requestToId(JSON.parse('{"__proto__":{"polluted":true}}'));
    assertFalse("polluted" in {});
  });
});

describe("normalize", () => {
  test("keeps an own __proto__ key as an own key", () => {
    const payload = JSON.parse('{"b":1,"__proto__":{"x":2},"a":3}') as Record<string, unknown>;
    const normalized = normalize(payload) as Record<string, unknown>;

    assertEquals(Object.keys(normalized), ["__proto__", "a", "b"]);
    const protoEntry = Object.getOwnPropertyDescriptor(normalized, "__proto__");
    assertEquals(protoEntry?.enumerable, true);
    assertEquals(((protoEntry?.value ?? {}) as Record<string, unknown>).x, 2);
  });

  test("output for ordinary inputs is byte-identical to a plain-object build", () => {
    const input = { z: { b: 1, a: [2, { d: 4, c: 3 }] }, a: "0xABC" };
    assertEquals(JSON.stringify(normalize(input)), '{"a":"0xabc","z":{"a":[2,{"c":3,"d":4}],"b":1}}');
  });
});

describe("normalizedEquals", () => {
  /** The property it must uphold: never `true` unless the ids agree. */
  function check(request: unknown, echo: unknown): boolean {
    const normalized = normalize(request);
    const equal = normalizedEquals(normalized, echo);
    if (equal) {
      assertEquals(requestToId(echo), JSON.stringify(normalized), JSON.stringify(echo));
      assert(isSubset(normalized, echo));
    }
    return equal;
  }

  test("agrees with requestToId on reordered keys and hex casing", () => {
    assert(check({ coin: "BTC", type: "l2Book" }, { type: "l2Book", coin: "BTC" }));
    assert(check({ type: "userFills", user: "0xabcdef" }, { user: "0xABCDEF", type: "userFills" }));
    assert(check({ a: [1, "0xAB", { z: null, y: true }] }, { a: [1, "0xab", { y: true, z: null }] }));
    assert(check({ n: -0 }, { n: 0 }));
    assert(check(JSON.parse('{"__proto__":{"x":1}}'), JSON.parse('{"__proto__":{"x":1}}')));
  });

  test("refuses anything whose id differs", () => {
    assertFalse(check({ coin: "BTC" }, { coin: "BTC", nSigFigs: null })); // extra key
    assertFalse(check({ coin: "BTC", nSigFigs: 5 }, { coin: "BTC" })); // missing key
    assertFalse(check({ coin: "BTC" }, { coin: "btc" })); // non-hex case is significant
    assertFalse(check({ n: 1 }, { n: "1" }));
    assertFalse(check({ a: [1, 2] }, { a: [1, 2, 3] }));
    assertFalse(check({ a: [1] }, { a: { 0: 1 } }));
    assertFalse(check({ a: {} }, { a: [] }));
    assertFalse(check({ a: null }, { a: {} }));
    const hidden = { coin: "BTC" };
    Object.defineProperty(hidden, "type", { value: "l2Book", enumerable: false });
    assertFalse(check({ coin: "BTC", type: "l2Book" }, hidden)); // not part of the echo's id
  });

  test("is conservative where serialization would coincide", () => {
    // Both serialize as `null` in an id, but the structural walk does not reason about it.
    assertFalse(normalizedEquals({ n: Number.NaN }, { n: null }));
    assertFalse(normalizedEquals([undefined], [null]));
    assertFalse(normalizedEquals({ d: {} }, { d: new Date(0) }));
  });
});

describe("isSubset", () => {
  test("accepts extra fields in the superset", () => {
    assert(isSubset({ a: 1 }, { a: 1, b: 2 }));
  });

  test("rejects missing or different values", () => {
    assertFalse(isSubset({ a: 1 }, { b: 2 }));
    assertFalse(isSubset({ a: 1 }, { a: 2 }));
  });

  test("compares hex strings case-insensitively", () => {
    assert(isSubset({ user: "0xAB" }, { user: "0xab" }));
  });

  test("requires equal array lengths with per-element subsets", () => {
    assert(isSubset([{ a: 1 }], [{ a: 1, b: 2 }]));
    assertFalse(isSubset([1], [1, 2]));
  });
});

describe("specificity", () => {
  test("counts leaf values recursively", () => {
    assertEquals(specificity({ a: 1, b: { c: 2, d: [3, 4] } }), 4);
  });

  test("a primitive counts as one leaf", () => {
    assertEquals(specificity("x"), 1);
    assertEquals(specificity(null), 1);
  });

  test("a strict superset is more specific than its subset", () => {
    const subset = { type: "l2Book", coin: "BTC" };
    const superset = { type: "l2Book", coin: "BTC", nSigFigs: 5 };
    assert(specificity(superset) > specificity(subset));
  });
});
