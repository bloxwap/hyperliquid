import * as v from "valibot";

import { ValidationError } from "./_errors.ts";

export { HyperliquidError, ValidationError } from "./_errors.ts";

/**
 * Internal symbol attached to fast-pathed leaf schemas (e.g. `UnsignedDecimal`, `Address`,
 * `UnsignedInteger`) so {@linkcode parse} can validate already-canonical values without allocating
 * Valibot dataset objects. Not re-exported from any public barrel.
 */
export const FAST_ACCEPT: unique symbol = Symbol("fastAccept");

/** Sentinel returned by a compiled fast-parse function to defer to `v.parse`. */
const FAST_FALLBACK: unique symbol = Symbol("fastFallback");

type FastParseFn = (value: unknown) => unknown;

/** Compiled fast-path parsers, cached per Valibot schema (`null` means always use `v.parse`). */
const FAST_PARSERS = new WeakMap<object, FastParseFn | null>();

interface ValibotNode {
  kind?: string;
  type?: string;
  pipe?: readonly ValibotNode[];
  literal?: unknown;
  options?: readonly ValibotNode[];
  entries?: Record<string, ValibotNode>;
  item?: ValibotNode;
  wrapped?: ValibotNode;
  default?: unknown;
  key?: string;
  requirement?: unknown;
  [FAST_ACCEPT]?: (value: unknown) => boolean;
}

/** Compiles a single Valibot validation pipe action into a predicate, or `null` if unsupported. */
function compilePipeValidation(action: ValibotNode): ((value: unknown) => boolean) | null {
  switch (action.type) {
    case "min_length": {
      const req = action.requirement as number;
      return (val: unknown): boolean => (typeof val === "string" || Array.isArray(val)) && val.length >= req;
    }
    case "max_length": {
      const req = action.requirement as number;
      return (val: unknown): boolean => (typeof val === "string" || Array.isArray(val)) && val.length <= req;
    }
    case "length": {
      const req = action.requirement as number;
      return (val: unknown): boolean => (typeof val === "string" || Array.isArray(val)) && val.length === req;
    }
    case "min_value": {
      const req = action.requirement;
      if (typeof req === "number") return (val: unknown): boolean => typeof val === "number" && val >= req;
      if (typeof req === "bigint") return (val: unknown): boolean => typeof val === "bigint" && val >= req;
      if (typeof req === "string") return (val: unknown): boolean => typeof val === "string" && val >= req;
      return null;
    }
    case "max_value": {
      const req = action.requirement;
      if (typeof req === "number") return (val: unknown): boolean => typeof val === "number" && val <= req;
      if (typeof req === "bigint") return (val: unknown): boolean => typeof val === "bigint" && val <= req;
      if (typeof req === "string") return (val: unknown): boolean => typeof val === "string" && val <= req;
      return null;
    }
    case "check": {
      const req = action.requirement;
      if (typeof req !== "function") return null;
      const fn = req as (val: unknown) => boolean;
      return (val: unknown): boolean => Boolean(fn(val));
    }
    case "safe_integer":
      return (val: unknown): boolean => typeof val === "number" && Number.isSafeInteger(val);
    case "integer":
      return (val: unknown): boolean => typeof val === "number" && Number.isInteger(val);
    default:
      return null;
  }
}

/** Compiles a Valibot schema node into an allocation-light validator/parser, or `null` to use `v.parse`. */
function compileNode(node: ValibotNode): FastParseFn | null {
  // Check our own fast-pathed leaf schemas FIRST (they handle their internal pipe).
  const accept = node[FAST_ACCEPT];
  if (accept !== undefined) {
    return (value: unknown): unknown => (accept(value) ? value : FAST_FALLBACK);
  }

  // Piped schema: compile the base schema and chain supported validation actions.
  if (Array.isArray(node.pipe) && node.pipe.length > 0) {
    const base = compileNode(node.pipe[0]!);
    if (base === null) return null;
    const checks: ((value: unknown) => boolean)[] = [];
    for (let i = 1; i < node.pipe.length; i++) {
      const item = node.pipe[i]!;
      if (item.kind === "metadata") continue;
      if (item.kind !== "validation") return null;
      const check = compilePipeValidation(item);
      if (check === null) return null;
      checks.push(check);
    }
    if (checks.length === 0) return base;
    if (checks.length === 1) {
      const c0 = checks[0]!;
      return (value: unknown): unknown => {
        const out = base(value);
        return out !== FAST_FALLBACK && c0(out) ? out : FAST_FALLBACK;
      };
    }
    return (value: unknown): unknown => {
      const out = base(value);
      if (out === FAST_FALLBACK) return FAST_FALLBACK;
      for (let i = 0; i < checks.length; i++) {
        if (!checks[i]!(out)) return FAST_FALLBACK;
      }
      return out;
    };
  }

  switch (node.type) {
    case "literal": {
      const lit = node.literal;
      return (value: unknown): unknown => (value === lit ? value : FAST_FALLBACK);
    }
    case "string":
      return (value: unknown): unknown => (typeof value === "string" ? value : FAST_FALLBACK);
    case "boolean":
      return (value: unknown): unknown => (typeof value === "boolean" ? value : FAST_FALLBACK);
    case "number":
      return (value: unknown): unknown => (typeof value === "number" && !Number.isNaN(value) ? value : FAST_FALLBACK);
    case "null":
      return (value: unknown): unknown => (value === null ? null : FAST_FALLBACK);
    case "picklist": {
      const opts = node.options as readonly unknown[];
      if (opts.length === 2) {
        const a = opts[0];
        const b = opts[1];
        return (value: unknown): unknown => (value === a || value === b ? value : FAST_FALLBACK);
      }
      if (opts.length === 3) {
        const a = opts[0];
        const b = opts[1];
        const c = opts[2];
        return (value: unknown): unknown => (value === a || value === b || value === c ? value : FAST_FALLBACK);
      }
      if (opts.length === 4) {
        const a = opts[0];
        const b = opts[1];
        const c = opts[2];
        const d = opts[3];
        return (value: unknown): unknown =>
          value === a || value === b || value === c || value === d ? value : FAST_FALLBACK;
      }
      const set = new Set<unknown>(opts);
      return (value: unknown): unknown => (set.has(value) ? value : FAST_FALLBACK);
    }
    case "optional": {
      if (typeof node.default === "function") return null;
      const inner = compileNode(node.wrapped!);
      if (inner === null) return null;
      if (node.default !== undefined) {
        const def = node.default;
        return (value: unknown): unknown => (value === undefined ? def : inner(value));
      }
      return (value: unknown): unknown => (value === undefined ? undefined : inner(value));
    }
    case "nullish": {
      if (node.default !== undefined) return null;
      const inner = compileNode(node.wrapped!);
      if (inner === null) return null;
      return (value: unknown): unknown => (value === undefined || value === null ? value : inner(value));
    }
    case "nullable": {
      if (node.default !== undefined) return null;
      const inner = compileNode(node.wrapped!);
      if (inner === null) return null;
      return (value: unknown): unknown => (value === null ? null : inner(value));
    }
    case "array": {
      const itemFn = compileNode(node.item!);
      if (itemFn === null) return null;
      return (value: unknown): unknown => {
        if (!Array.isArray(value)) return FAST_FALLBACK;
        const len = value.length;
        const out = new Array<unknown>(len);
        for (let i = 0; i < len; i++) {
          const parsed = itemFn(value[i]);
          if (parsed === FAST_FALLBACK) return FAST_FALLBACK;
          out[i] = parsed;
        }
        return out;
      };
    }
    case "union": {
      const opts = node.options!;
      const compiled = new Array<FastParseFn>(opts.length);
      for (let i = 0; i < opts.length; i++) {
        const fn = compileNode(opts[i]!);
        if (fn === null) return null;
        compiled[i] = fn;
      }
      if (compiled.length === 2) {
        const f0 = compiled[0]!;
        const f1 = compiled[1]!;
        return (value: unknown): unknown => {
          const r0 = f0(value);
          return r0 !== FAST_FALLBACK ? r0 : f1(value);
        };
      }
      return (value: unknown): unknown => {
        for (let i = 0; i < compiled.length; i++) {
          const r = compiled[i]!(value);
          if (r !== FAST_FALLBACK) return r;
        }
        return FAST_FALLBACK;
      };
    }
    case "variant": {
      const discKey = node.key;
      const opts = node.options;
      if (typeof discKey !== "string" || !Array.isArray(opts)) return null;
      const byDisc = new Map<unknown, FastParseFn>();
      for (let i = 0; i < opts.length; i++) {
        const opt = opts[i]!;
        if (opt.type !== "object" || opt.entries === undefined) return null;
        const discEntry = opt.entries[discKey];
        if (discEntry === undefined || discEntry.type !== "literal" || discEntry.pipe !== undefined) return null;
        if (byDisc.has(discEntry.literal)) return null;
        const fn = compileNode(opt);
        if (fn === null) return null;
        byDisc.set(discEntry.literal, fn);
      }
      return (value: unknown): unknown => {
        if (typeof value !== "object" || value === null || Array.isArray(value)) return FAST_FALLBACK;
        const fn = byDisc.get((value as Record<string, unknown>)[discKey]);
        return fn !== undefined ? fn(value) : FAST_FALLBACK;
      };
    }
    case "object": {
      const entries = node.entries!;
      const keys = Object.keys(entries);
      const len = keys.length;
      // Kind codes: 0 = required, 1 = optional (no default), 2 = optional (primitive default), 3 = nullish (no default).
      const kinds = new Uint8Array(len);
      const parsers = new Array<FastParseFn>(len);
      const defaults = new Array<unknown>(len);
      for (let i = 0; i < len; i++) {
        const k = keys[i]!;
        if (k === "__proto__") return null;
        const entry = entries[k]!;
        if (entry.type === "optional" && entry.pipe === undefined && entry[FAST_ACCEPT] === undefined) {
          if (typeof entry.default === "function") return null;
          const inner = compileNode(entry.wrapped!);
          if (inner === null) return null;
          parsers[i] = inner;
          if (entry.default !== undefined) {
            kinds[i] = 2;
            defaults[i] = entry.default;
          } else {
            kinds[i] = 1;
          }
        } else if (
          entry.type === "nullish" &&
          entry.pipe === undefined &&
          entry[FAST_ACCEPT] === undefined &&
          entry.default === undefined
        ) {
          const inner = compileNode(entry.wrapped!);
          if (inner === null) return null;
          kinds[i] = 3;
          parsers[i] = inner;
        } else {
          const fn = compileNode(entry);
          if (fn === null) return null;
          kinds[i] = 0;
          parsers[i] = fn;
        }
      }
      return (value: unknown): unknown => {
        if (typeof value !== "object" || value === null || Array.isArray(value)) return FAST_FALLBACK;
        const obj = value as Record<string, unknown>;
        const out: Record<string, unknown> = {};
        for (let i = 0; i < len; i++) {
          const k = keys[i]!;
          const raw = obj[k];
          const kd = kinds[i]!;
          if (kd === 0) {
            const parsed = parsers[i]!(raw);
            if (parsed === FAST_FALLBACK || (parsed === undefined && !(k in obj))) return FAST_FALLBACK;
            out[k] = parsed;
          } else if (kd === 1) {
            if (raw !== undefined) {
              const parsed = parsers[i]!(raw);
              if (parsed === FAST_FALLBACK) return FAST_FALLBACK;
              out[k] = parsed;
            } else if (k in obj) {
              out[k] = undefined;
            }
          } else if (kd === 2) {
            if (raw === undefined) {
              out[k] = defaults[i];
            } else {
              const parsed = parsers[i]!(raw);
              if (parsed === FAST_FALLBACK) return FAST_FALLBACK;
              out[k] = parsed;
            }
          } else {
            if (raw === null) {
              out[k] = null;
            } else if (raw !== undefined) {
              const parsed = parsers[i]!(raw);
              if (parsed === FAST_FALLBACK) return FAST_FALLBACK;
              out[k] = parsed;
            } else if (k in obj) {
              out[k] = undefined;
            }
          }
        }
        return out;
      };
    }
    default:
      return null;
  }
}

/**
 * Returns true when `value` quacks like an {@linkcode AbortSignal}.
 *
 * Overloads that accept `params | signal` cannot discriminate with `instanceof AbortSignal`:
 * a signal created in another realm (iframe, worker, `vm` context) or by a polyfill fails the
 * check and would be treated as params. The structural test — a boolean `aborted` and a function
 * `addEventListener` — accepts any signal-like object regardless of its realm or prototype.
 */
export function isAbortSignal(value: unknown): value is AbortSignal {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof (value as AbortSignal).aborted === "boolean" &&
    typeof (value as AbortSignal).addEventListener === "function"
  );
}

/** Wrapper around `v.parse` that throws {@linkcode ValidationError} instead of `ValiError`. */
export function parse<const TSchema extends v.BaseSchema<unknown, unknown, v.BaseIssue<unknown>>>(
  schema: TSchema,
  input: unknown,
): v.InferOutput<TSchema> {
  let fast = FAST_PARSERS.get(schema);
  if (fast === undefined) {
    fast = compileNode(schema as unknown as ValibotNode);
    FAST_PARSERS.set(schema, fast);
  }
  if (fast !== null) {
    const result = fast(input);
    if (result !== FAST_FALLBACK) return result as v.InferOutput<TSchema>;
  }
  try {
    return v.parse(schema, input);
  } catch (error) {
    if (v.isValiError(error)) {
      throw new ValidationError(v.summarize(error.issues), { cause: error as v.ValiError<TSchema> });
    }
    throw error;
  }
}
