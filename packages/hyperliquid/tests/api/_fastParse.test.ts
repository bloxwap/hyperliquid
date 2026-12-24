/**
 * Differential tests for the compiled fast path of `parse` in `src/_base.ts`.
 *
 * The fast path is only an optimization if it is unobservable: for every input, `parse(schema, x)`
 * must return exactly what `v.parse(schema, x)` returns (same value, same key order) and accept or
 * reject the same inputs. These tests fuzz every exported Exchange/Info request schema plus synthetic
 * schemas that exercise the corners (union option order, defaults, shared variant discriminators),
 * and pin the specific regressions that motivated the compiled-path rules.
 * @module
 */

import { describe, expect, test } from "bun:test";
import * as v from "valibot";
import { fastParseOutcome, parse } from "../../src/_base.ts";
import {
  Address,
  Cloid,
  Decimal,
  Hex,
  Integer,
  Percent,
  UnsignedDecimal,
  UnsignedInteger,
} from "../../src/api/_schemas.ts";
import { collectRequestSchemas, compareOne, type FuzzReport, fuzzSchemas, sameValue } from "./_utils/fastParseFuzz.ts";

function emptyReport(): FuzzReport {
  return { cases: 0, fastHits: 0, fastRejects: 0, accepted: 0, uncompiled: [], validFallbacks: {}, mismatches: [] };
}

/** Asserts fast-path/`v.parse` equivalence on each input and returns the fast path's decisions. */
function expectEquivalent(schema: v.GenericSchema, inputs: readonly unknown[]): FuzzReport {
  const report = emptyReport();
  for (const input of inputs) compareOne("synthetic", schema, input, report);
  expect(report.mismatches).toEqual([]);
  return report;
}

/** Synthetic schemas covering compiled-path rules no shipped request schema reaches today. */
const SYNTHETIC: [string, v.GenericSchema][] = [
  [
    "optional defaults",
    v.object({
      a: v.optional(UnsignedDecimal, 0),
      b: v.optional(Integer, "5"),
      c: v.optional(v.pipe(v.string(), v.toLowerCase()), "ABC"),
      d: v.nullish(UnsignedDecimal, 1.5),
      e: v.nullish(v.string(), null),
      f: v.nullable(Decimal, "-0.50"),
    }),
  ],
  ["standalone optional default", v.optional(UnsignedDecimal, 0)],
  ["scalar union, integer first", v.union([UnsignedInteger, Cloid])],
  ["scalar union, cloid first", v.union([Cloid, UnsignedInteger])],
  ["object union, normalizing first option", v.union([v.object({ x: UnsignedDecimal }), v.object({ x: v.string() })])],
  ["object union, address first option", v.union([v.object({ x: Address }), v.object({ x: v.string() })])],
  ["object union, undecidable first option", v.union([v.object({ a: v.optional(v.number()) }), v.array(v.number())])],
  [
    "shared variant discriminator",
    v.variant("t", [
      v.object({ t: v.literal("a"), x: v.pipe(v.string(), v.minLength(3)) }),
      v.object({ t: v.literal("a"), y: v.string() }),
      v.object({ t: v.literal("b"), z: Hex }),
    ]),
  ],
  [
    "tuple, json, regex",
    v.object({
      pair: v.tuple([Address, UnsignedDecimal]),
      json: v.pipe(v.string(), v.parseJson(), v.object({ n: Integer }), v.stringifyJson()),
      pct: Percent,
    }),
  ],
];

describe("compiled parse matches v.parse", () => {
  test("random inputs over every Exchange and Info request schema", async () => {
    const schemas = await collectRequestSchemas();
    expect(schemas.length).toBeGreaterThan(150);
    const report = fuzzSchemas(schemas, 40, 0x5eed);
    expect(report.mismatches).toEqual([]);
    // Every request schema compiles, and the fast path answers the bulk of valid inputs itself.
    expect(report.uncompiled).toEqual([]);
    expect(report.fastHits / report.accepted).toBeGreaterThan(0.9);
  }, 30_000);

  test("random inputs over synthetic schemas", () => {
    const report = fuzzSchemas(SYNTHETIC, 500, 0xfa57);
    expect(report.mismatches).toEqual([]);
    expect(report.uncompiled).toEqual([]);
  });

  test("sameValue checks key order", () => {
    expect(sameValue({ a: 1, b: 2 }, { a: 1, b: 2 })).toBe(true);
    expect(sameValue({ a: 1, b: 2 }, { b: 2, a: 1 })).toBe(false);
    expect(sameValue(0, -0)).toBe(false);
  });
});

describe("union: first successful option wins", () => {
  const oid = v.union([UnsignedInteger, Cloid]);

  test("a cloid that Number() reads as a safe integer resolves like v.parse", () => {
    // At HEAD of the perf rewrite the fast path skipped UnsignedInteger (not canonical) and returned
    // the cloid string, while valibot's UnsignedInteger option succeeded first with a number.
    for (const input of ["0x00000000000000000000000000000004", "0x0000000000000000000000000000000A"]) {
      expect(sameValue(parse(oid, input), v.parse(oid, input))).toBe(true);
    }
  });

  test("an undecided earlier option defers instead of letting a later option answer", () => {
    const schema = v.union([v.object({ a: v.optional(v.number()) }), v.array(v.number())]);
    // valibot's object schema walks arrays too, so option 0 succeeds with `{}`; the fast path cannot
    // decide that option and must not answer with option 1's array.
    expect(fastParseOutcome(schema, []).kind).toBe("fallback");
    expect(parse(schema, [])).toEqual({});
  });

  test("a cloid moves past UnsignedInteger without a fallback", () => {
    expect(fastParseOutcome(oid, "0x1234567890ABCDEF1234567890ABCDEF")).toEqual({
      kind: "ok",
      value: "0x1234567890abcdef1234567890abcdef",
    });
  });
});

describe("optional defaults run through the wrapped schema", () => {
  test("object entry default is normalized like valibot", () => {
    const schema = v.object({ a: v.optional(UnsignedDecimal, 0), b: v.optional(Integer, "5") });
    expect(fastParseOutcome(schema, {})).toEqual({ kind: "ok", value: { a: "0", b: 5 } });
    expect(parse(schema, { a: undefined })).toEqual(v.parse(schema, { a: undefined }));
  });

  test("standalone optional default is normalized like valibot", () => {
    const schema = v.optional(UnsignedDecimal, 0);
    expect(fastParseOutcome(schema, undefined)).toEqual({ kind: "ok", value: "0" });
  });

  test("an invalid default is rejected like valibot", () => {
    const schema = v.object({ a: v.optional(UnsignedDecimal, -1) });
    expectEquivalent(schema, [{}, { a: undefined }, { a: "1" }]);
    expect(fastParseOutcome(schema, {}).kind).toBe("reject");
  });
});

describe("non-canonical leaves normalize inline", () => {
  const cases: [string, v.GenericSchema, unknown, unknown][] = [
    [
      "checksummed address",
      Address,
      "0x563C175E6f11582f65D6d9E360A618699DEe14a9",
      "0x563c175e6f11582f65d6d9e360a618699dee14a9",
    ],
    ["uppercase hex", Hex, "0XABCDEF", "0xabcdef"],
    ["number decimal", UnsignedDecimal, 30000.5, "30000.5"],
    ["negative number decimal", Decimal, -0.25, "-0.25"],
    ["exponent number decimal", UnsignedDecimal, 1e-7, "0.0000001"],
    ["exponent string decimal", UnsignedDecimal, "1.5e+3", "1500"],
    ["padded string decimal", Decimal, "-007.700", "-7.7"],
    ["numeric string integer", UnsignedInteger, "42", 42],
    ["negative numeric string integer", Integer, "-42", -42],
    ["percent", Percent, "1.5%", "1.5%"],
  ];
  for (const [name, schema, input, expected] of cases) {
    test(name, () => {
      expect(v.parse(schema, input)).toBe(expected as never);
      expect(fastParseOutcome(schema, input)).toEqual({ kind: "ok", value: expected });
    });
  }

  test("edge inputs agree with v.parse", () => {
    const inputs = [
      -0,
      1e21,
      1e-7,
      Number.NaN,
      Number.POSITIVE_INFINITY,
      2 ** 53,
      "-0",
      "00",
      " 1",
      "1e3",
      "0x10",
      "0b11",
      "",
      "9007199254740993",
      "999999999999999",
      "1000000000000000",
      `0x${"f".repeat(14)}`,
      `0x${"f".repeat(15)}`,
      `0x${"0".repeat(20)}${"f".repeat(15)}`,
      `0x${"f".repeat(15)} `,
      `0x${"f".repeat(15)}g`,
    ];
    for (const schema of [UnsignedDecimal, Decimal, Integer, UnsignedInteger, Address, Hex, Cloid]) {
      expectEquivalent(schema, inputs);
    }
  });
});

describe("previously uncompilable request schemas take the fast path", () => {
  test("trailingStop, usdClassTransfer, convertToMultiSigUser, sendAsset", async () => {
    const ex = await import("../../src/api/exchange/mod.ts");
    const user = "0x563C175E6f11582f65D6d9E360A618699DEe14a9";
    const cases: [v.GenericSchema, unknown][] = [
      [
        ex.TrailingStopRequest.entries.action,
        {
          type: "trailingStop",
          asset: 0,
          isBuy: true,
          sz: 0.1,
          reduceOnly: false,
          retracement: { pct: "1.5%" },
          activationPx: null,
        },
      ],
      [
        ex.UsdClassTransferRequest.entries.action,
        {
          type: "usdClassTransfer",
          signatureChainId: "0x66eee",
          hyperliquidChain: "Mainnet",
          amount: `10 subaccount:${user}`,
          toPerp: true,
          nonce: 1,
        },
      ],
      [
        ex.ConvertToMultiSigUserRequest.entries.action,
        {
          type: "convertToMultiSigUser",
          signatureChainId: "0x66eee",
          hyperliquidChain: "Mainnet",
          signers: JSON.stringify({
            authorizedUsers: [user, "0x0000000000000000000000000000000000000001"],
            threshold: 1,
          }),
          nonce: 1,
        },
      ],
      [
        ex.SendAssetRequest.entries.action,
        {
          type: "sendAsset",
          signatureChainId: "0x66eee",
          hyperliquidChain: "Mainnet",
          destination: user,
          sourceDex: "",
          destinationDex: "spot",
          token: "USDC",
          amount: 12.5,
          nonce: 1,
        },
      ],
    ];
    for (const [schema, input] of cases) {
      const outcome = fastParseOutcome(schema, input);
      expect(outcome.kind).toBe("ok");
      expect(sameValue((outcome as { value: unknown }).value, v.parse(schema, input))).toBe(true);
    }
  });
});
