import * as v from "valibot";

import { ValidationError } from "./_errors.ts";

export { HyperliquidError, ValidationError } from "./_errors.ts";

/**
 * Internal symbol attached to fast-pathed leaf schemas (e.g. `UnsignedDecimal`, `Address`,
 * `UnsignedInteger`) so {@linkcode parse} can validate already-canonical values without allocating
 * Valibot dataset objects. Not re-exported from any public barrel.
 */
export const FAST_ACCEPT: unique symbol = Symbol("fastAccept");

/**
 * Internal symbol for an optional companion of {@linkcode FAST_ACCEPT}: a shortcut for common
 * non-canonical inputs (e.g. a number passed to `UnsignedDecimal`). It returns exactly the value the
 * schema's own pipe would produce, {@linkcode FAST_REJECT} when the pipe would certainly report an
 * issue, or `undefined` when unsure — the compiled pipe then decides.
 */
export const FAST_NORMALIZE: unique symbol = Symbol("fastNormalize");

/**
 * Sentinel returned by a compiled fast-parse function when it cannot decide: the input may be valid
 * or invalid, so the caller must defer to `v.parse`.
 */
const FAST_FALLBACK: unique symbol = Symbol("fastFallback");

/**
 * Sentinel returned by a compiled fast-parse function when the input is definitely invalid — `v.parse`
 * would report at least one issue. Only a definite reject lets a union move on to its next option.
 */
export const FAST_REJECT: unique symbol = Symbol("fastReject");

/**
 * A compiled fast-parse function: returns exactly what `v.parse` would return on success, or one of
 * the two sentinels. Misses are tested by identity against both sentinels: in JSC two `===` checks
 * measured cheaper on the hot path than one `typeof result === "symbol"`.
 */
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
  fallback?: unknown;
  key?: string;
  requirement?: unknown;
  operation?: (value: unknown) => unknown;
  [FAST_ACCEPT]?: (value: unknown) => boolean;
  [FAST_NORMALIZE]?: (value: unknown) => unknown;
}

/**
 * Compiles a single Valibot validation action into a predicate, or `null` if unsupported. Each
 * predicate is the negation of the action's own issue condition (see valibot's `~run`), so it passes
 * and fails on exactly the values the action does.
 */
function compilePipeValidation(action: ValibotNode): ((value: any) => boolean) | null {
  const req = action.requirement;
  switch (action.type) {
    case "min_length":
      return (val: any): boolean => !(val.length < (req as number));
    case "max_length":
      return (val: any): boolean => !(val.length > (req as number));
    case "length":
      return (val: any): boolean => val.length === req;
    case "min_value":
      return (val: any): boolean => val >= (req as number);
    case "max_value":
      return (val: any): boolean => val <= (req as number);
    case "check":
    case "safe_integer":
    case "integer": {
      if (typeof req !== "function") return null;
      const fn = req as (val: unknown) => unknown;
      return (val: any): boolean => Boolean(fn(val));
    }
    case "ip":
    case "regex": {
      // A global/sticky regex carries `lastIndex` state between calls: running it here AND in a
      // `v.parse` fallback could give different answers, so leave those to valibot.
      if (!(req instanceof RegExp) || req.global || req.sticky) return null;
      return (val: any): boolean => req.test(val);
    }
    default:
      return null;
  }
}

/**
 * Compiles a single Valibot transformation action, or `null` if unsupported. Mirrors valibot's
 * `~run`: a transformation that would add an issue returns {@linkcode FAST_REJECT}.
 */
function compilePipeTransformation(action: ValibotNode): FastParseFn | null {
  switch (action.type) {
    case "to_number":
      return (val: unknown): unknown => {
        let out: number;
        try {
          out = Number(val);
        } catch {
          return FAST_REJECT;
        }
        return Number.isNaN(out) ? FAST_REJECT : out;
      };
    case "to_string":
      return (val: unknown): unknown => {
        try {
          return String(val);
        } catch {
          return FAST_REJECT;
        }
      };
    case "parse_json": {
      const reviver = (action as { config?: { reviver?: (this: unknown, key: string, value: unknown) => unknown } })
        .config?.reviver;
      return (val: unknown): unknown => {
        let out: unknown;
        try {
          out = JSON.parse(val as string, reviver);
        } catch (error) {
          if (error instanceof Error) return FAST_REJECT;
          throw error;
        }
        return typeof out === "symbol" ? FAST_FALLBACK : out;
      };
    }
    case "stringify_json": {
      const config = (action as { config?: { replacer?: (string | number)[] | null; space?: string | number } }).config;
      const replacer = config?.replacer;
      const space = config?.space;
      return (val: unknown): unknown => {
        let out: string | undefined;
        try {
          out = JSON.stringify(val, replacer, space);
        } catch (error) {
          if (error instanceof Error) return FAST_REJECT;
          throw error;
        }
        return out === undefined ? FAST_REJECT : out;
      };
    }
    case "to_lower_case":
      return (val: unknown): unknown => (val as string).toLowerCase();
    case "transform": {
      const op = action.operation;
      if (typeof op !== "function") return null;
      return (val: unknown): unknown => {
        const out = op(val);
        // A symbol output cannot travel through the fast path's sentinel convention.
        return typeof out === "symbol" ? FAST_FALLBACK : out;
      };
    }
    default:
      return null;
  }
}

/** Compiles a piped schema: its base schema followed by each validation, transformation, or nested schema. */
function compilePipe(pipe: readonly ValibotNode[]): FastParseFn | null {
  const steps: FastParseFn[] = [];
  const base = compileNode(pipe[0]!);
  if (base === null) return null;
  steps.push(base);
  // Validation-only tails (e.g. `pipe(UnsignedDecimal, check(...))`) are the hot shape: run their
  // predicates directly instead of through one wrapper closure per step.
  const checks: ((value: unknown) => boolean)[] = [];
  let onlyValidations = true;
  for (let i = 1; i < pipe.length; i++) {
    const item = pipe[i]!;
    if (item.kind === "metadata") continue;
    if (item.kind === "schema") {
      const fn = compileNode(item);
      if (fn === null) return null;
      steps.push(fn);
      onlyValidations = false;
    } else if (item.kind === "validation") {
      const check = compilePipeValidation(item);
      if (check === null) return null;
      checks.push(check);
      steps.push((val: unknown): unknown => (check(val) ? val : FAST_REJECT));
    } else if (item.kind === "transformation") {
      onlyValidations = false;
      const fn = compilePipeTransformation(item);
      if (fn === null) return null;
      steps.push(fn);
    } else {
      return null;
    }
  }
  if (steps.length === 1) return base;
  if (onlyValidations && checks.length === 1) {
    const c0 = checks[0]!;
    return (value: unknown): unknown => {
      const out = base(value);
      return out === FAST_REJECT || out === FAST_FALLBACK || c0(out) ? out : FAST_REJECT;
    };
  }
  if (steps.length === 2) {
    const s1 = steps[1]!;
    return (value: unknown): unknown => {
      const out = base(value);
      return out === FAST_REJECT || out === FAST_FALLBACK ? out : s1(out);
    };
  }
  const len = steps.length;
  return (value: unknown): unknown => {
    let out = value;
    for (let i = 0; i < len; i++) {
      out = steps[i]!(out);
      if (out === FAST_REJECT || out === FAST_FALLBACK) return out;
    }
    return out;
  };
}

/** Compiles a Valibot schema node into an allocation-light parser, or `null` to use `v.parse`. Cached per node. */
function compileNode(node: ValibotNode): FastParseFn | null {
  let fn = FAST_PARSERS.get(node);
  if (fn === undefined) {
    fn = compileUncached(node);
    FAST_PARSERS.set(node, fn);
  }
  return fn;
}

function compileUncached(node: ValibotNode): FastParseFn | null {
  // `v.fallback` swaps issues for a fallback value inside its own `~run`; never second-guess it.
  if (node.fallback !== undefined) return null;

  // Our fast-pathed leaf schemas: already-canonical values pass with one predicate; anything else
  // runs the leaf's own pipe compiled (the same actions valibot would run, minus the datasets).
  const accept = node[FAST_ACCEPT];
  if (accept !== undefined) {
    const full = compileStructure(node);
    if (full === null) return (value: unknown): unknown => (accept(value) ? value : FAST_FALLBACK);
    const normalize = node[FAST_NORMALIZE];
    if (normalize === undefined) return (value: unknown): unknown => (accept(value) ? value : full(value));
    return (value: unknown): unknown => {
      if (accept(value)) return value;
      const out = normalize(value);
      return out !== undefined ? out : full(value);
    };
  }
  return compileStructure(node);
}

/**
 * valibot's union rule over compiled options: the first option that succeeds wins. A later option is
 * tried only once every earlier one is a definite {@linkcode FAST_REJECT}. An undecided earlier option
 * might still succeed under `v.parse` (e.g. by normalizing its input) and would then have won, so it
 * defers the whole union instead of letting a later option answer.
 */
function firstSuccess(compiled: readonly FastParseFn[]): FastParseFn {
  if (compiled.length === 2) {
    const f0 = compiled[0]!;
    const f1 = compiled[1]!;
    return (value: unknown): unknown => {
      const r0 = f0(value);
      return r0 === FAST_REJECT ? f1(value) : r0;
    };
  }
  const len = compiled.length;
  return (value: unknown): unknown => {
    for (let i = 0; i < len; i++) {
      const r = compiled[i]!(value);
      if (r !== FAST_REJECT) return r;
    }
    return FAST_REJECT;
  };
}

/**
 * Variant options that share one discriminator value. valibot keeps the first matching option's
 * result unless it is untyped, so whether a later option can win depends on the KIND of issue the
 * earlier one hit, which a compiled function does not report. The first option's success is final,
 * and all of them rejecting is a reject; a later option succeeding defers to `v.parse`.
 */
function sharedDiscriminator(compiled: readonly FastParseFn[]): FastParseFn {
  const first = compiled[0]!;
  const len = compiled.length;
  return (value: unknown): unknown => {
    const r0 = first(value);
    if (r0 !== FAST_REJECT) return r0;
    for (let i = 1; i < len; i++) {
      if (compiled[i]!(value) !== FAST_REJECT) return FAST_FALLBACK;
    }
    return FAST_REJECT;
  };
}

/** Object entry kinds, see the `object` case of {@linkcode compileStructure}. */
const KIND_REQUIRED = 0;
const KIND_OPTIONAL = 1;
const KIND_DEFAULT = 2;
const KIND_NULLISH = 3;
const KIND_OPTIONAL_GENERIC = 4;

function compileStructure(node: ValibotNode): FastParseFn | null {
  if (Array.isArray(node.pipe) && node.pipe.length > 0) return compilePipe(node.pipe);

  switch (node.type) {
    case "literal": {
      const lit = node.literal;
      // valibot compares with SameValueZero: `===` agrees except for NaN; symbols break the sentinel convention.
      if (typeof lit === "symbol" || Number.isNaN(lit)) return null;
      return (value: unknown): unknown => (value === lit ? value : FAST_REJECT);
    }
    case "string":
      return (value: unknown): unknown => (typeof value === "string" ? value : FAST_REJECT);
    case "boolean":
      return (value: unknown): unknown => (typeof value === "boolean" ? value : FAST_REJECT);
    case "number":
      return (value: unknown): unknown => (typeof value === "number" && !Number.isNaN(value) ? value : FAST_REJECT);
    case "null":
      return (value: unknown): unknown => (value === null ? null : FAST_REJECT);
    case "picklist": {
      const opts = node.options as readonly unknown[];
      // `Array.prototype.includes` is SameValueZero; `===` differs only for NaN, so NaN options use the Set.
      const hasNaN = opts.some((o) => Number.isNaN(o));
      if (opts.some((o) => typeof o === "symbol")) return null;
      if (!hasNaN && opts.length === 2) {
        const a = opts[0];
        const b = opts[1];
        return (value: unknown): unknown => (value === a || value === b ? value : FAST_REJECT);
      }
      if (!hasNaN && opts.length === 3) {
        const a = opts[0];
        const b = opts[1];
        const c = opts[2];
        return (value: unknown): unknown => (value === a || value === b || value === c ? value : FAST_REJECT);
      }
      if (!hasNaN && opts.length === 4) {
        const a = opts[0];
        const b = opts[1];
        const c = opts[2];
        const d = opts[3];
        return (value: unknown): unknown =>
          value === a || value === b || value === c || value === d ? value : FAST_REJECT;
      }
      const set = new Set<unknown>(opts);
      return (value: unknown): unknown => (set.has(value) ? value : FAST_REJECT);
    }
    case "optional": {
      if (typeof node.default === "function") return null;
      const inner = compileNode(node.wrapped!);
      if (inner === null) return null;
      if (node.default !== undefined) {
        // valibot substitutes the default and then runs it through the wrapped schema.
        const def = node.default;
        return (value: unknown): unknown => inner(value === undefined ? def : value);
      }
      return (value: unknown): unknown => (value === undefined ? undefined : inner(value));
    }
    case "nullish": {
      if (typeof node.default === "function") return null;
      const inner = compileNode(node.wrapped!);
      if (inner === null) return null;
      const def = node.default;
      if (def === undefined) {
        return (value: unknown): unknown => (value === undefined || value === null ? value : inner(value));
      }
      // A `null` default is returned as-is; any other default runs through the wrapped schema.
      if (def === null)
        return (value: unknown): unknown => (value === undefined || value === null ? null : inner(value));
      return (value: unknown): unknown => inner(value === undefined || value === null ? def : value);
    }
    case "nullable": {
      if (typeof node.default === "function") return null;
      const inner = compileNode(node.wrapped!);
      if (inner === null) return null;
      const def = node.default;
      if (def === undefined || def === null) return (value: unknown): unknown => (value === null ? null : inner(value));
      return (value: unknown): unknown => inner(value === null ? def : value);
    }
    case "never":
      return (): unknown => FAST_REJECT;
    case "tuple": {
      const items = (node as { items?: readonly ValibotNode[] }).items;
      if (!Array.isArray(items)) return null;
      const len = items.length;
      const fns = new Array<FastParseFn>(len);
      for (let i = 0; i < len; i++) {
        const fn = compileNode(items[i]!);
        if (fn === null) return null;
        fns[i] = fn;
      }
      // Like valibot's `tuple`: exactly `items.length` outputs, extra input elements dropped.
      return (value: unknown): unknown => {
        if (!Array.isArray(value)) return FAST_REJECT;
        const out = new Array<unknown>(len);
        for (let i = 0; i < len; i++) {
          const parsed = fns[i]!(value[i]);
          if (parsed === FAST_REJECT || parsed === FAST_FALLBACK) return parsed;
          out[i] = parsed;
        }
        return out;
      };
    }
    case "array": {
      const itemFn = compileNode(node.item!);
      if (itemFn === null) return null;
      return (value: unknown): unknown => {
        if (!Array.isArray(value)) return FAST_REJECT;
        const len = value.length;
        const out = new Array<unknown>(len);
        for (let i = 0; i < len; i++) {
          const parsed = itemFn(value[i]);
          if (parsed === FAST_REJECT || parsed === FAST_FALLBACK) return parsed;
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
      return firstSuccess(compiled);
    }
    case "variant": {
      const discKey = node.key;
      const opts = node.options;
      if (typeof discKey !== "string" || !Array.isArray(opts)) return null;
      const groups = new Map<unknown, FastParseFn[]>();
      for (let i = 0; i < opts.length; i++) {
        const opt = opts[i]!;
        if (opt.type !== "object" || opt.entries === undefined) return null;
        const discEntry = opt.entries[discKey];
        if (discEntry === undefined || discEntry.type !== "literal" || discEntry.pipe !== undefined) return null;
        // A missing key reads as `undefined` here but never matches in valibot; keep them apart.
        const lit = discEntry.literal;
        if (lit === undefined || typeof lit === "symbol" || Number.isNaN(lit)) return null;
        const fn = compileNode(opt);
        if (fn === null) return null;
        const group = groups.get(lit);
        if (group === undefined) groups.set(lit, [fn]);
        else group.push(fn);
      }
      const byDisc = new Map<unknown, FastParseFn>();
      for (const [lit, fns] of groups) byDisc.set(lit, fns.length === 1 ? fns[0]! : sharedDiscriminator(fns));
      return (value: unknown): unknown => {
        if (typeof value !== "object" || value === null) return FAST_REJECT;
        // No option has this discriminator, so valibot reports an issue: a definite reject.
        const fn = byDisc.get((value as Record<string, unknown>)[discKey]);
        return fn !== undefined ? fn(value) : FAST_REJECT;
      };
    }
    case "object": {
      const entries = node.entries!;
      const keys = Object.keys(entries);
      const len = keys.length;
      // KIND_REQUIRED: a missing key is an issue. KIND_OPTIONAL / KIND_NULLISH: plain optional /
      // nullish without default, compiled as their wrapped schema. KIND_DEFAULT: optional with a
      // primitive default — a missing or undefined value becomes the default, which still runs
      // through the schema. KIND_OPTIONAL_GENERIC: any other optional-typed entry (e.g. piped).
      const kinds = new Uint8Array(len);
      const parsers = new Array<FastParseFn>(len);
      const defaults = new Array<unknown>(len);
      let allRequired = true;
      for (let i = 0; i < len; i++) {
        const k = keys[i]!;
        if (k === "__proto__") return null;
        const entry = entries[k]!;
        const optionalLike = entry.type === "optional" || entry.type === "nullish" || entry.type === "exact_optional";
        const plain = entry.pipe === undefined && entry[FAST_ACCEPT] === undefined && entry.fallback === undefined;
        if (!optionalLike) {
          const fn = compileNode(entry);
          if (fn === null) return null;
          kinds[i] = KIND_REQUIRED;
          parsers[i] = fn;
        } else if (typeof entry.default === "function") {
          return null;
        } else if (entry.default !== undefined) {
          const fn = plain && entry.type === "optional" ? compileNode(entry.wrapped!) : compileNode(entry);
          if (fn === null) return null;
          allRequired = false;
          kinds[i] = KIND_DEFAULT;
          parsers[i] = fn;
          defaults[i] = entry.default;
        } else if (plain && (entry.type === "optional" || entry.type === "nullish")) {
          const inner = compileNode(entry.wrapped!);
          if (inner === null) return null;
          allRequired = false;
          kinds[i] = entry.type === "optional" ? KIND_OPTIONAL : KIND_NULLISH;
          parsers[i] = inner;
        } else {
          const fn = compileNode(entry);
          if (fn === null) return null;
          allRequired = false;
          kinds[i] = KIND_OPTIONAL_GENERIC;
          parsers[i] = fn;
        }
      }
      if (allRequired) {
        if (len === 1) {
          const k0 = keys[0]!;
          const p0 = parsers[0]!;
          return (value: unknown): unknown => {
            if (typeof value !== "object" || value === null) return FAST_REJECT;
            if (Array.isArray(value)) return FAST_FALLBACK;
            const obj = value as Record<string, unknown>;
            const raw0 = obj[k0];
            if (raw0 === undefined && !(k0 in obj)) return FAST_REJECT;
            const parsed0 = p0(raw0);
            if (parsed0 === FAST_REJECT || parsed0 === FAST_FALLBACK) return parsed0;
            return { [k0]: parsed0 };
          };
        }
        return (value: unknown): unknown => {
          if (typeof value !== "object" || value === null) return FAST_REJECT;
          if (Array.isArray(value)) return FAST_FALLBACK;
          const obj = value as Record<string, unknown>;
          const out: Record<string, unknown> = {};
          for (let i = 0; i < len; i++) {
            const k = keys[i]!;
            const raw = obj[k];
            if (raw === undefined && !(k in obj)) return FAST_REJECT;
            const parsed = parsers[i]!(raw);
            if (parsed === FAST_REJECT || parsed === FAST_FALLBACK) return parsed;
            out[k] = parsed;
          }
          return out;
        };
      }
      return (value: unknown): unknown => {
        if (typeof value !== "object" || value === null) return FAST_REJECT;
        // valibot also walks arrays as objects; rare enough to leave to it.
        if (Array.isArray(value)) return FAST_FALLBACK;
        const obj = value as Record<string, unknown>;
        const out: Record<string, unknown> = {};
        for (let i = 0; i < len; i++) {
          const k = keys[i]!;
          const raw = obj[k];
          const kd = kinds[i]!;
          let parsed: unknown;
          if (kd === KIND_REQUIRED) {
            if (raw === undefined && !(k in obj)) return FAST_REJECT;
            parsed = parsers[i]!(raw);
          } else if (raw === undefined) {
            if (kd === KIND_DEFAULT) {
              parsed = parsers[i]!(defaults[i]);
            } else if (!(k in obj)) {
              continue; // optional without default: key stays absent
            } else if (kd === KIND_OPTIONAL || kd === KIND_NULLISH) {
              parsed = undefined;
            } else {
              parsed = parsers[i]!(undefined);
            }
          } else if (raw === null && kd === KIND_NULLISH) {
            parsed = null;
          } else {
            parsed = parsers[i]!(raw);
          }
          if (parsed === FAST_REJECT || parsed === FAST_FALLBACK) return parsed;
          out[k] = parsed;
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

/**
 * Runs only the compiled fast path of {@linkcode parse} and reports what it decided. Test hook for
 * the differential fuzzer: `ok` must equal `v.parse`'s output, `reject` must only occur where
 * `v.parse` throws, `fallback` means "undecided", `uncompiled` means the schema never takes it.
 *
 * @param schema The schema to parse with.
 * @param input The value to parse.
 * @return The fast path's decision.
 */
export function fastParseOutcome(
  schema: v.GenericSchema,
  input: unknown,
): { kind: "ok"; value: unknown } | { kind: "reject" | "fallback" | "uncompiled" } {
  const fast = compileNode(schema as unknown as ValibotNode);
  if (fast === null) return { kind: "uncompiled" };
  const result = fast(input);
  if (result === FAST_REJECT) return { kind: "reject" };
  if (result === FAST_FALLBACK) return { kind: "fallback" };
  return { kind: "ok", value: result };
}

/** Wrapper around `v.parse` that throws {@linkcode ValidationError} instead of `ValiError`. */
export function parse<const TSchema extends v.BaseSchema<unknown, unknown, v.BaseIssue<unknown>>>(
  schema: TSchema,
  input: unknown,
): v.InferOutput<TSchema> {
  const fast = compileNode(schema as unknown as ValibotNode);
  if (fast !== null) {
    let result: unknown;
    try {
      result = fast(input);
    } catch {
      // Whatever threw will throw (or be reported) the same way under `v.parse`.
      result = FAST_FALLBACK;
    }
    if (result !== FAST_REJECT && result !== FAST_FALLBACK) return result as v.InferOutput<TSchema>;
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
