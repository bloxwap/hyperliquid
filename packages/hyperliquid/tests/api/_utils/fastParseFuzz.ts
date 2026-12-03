/**
 * Differential fuzzer for the compiled fast path in `src/_base.ts`.
 *
 * `parse(schema, input)` must be observably identical to `v.parse(schema, input)`: the same
 * accept/reject decision and, on success, a structurally equal output with the same own-key order.
 * This module walks a Valibot schema tree and produces random inputs biased towards the cases the
 * fast path special-cases (mixed-case hex, numbers versus numeric strings, exponent strings, missing
 * optionals, extra keys, union options that overlap), then compares both parsers on each one.
 * @module
 */

import * as v from "valibot";
import { fastParseOutcome, parse } from "../../../src/_base.ts";
import {
  Address,
  Cloid,
  Decimal,
  Hex,
  Integer,
  Percent,
  UnsignedDecimal,
  UnsignedInteger,
} from "../../../src/api/_schemas.ts";

// ============================================================
// Random source
// ============================================================

/** Small deterministic PRNG (mulberry32) so a failing seed reproduces. */
export function createRng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

type Rng = () => number;

function pick<T>(rng: Rng, items: readonly T[]): T {
  return items[Math.floor(rng() * items.length)]!;
}

// ============================================================
// Value pools
// ============================================================

const DECIMAL_POOL: readonly unknown[] = [
  0,
  -0,
  1,
  -1,
  1.5,
  -2.25,
  0.001,
  0.015,
  1e-7,
  1e-8,
  1.23e-7,
  1e21,
  1.5e300,
  30000,
  123456.789,
  0.1 + 0.2,
  Number.MAX_SAFE_INTEGER,
  Number.NaN,
  Number.POSITIVE_INFINITY,
  Number.NEGATIVE_INFINITY,
  "0",
  "00",
  "1",
  "1.0",
  "1.50",
  "0.015",
  "30000",
  "-1",
  "-0",
  "-0.0",
  ".5",
  "1.",
  "1e3",
  "1E-8",
  "1.5e+3",
  "-1e-7",
  "1e1001",
  "abc",
  "",
  " 1",
  "+1",
  "0x10",
  "1_000",
  "Infinity",
  "007.700",
];

const INTEGER_POOL: readonly unknown[] = [
  0,
  -0,
  1,
  -1,
  2,
  42,
  200,
  1.5,
  2 ** 53,
  2 ** 53 - 1,
  -(2 ** 53 - 1),
  Number.NaN,
  Number.POSITIVE_INFINITY,
  "0",
  "-0",
  "12",
  "-3",
  "007",
  "1e3",
  "1.0",
  "1.5",
  "0x10",
  "0X1f",
  "0b11",
  "0o7",
  " 12 ",
  "",
  "abc",
  "Infinity",
  "9007199254740993",
  "+5",
];

const PERCENT_POOL: readonly unknown[] = ["50%", "0.5%", "1.00%", "100%", "%", "50", "-1%", "abc", "1.%", 50];

const STRING_POOL: readonly unknown[] = [
  "",
  "a",
  "ab",
  "abc",
  "BTC",
  "ETH",
  "xyz:BTC",
  "na",
  "Gtc",
  "test",
  "0x1",
  "@1",
];

const JUNK_POOL: readonly unknown[] = [null, undefined, 0, 1, "", "x", true, false, [], {}, Number.NaN];

const HEX_CHARS = "0123456789abcdefABCDEF";

function randomHex(rng: Rng, digits: number): string {
  let out = "";
  const r = rng();
  for (let i = 0; i < digits; i++) {
    const c = HEX_CHARS[Math.floor(rng() * HEX_CHARS.length)]!;
    // Mostly-lowercase, mostly-uppercase, mixed, and leading-zero-heavy variants.
    if (r < 0.3) out += c.toLowerCase();
    else if (r < 0.45) out += c.toUpperCase();
    else if (r < 0.6) out += i < digits - 1 ? "0" : c;
    else out += c;
  }
  return out;
}

function hexValue(rng: Rng, preferredDigits: number | undefined): unknown {
  const r = rng();
  if (r < 0.05) return pick(rng, JUNK_POOL);
  if (r < 0.1) return pick(rng, ["0x", "0X", "0xg1", "12", "0x1 ", `0x${"a".repeat(41)}`]);
  const digits = preferredDigits !== undefined && rng() < 0.8 ? preferredDigits : Math.floor(rng() * 70) + 1;
  const prefix = rng() < 0.9 ? "0x" : "0X";
  return prefix + randomHex(rng, digits);
}

// ============================================================
// Schema-driven generator
// ============================================================

interface Node {
  type?: string;
  kind?: string;
  pipe?: readonly Node[];
  literal?: unknown;
  options?: readonly unknown[];
  entries?: Record<string, Node>;
  item?: Node;
  wrapped?: Node;
  key?: string;
}

/** Generates one random input for `node`. */
export function generate(rng: Rng, node: Node, depth = 0): unknown {
  if (depth > 12 || rng() < 0.015) return pick(rng, JUNK_POOL);

  // Known leaf schemas first: their pipes are better fed from tailored pools.
  if (node === (UnsignedDecimal as unknown) || node === (Decimal as unknown)) return pick(rng, DECIMAL_POOL);
  if (node === (UnsignedInteger as unknown) || node === (Integer as unknown)) {
    return rng() < 0.15 ? hexValue(rng, 32) : pick(rng, INTEGER_POOL);
  }
  if (node === (Address as unknown)) return hexValue(rng, 40);
  if (node === (Cloid as unknown)) return hexValue(rng, 32);
  if (node === (Hex as unknown)) return hexValue(rng, undefined);
  if (node === (Percent as unknown)) return pick(rng, PERCENT_POOL);

  if (Array.isArray(node.pipe) && node.pipe.length > 0) return generate(rng, node.pipe[0]!, depth + 1);

  switch (node.type) {
    case "literal":
      return rng() < 0.95 ? node.literal : pick(rng, [...JUNK_POOL, ...STRING_POOL]);
    case "string":
      return rng() < 0.9 ? pick(rng, STRING_POOL) : pick(rng, JUNK_POOL);
    case "number":
      return pick(rng, [...INTEGER_POOL.filter((x) => typeof x === "number"), 0.5, -7]);
    case "boolean":
      return rng() < 0.95 ? rng() < 0.5 : pick(rng, ["true", 0, 1, null]);
    case "null":
      return rng() < 0.9 ? null : undefined;
    case "picklist":
      return rng() < 0.92 ? pick(rng, node.options!) : pick(rng, [...STRING_POOL, ...JUNK_POOL]);
    case "optional":
    case "nullish":
    case "nullable": {
      const r = rng();
      if (r < 0.2 && node.type !== "nullable") return undefined;
      if (r < 0.3 && node.type !== "optional") return null;
      return generate(rng, node.wrapped!, depth + 1);
    }
    case "array": {
      if (rng() < 0.03) return {};
      const len = Math.floor(rng() * 4);
      const out: unknown[] = [];
      for (let i = 0; i < len; i++) out.push(generate(rng, node.item!, depth + 1));
      return out;
    }
    case "tuple": {
      const items = (node as { items?: Node[] }).items ?? [];
      return items.map((it) => generate(rng, it, depth + 1));
    }
    case "union":
    case "variant": {
      const opts = node.options as Node[];
      const first = generate(rng, pick(rng, opts), depth + 1);
      // Occasionally merge two options' objects, so several union options can match one input.
      if (rng() < 0.15 && typeof first === "object" && first !== null && !Array.isArray(first)) {
        const second = generate(rng, pick(rng, opts), depth + 1);
        if (typeof second === "object" && second !== null && !Array.isArray(second)) {
          return rng() < 0.5 ? { ...first, ...second } : { ...second, ...first };
        }
      }
      return first;
    }
    case "object":
    case "strict_object":
    case "loose_object": {
      const out: Record<string, unknown> = {};
      const keys = Object.keys(node.entries!);
      // Shuffle sometimes so input key order differs from schema order.
      if (rng() < 0.3) keys.sort(() => rng() - 0.5);
      for (const key of keys) {
        const entry = node.entries![key]!;
        const optionalLike = entry.type === "optional" || entry.type === "nullish" || entry.type === "exact_optional";
        const r = rng();
        if (optionalLike && r < 0.3) continue;
        if (!optionalLike && r < 0.02) continue;
        if (r < 0.04) {
          out[key] = undefined;
          continue;
        }
        out[key] = generate(rng, entry, depth + 1);
      }
      if (rng() < 0.15) out.extraKey = pick(rng, [1, "x", null]);
      return out;
    }
    case "record": {
      const out: Record<string, unknown> = {};
      const n = Math.floor(rng() * 3);
      const valueNode = (node as { value?: Node }).value;
      for (let i = 0; i < n; i++) out[`k${i}`] = valueNode ? generate(rng, valueNode, depth + 1) : 1;
      return out;
    }
    default:
      return pick(rng, [...JUNK_POOL, ...STRING_POOL, ...DECIMAL_POOL]);
  }
}

// ============================================================
// Comparison
// ============================================================

/** Strict structural equality that also requires identical own-key order and `Object.is` leaves. */
export function sameValue(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const ka = Object.keys(a);
  const kb = Object.keys(b);
  if (ka.length !== kb.length) return false;
  for (let i = 0; i < ka.length; i++) {
    if (ka[i] !== kb[i]) return false;
    if (!sameValue((a as Record<string, unknown>)[ka[i]!], (b as Record<string, unknown>)[kb[i]!])) return false;
  }
  return true;
}

type Outcome = { ok: true; value: unknown } | { ok: false; error: unknown };

function run(fn: () => unknown): Outcome {
  try {
    return { ok: true, value: fn() };
  } catch (error) {
    return { ok: false, error };
  }
}

/** One divergence between the fast path and `v.parse`. */
export interface Mismatch {
  schema: string;
  input: unknown;
  reason: string;
  fast: unknown;
  slow: unknown;
}

/** Aggregate result of {@linkcode fuzzSchemas}. */
export interface FuzzReport {
  cases: number;
  /** Cases answered by the compiled fast path without falling back to `v.parse`. */
  fastHits: number;
  /** Cases the fast path rejected outright (and `parse` then re-ran `v.parse` for the error). */
  fastRejects: number;
  /** Cases where valibot accepted the input. */
  accepted: number;
  /** Schemas the fast path cannot compile at all. */
  uncompiled: string[];
  /** Per schema, the number of valid inputs that still needed the `v.parse` fallback. */
  validFallbacks: Record<string, number>;
  mismatches: Mismatch[];
}

/** Compares `parse` against `v.parse` on one input, recording any divergence into `report`. */
export function compareOne(name: string, schema: v.GenericSchema, input: unknown, report: FuzzReport): void {
  report.cases++;
  const slow = run(() => v.parse(schema, input));
  const fast = run(() => parse(schema, input));
  const outcome = run(() => fastParseOutcome(schema, input));
  if (slow.ok) report.accepted++;

  const record = (reason: string): void => {
    report.mismatches.push({
      schema: name,
      input,
      reason,
      fast: fast.ok ? fast.value : String(fast.error),
      slow: slow.ok ? slow.value : String(slow.error),
    });
  };

  if (fast.ok !== slow.ok) {
    record("accept/reject differs");
    return;
  }
  if (fast.ok && slow.ok && !sameValue(fast.value, slow.value)) {
    record("output differs");
    return;
  }

  if (!outcome.ok) return; // the fast path threw; parse() falls back to v.parse, already compared above
  const o = outcome.value as { kind: string; value?: unknown };
  if (o.kind === "uncompiled") {
    if (!report.uncompiled.includes(name)) report.uncompiled.push(name);
  } else if (o.kind === "ok") {
    report.fastHits++;
    if (!slow.ok) record("fast path accepted an input v.parse rejects");
    else if (!sameValue(o.value, slow.value)) record("fast path output differs");
  } else if (o.kind === "reject") {
    report.fastRejects++;
    // A definite reject is what lets a union move on to its next option, so it must be sound.
    if (slow.ok) record("fast path rejected an input v.parse accepts");
  } else if (slow.ok) {
    report.validFallbacks[name] = (report.validFallbacks[name] ?? 0) + 1;
  }
}

/** Every valibot schema exported under a `*Request` name, plus its `action` entry when present. */
export async function collectRequestSchemas(): Promise<[string, v.GenericSchema][]> {
  const out: [string, v.GenericSchema][] = [];
  const modules = {
    exchange: await import("../../../src/api/exchange/mod.ts"),
    info: await import("../../../src/api/info/mod.ts"),
  };
  for (const [family, mod] of Object.entries(modules)) {
    for (const [name, value] of Object.entries(mod)) {
      if (!name.endsWith("Request") || typeof value !== "object" || value === null || !("~run" in value)) continue;
      const schema = value as v.GenericSchema & { entries?: Record<string, v.GenericSchema> };
      out.push([`${family}.${name}`, schema]);
      const action = schema.entries?.action;
      if (action !== undefined) out.push([`${family}.${name}.action`, action]);
    }
  }
  return out;
}

/** Runs `casesPerSchema` random inputs through every schema in `schemas`. */
export function fuzzSchemas(
  schemas: readonly [string, v.GenericSchema][],
  casesPerSchema: number,
  seed: number,
): FuzzReport {
  const report: FuzzReport = {
    cases: 0,
    fastHits: 0,
    fastRejects: 0,
    accepted: 0,
    uncompiled: [],
    validFallbacks: {},
    mismatches: [],
  };
  const rng = createRng(seed);
  for (const [name, schema] of schemas) {
    for (let i = 0; i < casesPerSchema; i++) compareOne(name, schema, generate(rng, schema as Node), report);
  }
  return report;
}
