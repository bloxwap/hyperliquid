/**
 * Action construction for Exchange API methods: validate + canonicalize, with an opt-out.
 * @module
 */

import type * as v from "valibot";
import { parse } from "../../../../_base.ts";
import { canonicalize } from "../../../../signing/_canonicalize.ts";
import { registerValidatedWireAction } from "../../../../transport/_wire.ts";

interface SchemaLike {
  readonly type: string;
  readonly entries?: Record<string, SchemaLike>;
  readonly wrapped?: SchemaLike;
  readonly default?: unknown;
  readonly item?: SchemaLike;
  readonly items?: readonly SchemaLike[];
  readonly options?: readonly SchemaLike[];
  readonly pipe?: readonly { readonly type: string }[];
}

const canonicalOutputCache = new WeakMap<object, boolean>();

const PRIMITIVE_TYPES = new Set(["string", "number", "boolean", "literal", "picklist", "enum"]);

/**
 * True when `v.parse(schema, input)` is statically guaranteed to emit every object with own keys in
 * exact schema-entry order — making a follow-up {@linkcode canonicalize} walk provably a no-op.
 *
 * Conservative by construction: any schema carrying an object/array transform, `record`,
 * `looseObject`, `unknown`, `any`, object/function default, or an ambiguous union falls back to
 * running `canonicalize`.
 */
function isValibotOutputGuaranteedCanonical(schema: SchemaLike): boolean {
  const cached = canonicalOutputCache.get(schema);
  if (cached !== undefined) return cached;
  // Guard cycles conservatively.
  canonicalOutputCache.set(schema, false);
  const result = checkCanonicalOutput(schema);
  canonicalOutputCache.set(schema, result);
  return result;
}

function hasObjectTransform(schema: SchemaLike): boolean {
  const pipe = schema.pipe;
  if (pipe === undefined) return false;
  for (let i = 1; i < pipe.length; i++) {
    if (pipe[i].type === "transform") return true;
  }
  return false;
}

function checkCanonicalOutput(schema: SchemaLike): boolean {
  const t = schema.type;
  if (PRIMITIVE_TYPES.has(t)) return true;

  if (t === "optional" || t === "nullable" || t === "nullish") {
    if (schema.default !== undefined && (typeof schema.default === "object" || typeof schema.default === "function")) {
      return false;
    }
    return schema.wrapped !== undefined && isValibotOutputGuaranteedCanonical(schema.wrapped);
  }

  if (t === "object") {
    if (hasObjectTransform(schema) || schema.entries === undefined) return false;
    const entries = schema.entries;
    if (Object.hasOwn(entries, "__proto__")) return false;
    for (const key of Object.keys(entries)) {
      if (!isValibotOutputGuaranteedCanonical(entries[key])) return false;
    }
    return true;
  }

  if (t === "array") {
    if (hasObjectTransform(schema) || schema.item === undefined) return false;
    return isValibotOutputGuaranteedCanonical(schema.item);
  }

  if (t === "tuple") {
    if (hasObjectTransform(schema) || schema.items === undefined) return false;
    for (const item of schema.items) {
      if (!isValibotOutputGuaranteedCanonical(item)) return false;
    }
    return true;
  }

  if (t === "variant" || t === "union") {
    const options = schema.options;
    if (options === undefined) return false;
    // Primitive unions (e.g. `stringOrNumber()` inside `UnsignedDecimal` / `UnsignedInteger`)
    // may carry primitive transforms, which never emit unordered objects.
    const allPrimitiveOptions = options.every((opt) => PRIMITIVE_TYPES.has(opt.type));
    if (allPrimitiveOptions) return true;
    if (hasObjectTransform(schema)) return false;
    for (const option of options) {
      if (!isValibotOutputGuaranteedCanonical(option)) return false;
    }
    return true;
  }

  return false;
}

/**
 * Builds the canonical wire action for an Exchange API method.
 *
 * Default path: validates and normalizes `input` against `schema` (valibot `parse`) and ensures
 * object keys are in schema-declared order — skipping the redundant verification walk when the
 * schema's `parse` output is provably already canonical.
 *
 * When `options.skipValidation` is `true`, both steps are skipped and `input` is trusted to
 * already be in canonical wire form. See the `skipValidation` option in `_config.ts` for the
 * contract this places on the caller.
 *
 * @param schema Valibot schema of the action (including the `type` field).
 * @param input Raw action input (`{ type, ...params }` as passed by the method).
 * @param options Request execution options (only `skipValidation` is read).
 * @return The action to sign and post.
 *
 * @throws {ValidationError} If validation is enabled and `input` fails the schema.
 */
export function buildAction<TSchema extends v.GenericSchema>(
  schema: TSchema,
  input: unknown,
  options?: { skipValidation?: boolean },
): v.InferOutput<TSchema> {
  if (options?.skipValidation) return input as v.InferOutput<TSchema>;
  const parsed = parse(schema, input);
  const canonical = isValibotOutputGuaranteedCanonical(schema as unknown as SchemaLike)
    ? parsed
    : canonicalize(schema, parsed);
  registerValidatedWireAction(canonical);
  return canonical;
}
