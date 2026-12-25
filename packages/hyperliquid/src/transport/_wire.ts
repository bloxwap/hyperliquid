/** JSON fragment reuse for SDK-owned bulk actions. Never inspect unregistered caller inputs. @module */

interface ActionEntry {
  bulk: boolean;
  json?: string;
  weight?: number;
}
const actions = new WeakMap<object, ActionEntry>();
const validatedActions = new WeakSet<object>();
const requests = new WeakMap<object, { action: Record<string, unknown>; signature: object; entry: ActionEntry }>();
const directRequests = new WeakMap<object, { action: Record<string, unknown>; transport: object }>();
/** Optional billing result, populated when a trusted SDK envelope skips wire re-parsing. */
export interface ExchangeWireWeight {
  weight?: number;
  type?: string;
}

const keys = new Set(["action", "signature", "nonce", "vaultAddress", "expiresAfter"]);

/**
 * Register a recursively copied/frozen builder payload. Every immutable action can skip
 * rate-limit wire re-parsing; actions with a bulk array (`>= 8` elements) also reuse their
 * serialized JSON fragment across submissions.
 * @param action The SDK-owned immutable action.
 */
export function registerImmutableWireAction(action: Readonly<Record<string, unknown>>): void {
  let bulk = false;
  for (const key in action) {
    if (!Object.hasOwn(action, key)) continue;
    const value = action[key];
    if (Array.isArray(value) && value.length >= 8) {
      bulk = true;
      break;
    }
  }
  actions.set(action, { bulk });
}

/**
 * Register an action freshly constructed by SDK schema validation (`buildAction` without
 * `skipValidation`), so a direct `HttpTransport` submission can compute its rate-limit weight
 * without re-parsing the serialized JSON body. Never call on unvalidated caller inputs.
 * @param action The freshly validated SDK-owned action object.
 */
export function registerValidatedWireAction(action: unknown): void {
  if (action !== null && typeof action === "object") validatedActions.add(action);
}

/** Whether `action` was freshly constructed by SDK schema validation. */
export function isValidatedWireAction(action: unknown): boolean {
  return action !== null && typeof action === "object" && validatedActions.has(action);
}

/**
 * Register an envelope constructed by the execution shell, without freezing or changing it.
 * The serializer rechecks its descriptors and action identity because prepared requests and
 * custom transports may mutate it later. Arbitrary public transport inputs remain unregistered.
 * @param request The shell's plain request object.
 * @param action The action the shell put into it.
 * @param transport Optional target transport for direct one-shot billing without wire re-parse.
 */
export function registerExchangeWireRequest(request: object, action: unknown, transport?: object): void {
  if (action === null || typeof action !== "object") return;
  const recordAction = action as Record<string, unknown>;
  const entry = actions.get(recordAction);
  if (entry) {
    // The execution shell supplies the fresh, plain r/s/v object returned by the signer.
    const signature = Object.getOwnPropertyDescriptor(request, "signature")?.value;
    if (signature === null || typeof signature !== "object") return;
    requests.set(request, { action: recordAction, signature, entry });
    return;
  }
  if (transport !== undefined && validatedActions.has(recordAction)) {
    directRequests.set(request, { action: recordAction, transport });
  }
}

/**
 * Computes conservative exchange weight for a trusted SDK-owned action, taking an O(1) fast path
 * for known flat-item batch actions whose items cannot contain nested arrays.
 */
function trustedActionWeight(action: Record<string, unknown>): number {
  const inner = unwrapMultiSigAction(action);
  const type = inner.type;
  if (type === "order" && Array.isArray(inner.orders)) return 1 + Math.floor(inner.orders.length / 40);
  if ((type === "cancel" || type === "cancelByCloid") && Array.isArray(inner.cancels)) {
    return 1 + Math.floor(inner.cancels.length / 40);
  }
  if (type === "batchModify" && Array.isArray(inner.modifies)) return 1 + Math.floor(inner.modifies.length / 40);
  return 1 + Math.floor(maxArrayLength(inner) / 40);
}

/**
 * Populates billing weight/type for a one-shot direct `ExchangeClient` → `HttpTransport` request
 * without re-parsing the serialized JSON wire string. Declines if the request passed through a
 * different transport wrapper, was mutated, or sees prototype `toJSON` hooks.
 */
export function directExchangeBilling(payload: unknown, transport: object, billing: ExchangeWireWeight): boolean {
  if (payload === null || typeof payload !== "object") return false;
  const record = directRequests.get(payload);
  if (record === undefined || record.transport !== transport) return false;
  directRequests.delete(payload);
  if (Object.getPrototypeOf(payload) !== Object.prototype || "toJSON" in payload || "toJSON" in Array.prototype) {
    return false;
  }
  const actionDescriptor = Object.getOwnPropertyDescriptor(payload, "action");
  if (actionDescriptor?.value !== record.action) return false;
  billing.weight = trustedActionWeight(record.action);
  billing.type = typeof record.action.type === "string" ? record.action.type : undefined;
  return true;
}

/**
 * Serialize a registered bulk envelope, or decline without invoking any caller getter/toJSON.
 * Metadata and signatures are serialized fresh, keeping their nested toJSON key arguments.
 * The action fragment is safe to reuse because its entire tree is SDK-owned plain data.
 * Prototype toJSON hooks invalidate this optimization, including hooks on nested arrays.
 *
 * @param payload The exchange request to inspect.
 * @param billing Optional weight hint for rate-limited HTTP requests.
 * @return Its exact native JSON form, or undefined to request normal JSON.stringify.
 */
export function exchangeWireJSON(payload: unknown, billing?: ExchangeWireWeight): string | undefined {
  if (billing !== undefined) {
    billing.weight = undefined;
    billing.type = undefined;
  }
  if (payload === null || typeof payload !== "object") return undefined;
  const record = requests.get(payload);
  if (record === undefined) return undefined;
  if (!record.entry.bulk && billing === undefined) return undefined;
  if (Object.getPrototypeOf(payload) !== Object.prototype || "toJSON" in payload || "toJSON" in Array.prototype)
    return undefined;
  const names = Object.keys(payload);
  if (names[0] !== "action") return undefined;
  const actionDescriptor = Object.getOwnPropertyDescriptor(payload, "action");
  if (actionDescriptor?.value !== record.action) return undefined;
  if (!record.entry.bulk) {
    // Non-bulk immutable actions keep native JSON.stringify (faster than fragment assembly),
    // while still supplying cached rate-limit weight without re-parsing the wire body.
    billing!.weight = record.entry.weight ??= 1 + Math.floor(maxArrayLength(unwrapMultiSigAction(record.action)) / 40);
    billing!.type = typeof record.action.type === "string" ? record.action.type : undefined;
    return undefined;
  }
  const signatureDescriptor = Object.getOwnPropertyDescriptor(payload, "signature");
  if (signatureDescriptor?.value !== record.signature) return undefined;
  const signature = record.signature;
  if (Object.getPrototypeOf(signature) !== Object.prototype || "toJSON" in signature) return undefined;
  const sigNames = Object.keys(signature);
  for (let i = 0; i < sigNames.length; i++) {
    const descriptor = Object.getOwnPropertyDescriptor(signature, sigNames[i]!);
    // An accessor or an object could run code during serialization that mutates a later
    // envelope field. Decline before invoking it, preserving native read order exactly.
    if (
      descriptor === undefined ||
      !("value" in descriptor) ||
      (descriptor.value !== null && typeof descriptor.value === "object") ||
      typeof descriptor.value === "function" ||
      typeof descriptor.value === "bigint"
    )
      return undefined;
  }
  const metadata: Record<string, unknown> = {};
  for (let i = 0; i < names.length; i++) {
    const name = names[i]!;
    if (!keys.has(name)) return undefined;
    const descriptor =
      name === "action"
        ? actionDescriptor
        : name === "signature"
          ? signatureDescriptor
          : Object.getOwnPropertyDescriptor(payload, name);
    if (descriptor === undefined || !("value" in descriptor)) return undefined;
    if (name !== "action") {
      if (
        name !== "signature" &&
        descriptor.value !== null &&
        (typeof descriptor.value === "object" ||
          typeof descriptor.value === "function" ||
          typeof descriptor.value === "bigint")
      )
        return undefined;
      metadata[name] = descriptor.value;
    }
  }
  // Both serializers operate on plain, data-only roots with no inherited toJSON.
  // Native JSON still handles escaping, omission, non-finite numbers, and signature fields.
  const actionJSON = (record.entry.json ??= JSON.stringify(record.action));
  const metadataJSON = JSON.stringify(metadata);
  if (billing !== undefined) {
    // The serializer proved that the entire immutable tree is owned plain data. Walk
    // it once, preserving the no-parse fast path, and reuse its weight with the fragment.
    billing.weight = record.entry.weight ??= 1 + Math.floor(maxArrayLength(unwrapMultiSigAction(record.action)) / 40);
    billing.type = typeof record.action.type === "string" ? record.action.type : undefined;
  }
  return metadataJSON === "{}" ? `{"action":${actionJSON}}` : `{"action":${actionJSON},${metadataJSON.slice(1)}`;
}

/**
 * Exchange weight: `1 + floor(batchLength / 40)`, where the docs define `batchLength` as "the
 * length of the array in the action" (a batched order request is their example). The confirmed
 * batch arrays are `orders` (order), `cancels` (cancel / cancelByCloid) and `modifies`
 * (batchModify), but the docs never close the set, so the batch length here is the LONGEST array
 * found anywhere in the action at any depth — which also bills the deployer arrays (`spotDeploy`
 * genesis tuples, `perpDeploy` setter lists) and any future batch action. Over-billing only
 * throttles the client harder while under-billing risks the server limit (429s, ultimately an IP
 * ban), so the max is the conservative reading. Actions without arrays — or with only short ones
 * (`< 40` entries: fixed tuples, a single `twap` object carries no array at all,
 * `convertToMultiSigUser`'s wire-stringified `signers`) — cost the documented minimum of 1.
 *
 * @param payload The parsed wire request, or a guarded SDK-owned envelope.
 * @return Its conservative pre-send weight.
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/rate-limits-and-user-limits
 */
export function exchangeWeight(payload: unknown): number {
  const action = exchangeAction(payload);
  if (action === undefined) return 1;
  return 1 + Math.floor(maxArrayLength(action) / 40);
}

/** The length of the longest array found in `value` at any depth (0 when there is none). */
function maxArrayLength(value: unknown): number {
  let max = 0;
  const stack: unknown[] = [value];
  const seen = new WeakSet<object>();
  while (stack.length > 0) {
    const cur = stack.pop();
    if (Array.isArray(cur)) {
      if (seen.has(cur)) continue;
      seen.add(cur);
      if (cur.length > max) max = cur.length;
      for (let i = 0; i < cur.length; i++) stack.push(cur[i]);
    } else if (isRecord(cur)) {
      if (seen.has(cur)) continue;
      seen.add(cur);
      for (const key in cur) {
        if (Object.hasOwn(cur, key)) stack.push(cur[key]);
      }
    }
  }
  return max;
}

/**
 * The action carrying the batch: the payload's `action`, unwrapped one level for multi-sig.
 * Unwrapping also keeps the wrapper's `signatures` array — authentication material, not batch
 * items — out of the billing walk.
 */
function exchangeAction(payload: unknown): Record<string, unknown> | undefined {
  if (!isRecord(payload) || !isRecord(payload.action)) return undefined;
  return unwrapMultiSigAction(payload.action);
}

/**
 * Unwraps a multi-sig action one level: `{ type: "multiSig", signatures, payload: { ..., action } }`
 * yields the wrapped action; anything else is returned as-is.
 */
function unwrapMultiSigAction(action: Record<string, unknown>): Record<string, unknown> {
  if (action.type === "multiSig" && isRecord(action.payload) && isRecord(action.payload.action)) {
    return action.payload.action;
  }
  return action;
}

/** True when `value` is a non-null object. */
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}
