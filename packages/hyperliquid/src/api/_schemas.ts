/**
 * Common valibot schemas for primitive types used across the API.
 * @module
 */

import * as v from "valibot";
import { FAST_ACCEPT, FAST_NORMALIZE, FAST_REJECT, HyperliquidError } from "../_base.ts";

// ============================================================
// Number
// ============================================================

/**
 * `v.union([v.string(), v.number()])` with its accepting path short-circuited.
 *
 * Valibot's union tries its options in order, and a failed option allocates an issue before the next
 * one is tried — so every number passing through `union([string, number])` paid for a discarded
 * "expected string" issue (~45 ns of the ~85 ns an `UnsignedInteger` parse cost). Here a string or a
 * non-NaN number is accepted with one `typeof`, producing exactly the dataset the union's matching
 * option would (`{ value, typed: true }`); anything else runs the real union, so issues and messages
 * are unchanged. The schema object is otherwise the union itself — same `type`, `options` and
 * `expects` — which keeps JSON Schema generation and introspection identical.
 */
function stringOrNumber(): StringOrNumberSchema {
  const base = stringOrNumberUnion();
  type Run = (typeof base)["~run"];
  const run: Run = base["~run"].bind(base);
  const fastRun: Run = (dataset: Parameters<Run>[0], config: Parameters<Run>[1]): ReturnType<Run> => {
    const value = dataset.value;
    if (typeof value === "string" || (typeof value === "number" && !Number.isNaN(value))) {
      return { typed: true, value } as ReturnType<Run>;
    }
    return run(dataset, config);
  };
  // Copy descriptors rather than spreading, so the lazy `~standard` getter stays a getter.
  const descriptors: PropertyDescriptorMap = Object.getOwnPropertyDescriptors(base);
  descriptors["~run"] = { ...descriptors["~run"], value: fastRun };
  return Object.defineProperties({}, descriptors) as typeof base;
}

/** The union {@linkcode stringOrNumber} wraps. */
type StringOrNumberSchema = v.UnionSchema<[v.StringSchema<undefined>, v.NumberSchema<undefined>], undefined>;

/** Builds the union {@linkcode stringOrNumber} wraps. */
function stringOrNumberUnion(): StringOrNumberSchema {
  return v.union([v.string(), v.number()]);
}

/**
 * Clones a valibot schema's property descriptors with a short-circuited `~run` fast path.
 * Preserves `type`, `pipe`, `options`, `expects`, and the lazy `~standard` getter so JSON Schema
 * generation and introspection remain identical, while invalid or non-canonical inputs fall back
 * to the original `~run` so Valibot issues and messages are unchanged.
 */
function withFastRun<TSchema extends v.BaseSchema<unknown, unknown, v.BaseIssue<unknown>>>(
  base: TSchema,
  accept: (value: unknown) => boolean,
  normalize?: (value: unknown) => unknown,
): TSchema {
  type Run = TSchema["~run"];
  const run = base["~run"].bind(base) as Run;
  const fastRun = ((dataset: Parameters<Run>[0], config: Parameters<Run>[1]): ReturnType<Run> => {
    const value = dataset.value;
    if (accept(value)) {
      return { typed: true, value } as ReturnType<Run>;
    }
    return run(dataset, config) as ReturnType<Run>;
  }) as Run;
  const descriptors: PropertyDescriptorMap = Object.getOwnPropertyDescriptors(base);
  descriptors["~run"] = { ...descriptors["~run"], value: fastRun };
  const wrapped = Object.defineProperties({}, descriptors) as TSchema;
  Object.defineProperty(wrapped, FAST_ACCEPT, { value: accept, enumerable: false });
  if (normalize !== undefined) Object.defineProperty(wrapped, FAST_NORMALIZE, { value: normalize, enumerable: false });
  return wrapped;
}

/**
 * {@linkcode FAST_NORMALIZE} shortcut for a number passed to a decimal schema: the pipe would run
 * `String(value)` and then `normalizeDecimalString`, which returns an already-canonical string
 * unchanged (and the closing regex accepts it). So when `String(value)` is canonical it IS the
 * output; anything else (`1e21`, `1e-7`, `NaN`, negative for unsigned) is left to the full pipe.
 */
function numberToCanonical(isCanonical: (value: unknown) => boolean): (value: unknown) => unknown {
  return (value: unknown): unknown => {
    if (typeof value !== "number") return undefined;
    const str = String(value);
    return isCanonical(str) ? str : undefined;
  };
}

/**
 * {@linkcode FAST_NORMALIZE} shortcut for strings passed to an integer schema, whose pipe runs
 * `Number(value)` and then the safe-integer (and sign) checks:
 * - A plain digit string (e.g. `"42"`) of at most 15 digits without leading zeros is always a safe
 *   integer, with no radix prefix, whitespace or exponent for `Number` to read differently: its
 *   output is `Number(value)`.
 * - A `0x` string with 15 or more significant hex digits (e.g. a cloid in an `oid: UnsignedInteger |
 *   Cloid` union) is above `2^53` whatever `Number` makes of it, so it is a definite reject — which
 *   lets the union move straight on to `Cloid` without paying for `Number`'s hex parse.
 * Anything else takes the full pipe.
 */
function stringToInteger(signed: boolean): (value: unknown) => unknown {
  const pattern = signed ? /^-?(?:0|[1-9][0-9]{0,14})$/ : /^(?:0|[1-9][0-9]{0,14})$/;
  return (value: unknown): unknown => {
    if (typeof value !== "string") return undefined;
    if (isUnsafeHexInteger(value)) return FAST_REJECT;
    return pattern.test(value) ? Number(value) : undefined;
  };
}

/**
 * True when `value` is `0x`/`0X`, optional zeros, then at least 15 hex digits. `Number` then reads
 * it as at least `16^14 > 2^53` — or as `NaN` if a later character is not hex or trailing
 * whitespace — so it is never a safe integer, and only the first 15 significant digits need checking.
 */
function isUnsafeHexInteger(value: string): boolean {
  const len = value.length;
  if (len < 17 || value.charCodeAt(0) !== 48 /* '0' */ || (value.charCodeAt(1) | 32) !== 120 /* 'x' */) return false;
  let start = 2;
  while (start < len && value.charCodeAt(start) === 48) start++;
  if (len - start < 15) return false;
  for (let i = start; i < start + 15; i++) {
    const c = value.charCodeAt(i);
    if (!((c >= 48 && c <= 57) || (c >= 97 && c <= 102) || (c >= 65 && c <= 70))) return false;
  }
  return true;
}

/** True when `value` is an already-normalized unsigned decimal string (no leading/trailing zeros or exponent). */
function isCanonicalUnsignedDecimal(value: unknown): boolean {
  if (typeof value !== "string") return false;
  const len = value.length;
  if (len === 0) return false;
  const first = value.charCodeAt(0);
  if (first === 48 /* '0' */) {
    if (len === 1) return true;
    if (value.charCodeAt(1) !== 46 /* '.' */ || len === 2) return false;
    if (value.charCodeAt(len - 1) === 48) return false; // trailing zero
    for (let i = 2; i < len; i++) {
      const c = value.charCodeAt(i);
      if (c < 48 || c > 57) return false;
    }
    return true;
  }
  if (first < 49 || first > 57) return false; // must start with '1'-'9'
  let dot = -1;
  for (let i = 1; i < len; i++) {
    const c = value.charCodeAt(i);
    if (c === 46 /* '.' */) {
      if (dot !== -1 || i === len - 1) return false;
      dot = i;
    } else if (c < 48 || c > 57) {
      return false;
    }
  }
  return dot === -1 || value.charCodeAt(len - 1) !== 48;
}

/** True when `value` is an already-normalized signed decimal string (excluding `"-0"`). */
function isCanonicalDecimal(value: unknown): boolean {
  if (typeof value !== "string") return false;
  const len = value.length;
  if (len === 0) return false;
  let start = 0;
  if (value.charCodeAt(0) === 45 /* '-' */) {
    if (len === 1 || value === "-0") return false;
    start = 1;
  }
  const first = value.charCodeAt(start);
  if (first === 48 /* '0' */) {
    if (len === start + 1) return start === 0; // "0" ok, "-0" rejected
    if (value.charCodeAt(start + 1) !== 46 || len === start + 2) return false;
    if (value.charCodeAt(len - 1) === 48) return false;
    for (let i = start + 2; i < len; i++) {
      const c = value.charCodeAt(i);
      if (c < 48 || c > 57) return false;
    }
    return true;
  }
  if (first < 49 || first > 57) return false;
  let dot = -1;
  for (let i = start + 1; i < len; i++) {
    const c = value.charCodeAt(i);
    if (c === 46) {
      if (dot !== -1 || i === len - 1) return false;
      dot = i;
    } else if (c < 48 || c > 57) {
      return false;
    }
  }
  return dot === -1 || value.charCodeAt(len - 1) !== 48;
}

/** True when `value` is a lowercase `0x`-prefixed hex string (with optional exact length). */
function isLowerHex(value: unknown, exactLength?: number): boolean {
  if (typeof value !== "string") return false;
  const len = value.length;
  if (exactLength !== undefined ? len !== exactLength : len < 3) return false;
  if (value.charCodeAt(0) !== 48 /* '0' */ || value.charCodeAt(1) !== 120 /* 'x' */) return false;
  for (let i = 2; i < len; i++) {
    const c = value.charCodeAt(i);
    if (!((c >= 48 && c <= 57) || (c >= 97 && c <= 102))) return false;
  }
  return true;
}

/** Schema type for {@linkcode UnsignedDecimal}. Named as an interface so declaration emit stays compact. */
export interface UnsignedDecimalSchema
  extends v.SchemaWithPipe<
    readonly [
      StringOrNumberSchema,
      v.ToStringAction<string | number, undefined>,
      v.StringSchema<undefined>,
      v.TransformAction<string, string>,
      v.RegexAction<string, undefined>,
    ]
  > {}

/** Unsigned decimal number as a string (e.g., "123.45"). */
export const UnsignedDecimal: UnsignedDecimalSchema = /* @__PURE__ */ (() => {
  return withFastRun(
    v.pipe(
      stringOrNumber(),
      v.toString(),
      v.string(), // HACK: for correct JSONSchema generation
      v.transform((value) => normalizeDecimalString(value)),
      v.regex(/^[0-9]+(\.[0-9]+)?$/),
    ),
    isCanonicalUnsignedDecimal,
    numberToCanonical(isCanonicalUnsignedDecimal),
  );
})();
export type UnsignedDecimal = v.InferOutput<typeof UnsignedDecimal>;

/** Schema type for {@linkcode Decimal}. Named as an interface so declaration emit stays compact. */
export interface DecimalSchema
  extends v.SchemaWithPipe<
    readonly [
      StringOrNumberSchema,
      v.ToStringAction<string | number, undefined>,
      v.StringSchema<undefined>,
      v.TransformAction<string, string>,
      v.RegexAction<string, undefined>,
    ]
  > {}

/** Decimal number as a string, can be negative (e.g., "-123.45"). */
export const Decimal: DecimalSchema = /* @__PURE__ */ (() => {
  return withFastRun(
    v.pipe(
      stringOrNumber(),
      v.toString(),
      v.string(), // HACK: for correct JSONSchema generation
      v.transform((value) => normalizeDecimalString(value)),
      v.regex(/^-?[0-9]+(\.[0-9]+)?$/),
    ),
    isCanonicalDecimal,
    numberToCanonical(isCanonicalDecimal),
  );
})();
export type Decimal = v.InferOutput<typeof Decimal>;

/**
 * Rejects `0x` / `0b` / `0o` strings before `v.toNumber()`, which would otherwise accept them via
 * `Number()`. Without this, a 16-byte lowercase cloid in an `oid: UnsignedInteger | Cloid` union
 * parses as an order id (e.g. `"0x…0a"` → `10`), so the order a modify targets would depend on
 * the cloid's letter case.
 */
const noRadixPrefix = /* @__PURE__ */ v.check(
  (value: string | number) => typeof value !== "string" || !/^\s*[+-]?0[xXbBoO]/.test(value),
  "Expected a decimal integer, not a hex, binary, or octal string",
);

/** Schema type for {@linkcode Integer}. Named as an interface so declaration emit stays compact. */
export interface IntegerSchema
  extends v.SchemaWithPipe<
    readonly [
      StringOrNumberSchema,
      v.CheckAction<string | number, "Expected a decimal integer, not a hex, binary, or octal string">,
      v.ToNumberAction<string | number, undefined>,
      v.NumberSchema<undefined>,
      v.SafeIntegerAction<number, undefined>,
    ]
  > {}

/** Safe integer number (>= Number.MIN_SAFE_INTEGER & <= Number.MAX_SAFE_INTEGER). */
export const Integer: IntegerSchema = /* @__PURE__ */ (() => {
  return withFastRun(
    v.pipe(
      stringOrNumber(),
      noRadixPrefix,
      v.toNumber(),
      v.number(), // HACK: for correct JSONSchema generation
      v.safeInteger(),
    ),
    (value): boolean => typeof value === "number" && Number.isSafeInteger(value),
    stringToInteger(true),
  );
})();
export type Integer = v.InferOutput<typeof Integer>;

/** Schema type for {@linkcode UnsignedInteger}. Named as an interface so declaration emit stays compact. */
export interface UnsignedIntegerSchema
  extends v.SchemaWithPipe<
    readonly [
      StringOrNumberSchema,
      v.CheckAction<string | number, "Expected a decimal integer, not a hex, binary, or octal string">,
      v.ToNumberAction<string | number, undefined>,
      v.NumberSchema<undefined>,
      v.SafeIntegerAction<number, undefined>,
      v.MinValueAction<number, 0, undefined>,
    ]
  > {}

/** Unsigned safe integer number (>= 0 & <= Number.MAX_SAFE_INTEGER). */
export const UnsignedInteger: UnsignedIntegerSchema = /* @__PURE__ */ (() => {
  return withFastRun(
    v.pipe(
      stringOrNumber(),
      noRadixPrefix,
      v.toNumber(),
      v.number(), // HACK: for correct JSONSchema generation
      v.safeInteger(),
      v.minValue(0),
    ),
    (value): boolean => typeof value === "number" && Number.isSafeInteger(value) && value >= 0,
    stringToInteger(false),
  );
})();
export type UnsignedInteger = v.InferOutput<typeof UnsignedInteger>;

/**
 * Already-normalized decimal shape: optional sign, no leading zeros in the integer part (except
 * `"0"` itself), and no trailing zeros (or empty digits) in an optional fraction. Anything with an
 * exponent, a bare point (`.5`, `1.`), or redundant zeros fails the test and takes the slow path.
 */
const CANONICAL_DECIMAL = /^-?(0|[1-9][0-9]*)(\.[0-9]*[1-9])?$/;

/**
 * Normalize a decimal string: expand exponent notation, drop redundant leading and trailing
 * zeros, and collapse negative zero. A string that is not a well-formed decimal is returned
 * unchanged (and is later rejected by the decimal regex).
 *
 * Exponent expansion is an exact string rewrite — it only relocates the decimal point and never
 * emits more precision than the input digits carry. For number inputs the digits come from
 * `String(number)`, the shortest round-trip representation, so no invented precision either
 * (e.g. `1e-8` becomes `"0.00000001"`, matching the Python SDK's `float_to_wire`).
 *
 * @example
 * ```ts ignore
 * normalizeDecimalString("00123");  // => "123"
 * normalizeDecimalString("1.2000"); // => "1.2"
 * normalizeDecimalString(".5");     // => "0.5"
 * normalizeDecimalString("-0.0");   // => "0"
 * normalizeDecimalString("1e-8");   // => "0.00000001"
 * normalizeDecimalString("1.23e-7");// => "0.000000123"
 * normalizeDecimalString("1.5e+3"); // => "1500"
 * normalizeDecimalString("1.0.0");  // => "1.0.0" (not a decimal — unchanged)
 * ```
 */
function normalizeDecimalString(value: string): string {
  // Fast path: already canonical — nothing to strip or expand, so skip the regex/replace work.
  // `p`/`s` wire values like "30000" or "0.015" take this path. "-0" matches the pattern but is
  // NOT canonical: the slow path collapses it to "0".
  if (CANONICAL_DECIMAL.test(value) && value !== "-0") return value;
  const match = expandExponentNotation(value).match(/^(-?)([0-9]*)(?:\.([0-9]*))?$/);
  if (!match) return value;
  const [, sign, intRaw, fracRaw = ""] = match;
  if (intRaw === "" && fracRaw === "") return value;

  const int = intRaw.replace(/^0+/, "") || "0";

  let fracEnd = fracRaw.length;
  while (fracEnd > 0 && fracRaw[fracEnd - 1] === "0") fracEnd--;
  const frac = fracRaw.slice(0, fracEnd);

  const body = frac === "" ? int : `${int}.${frac}`;
  return sign === "-" && body !== "0" ? `-${body}` : body;
}

/** Maximum exponent magnitude expanded to plain digits; larger exponents stay unexpanded and fail validation cleanly instead of throwing RangeError/OOM in String.prototype.repeat. */
const MAX_DECIMAL_EXPONENT = 1000;

/**
 * Expand exponent notation (e.g. `"1e-8"`, `"1.5E+3"`) to plain decimal digits.
 * A string that is not exponent notation (or exceeds {@linkcode MAX_DECIMAL_EXPONENT}) is returned unchanged.
 */
function expandExponentNotation(value: string): string {
  const match = value.match(/^(-?)([0-9]+)(?:\.([0-9]+))?[eE]([+-]?[0-9]+)$/);
  if (!match) return value;
  const [, sign, intPart, fracPart = "", expPart] = match;

  const exp = Number(expPart);
  if (!Number.isSafeInteger(exp) || Math.abs(exp) > MAX_DECIMAL_EXPONENT) return value;

  const digits = intPart + fracPart;
  const point = intPart.length + exp; // decimal point position relative to `digits` start
  if (point <= 0) return `${sign}0.${"0".repeat(-point)}${digits}`;
  if (point >= digits.length) return `${sign}${digits}${"0".repeat(point - digits.length)}`;
  return `${sign}${digits.slice(0, point)}.${digits.slice(point)}`;
}

// ============================================================
// Hex
// ============================================================

/** Schema type for {@linkcode Hex}. Named as an interface so declaration emit stays compact. */
export interface HexSchema
  extends v.SchemaWithPipe<
    readonly [v.StringSchema<undefined>, v.RegexAction<string, undefined>, v.TransformAction<string, `0x${string}`>]
  > {}

/** Hexadecimal string starting with "0x". */
export const Hex: HexSchema = /* @__PURE__ */ (() => {
  return withFastRun(
    v.pipe(
      v.string(),
      v.regex(/^0[xX][0-9a-fA-F]+$/),
      v.transform((value) => value.toLowerCase() as `0x${string}`),
    ),
    (value): boolean => isLowerHex(value),
  );
})();
export type Hex = v.InferOutput<typeof Hex>;

/** Schema type for {@linkcode Address}. Named as an interface so declaration emit stays compact. */
export interface AddressSchema
  extends v.SchemaWithPipe<readonly [HexSchema, v.LengthAction<`0x${string}`, 42, undefined>]> {}

/** Ethereum address (42 characters hex string). */
export const Address: AddressSchema = /* @__PURE__ */ (() => {
  return withFastRun(v.pipe(Hex, v.length(42)), (value): boolean => isLowerHex(value, 42));
})();
export type Address = v.InferOutput<typeof Address>;

/** Schema type for {@linkcode Cloid}. Named as an interface so declaration emit stays compact. */
export interface CloidSchema
  extends v.SchemaWithPipe<readonly [HexSchema, v.LengthAction<`0x${string}`, 34, undefined>]> {}

/** Client order ID (34 characters hex string). */
export const Cloid: CloidSchema = /* @__PURE__ */ (() => {
  return withFastRun(v.pipe(Hex, v.length(34)), (value): boolean => isLowerHex(value, 34));
})();
export type Cloid = v.InferOutput<typeof Cloid>;

/**
 * Build a client order ID from a non-negative integer, mirroring the Python SDK's `Cloid.from_int`
 * (`f"{oid:#034x}"`): `"0x"` followed by 32 lowercase hex digits, zero-padded.
 *
 * Divergence from Python: out-of-range input is rejected instead of silently producing an invalid cloid.
 * Python's format width is a minimum, so `oid >= 2**128` yields an over-long string there; here negatives
 * and values `>= 2^128` throw, as do numbers that are not safe integers (pass a `bigint` beyond `2^53 - 1`).
 *
 * @param n The integer to convert (`0 <= n < 2^128`).
 * @return The cloid string.
 *
 * @throws {HyperliquidError} If `n` is negative, `>= 2^128`, or a number that is not a safe integer.
 *
 * @example
 * ```ts
 * import { cloidFromInt } from "@bloxwap/hyperliquid/api/exchange";
 *
 * cloidFromInt(0);               // → "0x00000000000000000000000000000000"
 * cloidFromInt(1);               // → "0x00000000000000000000000000000001"
 * cloidFromInt(2n ** 128n - 1n); // → "0xffffffffffffffffffffffffffffffff"
 * ```
 */
export function cloidFromInt(n: bigint | number): Cloid {
  if (typeof n !== "bigint" && (typeof n !== "number" || !Number.isSafeInteger(n))) {
    throw new HyperliquidError(`cloidFromInt: expected a bigint or safe integer, got ${String(n)}`);
  }
  const value = BigInt(n);
  if (value < 0n || value >= 2n ** 128n) {
    throw new HyperliquidError(`cloidFromInt: integer out of range [0, 2^128): ${n}`);
  }
  return `0x${value.toString(16).padStart(32, "0")}`;
}

// ============================================================
// Other
// ============================================================

/** Schema type for {@linkcode Percent}. Named as an interface so declaration emit stays compact. */
export interface PercentSchema
  extends v.SchemaWithPipe<
    readonly [v.StringSchema<undefined>, v.RegexAction<string, undefined>, v.TransformAction<string, `${string}%`>]
  > {}

/** Percentage string (e.g., "50%"). */
export const Percent: PercentSchema = /* @__PURE__ */ (() => {
  return v.pipe(
    v.string(),
    v.regex(/^[0-9]+(\.[0-9]+)?%$/),
    v.transform((value) => value as `${string}%`),
  );
})();
export type Percent = v.InferOutput<typeof Percent>;

/** Schema type for {@linkcode SignatureSchema}. Named as an interface so declaration emit stays compact. */
export interface SignatureObjectSchema
  extends v.ObjectSchema<
    {
      /** First 32-byte component. */
      readonly r: v.SchemaWithPipe<readonly [HexSchema, v.LengthAction<`0x${string}`, 66, undefined>]>;
      /** Second 32-byte component. */
      readonly s: v.SchemaWithPipe<readonly [HexSchema, v.LengthAction<`0x${string}`, 66, undefined>]>;
      /** Recovery identifier. */
      readonly v: v.PicklistSchema<readonly [27, 28], undefined>;
    },
    undefined
  > {}

/** ECDSA signature components (`r`, `s`, `v`). */
export const SignatureSchema: SignatureObjectSchema = /* @__PURE__ */ (() => {
  return v.object({
    /** First 32-byte component. */
    r: v.pipe(Hex, v.length(66)),
    /** Second 32-byte component. */
    s: v.pipe(Hex, v.length(66)),
    /** Recovery identifier. */
    v: v.picklist([27, 28]),
  });
})();
