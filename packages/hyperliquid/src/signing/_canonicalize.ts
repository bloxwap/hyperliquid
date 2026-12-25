/**
 * Schema-driven key canonicalization for Hyperliquid action objects.
 * @module
 */

import type { GenericSchema } from "valibot";
import { HyperliquidError } from "../_errors.ts";

/** Thrown when canonicalization fails due to schema/data key mismatch. */
export class CanonicalizeError extends HyperliquidError {
  constructor(message: string) {
    super(message);
    this.name = "CanonicalizeError";
  }
}

/**
 * Recursively rebuilds a value with object keys in schema-definition order.
 *
 * Subtrees already in schema order are returned by reference instead of being rebuilt, so
 * `canonicalize` over `v.parse` output — which valibot emits in schema-entry order — is a
 * verification walk with no allocation. The result may therefore alias the input; every exchange
 * method feeds it `parse` output that is never mutated afterwards.
 *
 * @param schema A valibot schema defining the canonical key order.
 * @param value The value whose keys should be reordered.
 * @return A value with keys in schema-definition order (the input itself when already canonical).
 *
 * @throws {CanonicalizeError} If keys in data don't match the schema.
 *
 * @example
 * ```ts
 * import { canonicalize } from "@bloxwap/hyperliquid/signing";
 * import { CancelRequest } from "@bloxwap/hyperliquid/api/exchange";
 *
 * const action = canonicalize(CancelRequest.entries.action, {
 *   type: "cancel",
 *   cancels: [{ a: 0, o: 12345 }],
 * });
 * ```
 */
export function canonicalize<T>(schema: GenericSchema, value: T): T {
  return walk(schema, value) as T;
}

// ============================================================
// Internal schema interface
// ============================================================

interface SchemaNode {
  readonly type: string;
  readonly entries?: Record<string, SchemaNode>;
  readonly wrapped?: SchemaNode;
  readonly item?: SchemaNode;
  readonly items?: readonly SchemaNode[];
  readonly key?: string;
  readonly options?: readonly SchemaNode[];
  readonly literal?: unknown;
}

// ============================================================
// Compiled per-schema plans (weakly cached)
// ============================================================
//
// Plans are keyed on a schema's `entries` object or `options` array, so they are only sound while
// those containers do not change. Instead of re-validating a fingerprint on every walk (measured
// at ~40% of a single-order `canonicalize`), each container is frozen when its plan is first
// built: a later mutation of a runtime-built schema — a key added, removed or replaced, an option
// pushed or swapped — then throws a `TypeError` at the mutation site (strict mode) or is ignored
// (sloppy mode), and in both cases valibot and the cached plan keep seeing the same schema. Neither
// valibot nor this SDK writes to `entries`/`options` after construction. A container that cannot
// be frozen (e.g. a proxy that refuses) gets an uncached plan per walk. Schema NODES themselves
// are not frozen and are assumed immutable, as valibot treats them: rewriting a node's own fields
// in place (`node.type`, `node.wrapped`, …) after first use is not supported.

interface ObjectPlan {
  readonly keys: readonly string[];
  readonly schemas: readonly SchemaNode[];
  readonly required: readonly boolean[];
  readonly needsWalk: readonly boolean[];
  readonly keyIndex: Map<string, number>;
}

const objectPlanCache = new WeakMap<Record<string, SchemaNode>, ObjectPlan>();
const variantIndexCache = new WeakMap<
  readonly SchemaNode[],
  Map<string, Map<unknown, SchemaNode | readonly SchemaNode[]>>
>();
const unionPlanCache = new WeakMap<readonly SchemaNode[], readonly (ObjectPlan | null)[]>();

function isOptionalType(t: string): boolean {
  return t === "optional" || t === "nullable" || t === "nullish";
}

/** True when a schema node can ever inspect or transform a value during canonicalization. */
function schemaNeedsWalk(schema: SchemaNode): boolean {
  let node: SchemaNode = schema;
  while (isOptionalType(node.type)) {
    node = node.wrapped!;
  }
  const t = node.type;
  return t === "object" || t === "array" || t === "tuple" || t === "variant" || t === "union";
}

/** Freezes a plan's source container; `false` when it refuses (the plan must then not be cached). */
function freezeContainer(container: object): boolean {
  try {
    Object.freeze(container);
    return Object.isFrozen(container);
  } catch {
    return false;
  }
}

function getObjectPlan(entries: Record<string, SchemaNode>): ObjectPlan {
  let plan = objectPlanCache.get(entries);
  if (plan === undefined) {
    const cacheable = freezeContainer(entries);
    const keys = Object.keys(entries);
    const len = keys.length;
    const schemas: SchemaNode[] = new Array(len);
    const required: boolean[] = new Array(len);
    const needsWalk: boolean[] = new Array(len);
    const keyIndex = new Map<string, number>();
    for (let i = 0; i < len; i++) {
      const key = keys[i];
      const child = entries[key];
      schemas[i] = child;
      required[i] = !isOptionalType(child.type);
      needsWalk[i] = schemaNeedsWalk(child);
      keyIndex.set(key, i);
    }
    plan = { keys, schemas, required, needsWalk, keyIndex };
    if (cacheable) objectPlanCache.set(entries, plan);
  }
  return plan;
}

function getVariantIndex(
  discriminatorKey: string,
  options: readonly SchemaNode[],
): Map<unknown, SchemaNode | readonly SchemaNode[]> {
  let byKey = variantIndexCache.get(options);
  let cacheable = true;
  if (byKey === undefined) {
    byKey = new Map();
    cacheable = freezeContainer(options);
    // The index also reads each option's `entries` (the discriminator literal).
    for (let i = 0; cacheable && i < options.length; i++) {
      const entries = options[i].entries;
      if (entries !== undefined) cacheable = freezeContainer(entries);
    }
    if (cacheable) variantIndexCache.set(options, byKey);
  }
  let index = byKey.get(discriminatorKey);
  if (index === undefined) {
    index = new Map();
    for (let i = 0; i < options.length; i++) {
      const option = options[i];
      if (option.type === "object" && option.entries && Object.hasOwn(option.entries, discriminatorKey)) {
        const keySchema = option.entries[discriminatorKey];
        if (keySchema.type === "literal") {
          const lit = keySchema.literal;
          const prev = index.get(lit);
          if (prev === undefined) {
            index.set(lit, option);
          } else if (Array.isArray(prev)) {
            (prev as SchemaNode[]).push(option);
          } else {
            index.set(lit, [prev as SchemaNode, option]);
          }
        }
      }
    }
    byKey.set(discriminatorKey, index);
  }
  return index;
}

function getUnionPlans(options: readonly SchemaNode[]): readonly (ObjectPlan | null)[] {
  let plans = unionPlanCache.get(options);
  if (plans === undefined) {
    const cacheable = freezeContainer(options);
    const len = options.length;
    const built: (ObjectPlan | null)[] = new Array(len);
    for (let i = 0; i < len; i++) {
      const option = options[i];
      built[i] = option.type === "object" && option.entries ? getObjectPlan(option.entries) : null;
    }
    plans = built;
    // Each option's own plan freezes its `entries`; an uncacheable one is rebuilt per walk anyway,
    // so the union may cache plans only when every object option's plan was itself cached.
    if (cacheable && built.every((plan, i) => plan === null || objectPlanCache.get(options[i].entries!) === plan)) {
      unionPlanCache.set(options, plans);
    }
  }
  return plans;
}

// ============================================================
// Single-pass recursive walker
// ============================================================

function walk(schema: SchemaNode, value: unknown): unknown {
  let node = schema;
  let t = node.type;

  // Unwrap optional / nullable / nullish without extra stack frames
  while (t === "optional" || t === "nullable" || t === "nullish") {
    if (value === null || value === undefined) return value;
    node = node.wrapped!;
    t = node.type;
  }

  // Object → single-pass verification + walk; rebuild only when keys are out of order,
  // inherited, missing, unknown, or a child was rebuilt.
  if (t === "object" && isRecord(value)) {
    return walkObject(getObjectPlan(node.entries!), value);
  }

  // Array → single-pass walk with lazy copy-on-change
  if (t === "array" && Array.isArray(value)) {
    const itemSchema = node.item!;
    if (!schemaNeedsWalk(itemSchema)) return value;
    const len = value.length;
    let out: unknown[] | undefined;
    for (let i = 0; i < len; i++) {
      if (!(i in value)) continue;
      const item = value[i];
      const walked = walk(itemSchema, item);
      if (out !== undefined) {
        out[i] = walked;
      } else if (walked !== item) {
        out = value.slice();
        out[i] = walked;
      }
    }
    return out ?? value;
  }

  // Tuple → single-pass walk by index with lazy copy-on-change
  if (t === "tuple" && Array.isArray(value)) {
    const items = node.items!;
    const len = value.length;
    if (len > items.length) {
      // Preserve exact `TypeError` surface for over-long tuples
      return value.map((item, i) => walk(items[i], item));
    }
    let out: unknown[] | undefined;
    for (let i = 0; i < len; i++) {
      if (!(i in value)) continue;
      const item = value[i];
      const walked = walk(items[i], item);
      if (out !== undefined) {
        out[i] = walked;
      } else if (walked !== item) {
        out = value.slice();
        out[i] = walked;
      }
    }
    return out ?? value;
  }

  // Variant → O(1) discriminator lookup + structural fallback
  if (t === "variant" && isRecord(value)) {
    const option = matchVariantOption(node.key!, node.options!, value);
    if (option) return walk(option, value);
    let rendered: string;
    try {
      rendered = JSON.stringify(value[node.key!]);
    } catch {
      rendered = String(value[node.key!]);
    }
    throw new CanonicalizeError(`No variant option matches data (discriminator "${node.key}" = ${rendered})`);
  }

  // Union → structural match with cached option plans
  if (t === "union" && isRecord(value)) {
    const option = matchByStructure(node.options!, value);
    if (option) return walk(option, value);
    return value;
  }

  // Primitives, literals, picklists, enums → return as-is
  return value;
}

/**
 * Single-pass canonical check + recursive walk for an object node.
 *
 * When every key is an own property already in schema order, no required key is omitted, no
 * undeclared key is present, and every nested child returns itself unchanged, returns `value`
 * directly with zero allocations. Otherwise delegates to {@linkcode reorderObject} so reordering
 * and error reporting match the reference implementation identically.
 */
function walkObject(plan: ObjectPlan, value: Record<string, unknown>): Record<string, unknown> {
  const { keys, schemas, required, needsWalk, keyIndex } = plan;
  const len = keys.length;
  let position = 0;
  // Whether the scan jumped over (optional) schema keys: those indices were never visited, so a
  // rebuild cannot assume a value it finds there (e.g. an own key that comes later in the data) is
  // canonical.
  let skipped = false;

  for (const key in value) {
    if (!Object.hasOwn(value, key)) return reorderObject(plan, value);
    let idx: number;
    if (position < len && keys[position] === key) {
      idx = position;
      position++;
    } else {
      const mapped = keyIndex.get(key);
      if (mapped === undefined || mapped < position) return reorderObject(plan, value);
      for (let p = position; p < mapped; p++) {
        if (required[p]) return reorderObject(plan, value);
      }
      skipped = true;
      idx = mapped;
      position = mapped + 1;
    }
    if (needsWalk[idx]) {
      const orig = value[key];
      const walked = walk(schemas[idx], orig);
      if (walked !== orig) return reorderObjectWithWalked(plan, value, idx, walked, skipped);
    }
  }

  for (let p = position; p < len; p++) {
    if (required[p]) return reorderObject(plan, value);
  }
  return value;
}

/**
 * Rebuilds an object whose keys up through `changedIdx` were scanned by {@linkcode walkObject}:
 * every key it VISITED before `changedIdx` was an own key in schema order whose child came back
 * unchanged, so those values are copied without a second walk.
 *
 * When the scan jumped over optional keys (`skipped`), a value found at one of those earlier
 * indices — an own key appearing later in the data, or an inherited one — was never walked, so
 * earlier walkable keys are walked here exactly as {@linkcode reorderObject} would (re-walking a
 * visited canonical child returns it unchanged). Copying such a value unwalked would keep its
 * nested keys in their original, non-canonical order.
 */
function reorderObjectWithWalked(
  plan: ObjectPlan,
  value: Record<string, unknown>,
  changedIdx: number,
  changedVal: unknown,
  skipped: boolean,
): Record<string, unknown> {
  const { keys, schemas, required, needsWalk, keyIndex } = plan;
  // Still verify any remaining keys after `changedIdx` aren't undeclared.
  for (const key in value) {
    if (!keyIndex.has(key)) {
      throw new CanonicalizeError(`Key "${key}" exists in data but not in schema`);
    }
  }
  const len = keys.length;
  const result: Record<string, unknown> = {};
  for (let i = 0; i < len; i++) {
    const key = keys[i];
    if (i < changedIdx) {
      if (key in value) result[key] = skipped && needsWalk[i] ? walk(schemas[i], value[key]) : value[key];
    } else if (i === changedIdx) {
      result[key] = changedVal;
    } else if (key in value) {
      result[key] = needsWalk[i] ? walk(schemas[i], value[key]) : value[key];
    } else if (required[i]) {
      throw new CanonicalizeError(`Required key "${key}" exists in schema but not in data`);
    }
  }
  return result;
}

// ============================================================
// Helpers
// ============================================================

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function reorderObject(plan: ObjectPlan, value: Record<string, unknown>): Record<string, unknown> {
  const { keys, schemas, required, needsWalk, keyIndex } = plan;
  // --- Reject extra keys not in schema ---------------------
  for (const key in value) {
    if (!keyIndex.has(key)) {
      throw new CanonicalizeError(`Key "${key}" exists in data but not in schema`);
    }
  }

  // --- Build reordered result (missing required keys are detected in the same pass)
  const len = keys.length;
  const result: Record<string, unknown> = {};
  for (let i = 0; i < len; i++) {
    const key = keys[i];
    if (key in value) {
      result[key] = needsWalk[i] ? walk(schemas[i], value[key]) : value[key];
    } else if (required[i]) {
      throw new CanonicalizeError(`Required key "${key}" exists in schema but not in data`);
    }
  }
  return result;
}

function matchVariantOption(
  discriminatorKey: string,
  options: readonly SchemaNode[],
  value: Record<string, unknown>,
): SchemaNode | undefined {
  const match = getVariantIndex(discriminatorKey, options).get(value[discriminatorKey]);
  if (match === undefined) return undefined;
  if (!Array.isArray(match)) return match as SchemaNode;
  return matchByStructure(match as readonly SchemaNode[], value);
}

function matchByStructure(options: readonly SchemaNode[], value: Record<string, unknown>): SchemaNode | undefined {
  const plans = getUnionPlans(options);
  for (let o = 0; o < plans.length; o++) {
    const plan = plans[o];
    if (plan === null) continue;

    // Every data key must be declared in the option (`keyIndex` only holds own schema keys).
    let allKnown = true;
    for (const key in value) {
      if (!plan.keyIndex.has(key)) {
        allKnown = false;
        break;
      }
    }
    if (!allKnown) continue;

    // Every required option key must be present in data
    const { keys, required } = plan;
    let allRequired = true;
    for (let i = 0; i < keys.length; i++) {
      if (required[i] && !(keys[i] in value)) {
        allRequired = false;
        break;
      }
    }
    if (allRequired) return options[o];
  }

  return undefined;
}
