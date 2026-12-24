/**
 * Common execution shell shared by L1 and user-signed Exchange API actions.
 * @module
 */

import { HyperliquidError } from "../../../../_base.ts";
import { getWalletAddressSync, type Signature } from "../../../../signing/_abstractWallet.ts";
import { getWalletAddress } from "../../../../signing/_privateKeyWallet.ts";
import { race } from "../../../../transport/_abort.ts";
import { registerExchangeWireRequest } from "../../../../transport/_wire.ts";
import type { ExchangeConfig } from "./_config.ts";
import { admitBounded, assertDetachedAllowed, assertOrderedAllowed, reserveDispatch } from "./_dispatch.ts";
import { assertSuccessResponse } from "./errors.ts";
import { globalNonceManager } from "./_nonce.ts";
import { isLocked, withLock } from "./_semaphore.ts";
import { actionClock, assertExpiresAfterTimestamp, assertNonceTimestamp } from "./_timestamp.ts";
import { configWallet } from "./_wallet.ts";

/** Result returned by the {@linkcode executeWithShell} `build` callback. */
export interface BuildResult {
  /** The final action to send (post-signing). Shape is opaque to the shell — passed through to the transport. */
  action: unknown;
  /** The signature to send. */
  signature: Signature;
  /** Optional extra fields to merge into the request payload (e.g., `vaultAddress`, `expiresAfter`). */
  extras?: Record<string, unknown>;
}

/**
 * A fully signed Exchange request captured before submission: the exact wire payload of one
 * Exchange API call, ready to be posted later via `submitPrepared`.
 *
 * Produced by `prepareRequest`. The signature commits to `action` and `nonce`, and the nonce was
 * consumed at prepare time. The payload stays valid while its nonce is among the 100 highest the
 * exchange has seen from the wallet (and within the block-timestamp window) — it goes stale only
 * after 100 newer nonces have been consumed.
 *
 * @template T Response type of the method the payload was prepared with (type-level only).
 */
export interface PreparedExchangeRequest<T = unknown> {
  /** The final action as posted (canonicalized; the multi-sig wrapper when applicable). */
  action: Record<string, unknown>;
  /** The leader's ECDSA signature over the action and nonce. */
  signature: Signature;
  /** Nonce (timestamp in ms) the signature commits to. */
  nonce: number;
  /** Vault address, when the request trades on behalf of a vault or sub-account. */
  vaultAddress?: string;
  /** Expiration time of the action, when set. */
  expiresAfter?: number;
  /**
   * Phantom carrier of the wrapped method's response type — never set at runtime; it only lets
   * `submitPrepared` infer the response type of the method the payload was prepared with.
   */
  readonly __responseType?: T;
}

const signingContexts = new WeakMap<object, { key: string; isTestnet: boolean }>();

/** Internal ownership context of a directly prepared request, outside the wire body. */
export function getSigningContext(request: object): { key: string; isTestnet: boolean } | undefined {
  return signingContexts.get(request);
}

/** Preserve known signer ownership when a directly prepared request is copied and frozen. */
export function linkSigningContext(request: object, context: { key: string; isTestnet: boolean }): void {
  signingContexts.set(request, context);
}

// ============================================================
// Prepared-payload poison state (internal)
// ============================================================

/**
 * Mutable state shared between a `prepareRequest` capture transport and the payload it produced.
 *
 * The capture transport increments {@linkcode PreparedRequestState.invalidAttempts} on ANY invalid
 * attempt — a request to a non-`exchange` endpoint, a second request, or a request attempted after
 * `prepareRequest` settled. Because the state is shared by reference, an attempt that begins only
 * after `prepareRequest` returned (leaked callback work) still lands here, and `submitPrepared`
 * rejects the poisoned payload when it re-checks (a point-in-time, best-effort check).
 */
export interface PreparedRequestState {
  /** Number of invalid attempts recorded by the capture transport. */
  invalidAttempts: number;
}

/**
 * In-process link from a prepared payload to its capture-transport state. A `WeakMap` (rather than
 * a property on the payload) keeps the wire body untouched; the link is intentionally lost when a
 * payload is serialized and re-parsed (the poison guard is an in-process guard only).
 */
const preparedRequestStates = new WeakMap<PreparedExchangeRequest<unknown>, PreparedRequestState>();

/** Links a prepared payload to its capture-transport state (called by `prepareRequest`). */
export function linkPreparedRequestState(
  prepared: PreparedExchangeRequest<unknown>,
  state: PreparedRequestState,
): void {
  preparedRequestStates.set(prepared, state);
}

/** Returns the capture-transport state of a prepared payload, if any (called by `submitPrepared`). */
export function getPreparedRequestState(prepared: PreparedExchangeRequest<unknown>): PreparedRequestState | undefined {
  return preparedRequestStates.get(prepared);
}

/**
 * Cache of the nonce-lock key per (leader wallet × transport), keyed by object identity so a wallet
 * object is dropped from the cache when the caller drops it. The cached entry is only reused while
 * the wallet's current address and the transport's testnet flag still match it — a JSON-RPC wallet
 * whose selected account changed gets a freshly built key for the new address.
 */
const nonceKeyCache = new WeakMap<
  object,
  WeakMap<object, { walletAddress: string; isTestnet: boolean; key: string }>
>();

/**
 * Per-`(walletAddress × isTestnet)` dispatch chain: resolves once the request holding the previous
 * nonce has been handed to the transport.
 *
 * The nonce lock guarantees the order nonces are ISSUED in; this guarantees the order they reach
 * the WIRE in. The exchange itself accepts any unused nonce above the smallest of the signer's 100
 * highest, so this ordering is the SDK's default compatibility policy rather than a protocol
 * requirement; `dispatchPolicy: { mode: "bounded" }` replaces it with the overtaking bound in
 * `_dispatch.ts`. Keeping issuance and dispatch separate is what lets signing — a network round
 * trip for any remote wallet — run outside the lock and overlap across callers, while a later
 * nonce still cannot overtake an earlier one under the default policy.
 *
 * Entries are dropped as soon as the chain goes idle, so a long-lived process that touches many
 * wallets does not accumulate one per key forever.
 */
const dispatchChains = new Map<string, Promise<void>>();

/**
 * Common shell for executing an Exchange API request:
 * acquires per-`(walletAddress × isTestnet)` lock, generates nonce, calls `build` to construct
 * the signed payload, sends to the Exchange endpoint, and validates the response.
 *
 * The lock covers only nonce issuance and claiming a slot in the per-wallet dispatch chain — both
 * synchronous. Signing happens outside it, so concurrent callers on one wallet sign at the same
 * time; for a remote wallet, where signing is an `eth_signTypedData_v4` round trip, that is the
 * difference between one order in flight per wallet and all of them.
 *
 * Under the default ordered policy, wire order is preserved by {@linkcode dispatchChains} rather
 * than by the lock: a request waits for its predecessor to reach `transport.request` before making
 * its own call, so requests are dispatched in nonce issuance order. Under the bounded policy a ready
 * request may be dispatched before a slower earlier one, within the lane's overtaking bound, after
 * re-checking the protocol timestamp window and `expiresAfter`. Network responses resolve
 * concurrently.
 *
 * @param config Exchange API configuration.
 * @param build Callback that, given the nonce, returns the action, signature, and any extras.
 * @param signal Optional {@link AbortSignal} to cancel the request.
 * @param prepareOnly Return the signed request after nonce allocation and signing, without claiming a
 * dispatch slot or calling the transport. Used by `signAction`; the nonce is consumed either way.
 * @return The validated API response, or the signed request when `prepareOnly` is set.
 *
 * @throws {ApiRequestError} If the API returns an error response.
 * @throws {HyperliquidError} If the dispatch policy rejects the call (see `_dispatch.ts`).
 */
export async function executeWithShell<T>(
  config: ExchangeConfig,
  build: (nonce: number) => BuildResult | Promise<BuildResult>,
  signal?: AbortSignal,
  prepareOnly = false,
): Promise<T> {
  const leader = "wallet" in config ? configWallet(config) : config.signers[0];
  const walletAddress = getWalletAddressSync(leader) ?? (await getWalletAddress(leader));

  // Serialize nonce allocation per (wallet × testnet); the dispatch policy controls delivery order.
  // The key string is cached per (wallet × transport); it is rebuilt only when the wallet's
  // address or the transport's testnet flag no longer matches the cached entry.
  const isTestnet = config.transport.isTestnet;
  let perTransport = nonceKeyCache.get(leader);
  const cached = perTransport?.get(config.transport);
  let key: string;
  if (cached !== undefined && cached.walletAddress === walletAddress && cached.isTestnet === isTestnet) {
    key = cached.key;
  } else {
    key = `${walletAddress}:${isTestnet}`;
    if (perTransport === undefined) {
      perTransport = new WeakMap();
      nonceKeyCache.set(leader, perTransport);
    }
    perTransport.set(config.transport, { walletAddress, isTestnet, key });
  }
  if (signal?.aborted) throw signal.reason;
  const policy = config.dispatchPolicy;

  // Fast path: default synchronous `globalNonceManager` with no active async mutex on `key`.
  // Everything from policy check through nonce issuance and slot claiming is 100% synchronous
  // SDK code, so single-threaded JS guarantees atomicity without allocating a Mutex or yielding.
  if (config.nonceManager === undefined && !isLocked(key)) {
    let limits: ReturnType<typeof admitBounded> | undefined;
    if (prepareOnly) {
      assertDetachedAllowed(key, policy);
    } else if (typeof policy === "object") {
      if (dispatchChains.has(key)) {
        throw new HyperliquidError("Cannot mix ordered and bounded calls for an active signer/network");
      }
      limits = admitBounded(key, policy);
    } else {
      assertOrderedAllowed(key);
    }

    const now = actionClock(config.runtime);
    const nonce = globalNonceManager.getNonce(key);
    assertNonceTimestamp(nonce, now);

    const bounded = limits === undefined ? undefined : reserveDispatch(key, nonce, limits);
    const ordered = !prepareOnly && bounded === undefined;
    const predecessor = ordered ? dispatchChains.get(key) : undefined;

    // Zero-hop fast path when there is no predecessor, no bounded lane, and signing is synchronous
    // (warmed raw key or `createFastLocalWallet`): no dispatch gate Promise, no Map churn, no extra awaits.
    if (ordered && predecessor === undefined) {
      const built = build(nonce);
      if (!(built instanceof Promise)) {
        const { action, signature, extras } = built;
        if (signal?.aborted) throw signal.reason;
        const expiresAfter = extras?.expiresAfter;
        if (typeof expiresAfter === "number") assertExpiresAfterTimestamp(expiresAfter, now);
        const request = extras === undefined ? { action, signature, nonce } : { action, signature, nonce, ...extras };
        registerExchangeWireRequest(request, action, config.transport);
        const response = await config.transport.request<T>("exchange", request, signal);
        assertSuccessResponse(response);
        return response;
      }
      // Async signer with no predecessor yet: claim our dispatch gate synchronously before yielding.
      let openGate!: () => void;
      const dispatched = new Promise<void>((resolve) => {
        openGate = resolve;
      });
      dispatchChains.set(key, dispatched);
      let response: Promise<T>;
      try {
        const { action, signature, extras } = await race(built, signal);
        if (signal?.aborted) throw signal.reason;
        const expiresAfter = extras?.expiresAfter;
        const dispatchNow = actionClock(config.runtime);
        assertNonceTimestamp(nonce, dispatchNow);
        if (typeof expiresAfter === "number") assertExpiresAfterTimestamp(expiresAfter, dispatchNow);
        const request = extras === undefined ? { action, signature, nonce } : { action, signature, nonce, ...extras };
        registerExchangeWireRequest(request, action, config.transport);
        response = config.transport.request<T>("exchange", request, signal);
      } finally {
        openGate();
        if (dispatchChains.get(key) === dispatched) dispatchChains.delete(key);
      }
      const resolved = await response;
      assertSuccessResponse(resolved);
      return resolved;
    }

    if (prepareOnly) {
      const built = build(nonce);
      const { action, signature, extras } = built instanceof Promise ? await race(built, signal) : built;
      if (signal?.aborted) throw signal.reason;
      const expiresAfter = extras?.expiresAfter;
      if (typeof expiresAfter === "number") assertExpiresAfterTimestamp(expiresAfter, actionClock(config.runtime));
      const request = extras === undefined ? { action, signature, nonce } : { action, signature, nonce, ...extras };
      registerExchangeWireRequest(request, action);
      signingContexts.set(request, { key, isTestnet });
      return request as T;
    }

    let openGate!: () => void;
    const dispatched = new Promise<void>((resolve) => {
      openGate = resolve;
    });
    if (ordered) dispatchChains.set(key, dispatched);

    let response: Promise<T> | undefined;
    try {
      const built = build(nonce);
      const { action, signature, extras } = built instanceof Promise ? await race(built, signal) : built;
      if (signal?.aborted) throw signal.reason;
      const expiresAfter = extras?.expiresAfter;
      if (typeof expiresAfter === "number") assertExpiresAfterTimestamp(expiresAfter, actionClock(config.runtime));
      if (predecessor !== undefined) await race(predecessor, signal);
      if (bounded !== undefined) await bounded.wait(signal);
      {
        const dispatchNow = actionClock(config.runtime);
        assertNonceTimestamp(nonce, dispatchNow);
        if (typeof expiresAfter === "number") assertExpiresAfterTimestamp(expiresAfter, dispatchNow);
      }
      const request = extras === undefined ? { action, signature, nonce } : { action, signature, nonce, ...extras };
      registerExchangeWireRequest(request, action, config.transport);
      response = config.transport.request<T>("exchange", request, signal);
      if (bounded !== undefined) {
        const resolved = await response;
        assertSuccessResponse(resolved);
        return resolved;
      }
    } finally {
      if (predecessor !== undefined) await predecessor;
      bounded?.release();
      openGate();
      if (dispatchChains.get(key) === dispatched) dispatchChains.delete(key);
    }
    const resolved = await response;
    assertSuccessResponse(resolved);
    return resolved;
  }

  const box = await withLock(key, async () => {
    // --- Check the dispatch policy -----------------------------
    // Before nonce allocation, so a rejected call consumes no nonce. Under the lock, so the checks
    // and the slot claimed below see the same lane and chain state.
    let limits: ReturnType<typeof admitBounded> | undefined;
    if (prepareOnly) {
      assertDetachedAllowed(key, policy);
    } else if (typeof policy === "object") {
      if (dispatchChains.has(key)) {
        throw new HyperliquidError("Cannot mix ordered and bounded calls for an active signer/network");
      }
      limits = admitBounded(key, policy);
    } else {
      assertOrderedAllowed(key);
    }

    // --- Generate nonce --------------------------------------
    // `globalNonceManager.getNonce` returns a plain number: skip the await (and its async hop)
    // unless a custom `nonceManager` actually handed back a promise. The timestamp check runs
    // for both sources, before a dispatch slot is claimed, so a seconds-scale or out-of-window
    // nonce never signs and never occupies the lane.
    const nonceOrPromise = config.nonceManager?.(walletAddress) ?? globalNonceManager.getNonce(key);
    const nonce = typeof nonceOrPromise === "number" ? nonceOrPromise : await nonceOrPromise;
    assertNonceTimestamp(nonce, actionClock(config.runtime));

    // --- Claim this nonce's slot in the dispatch order --------
    // Taken under the lock, so slots are claimed in the same order nonces are issued.
    const bounded = limits === undefined ? undefined : reserveDispatch(key, nonce, limits);
    const ordered = !prepareOnly && bounded === undefined;
    const predecessor = ordered ? dispatchChains.get(key) : undefined;
    let openGate!: () => void;
    const dispatched = new Promise<void>((resolve) => {
      openGate = resolve;
    });
    if (ordered) dispatchChains.set(key, dispatched);

    // --- Sign and dispatch, outside the lock ------------------
    // Signing is a network round trip for a remote wallet; running it here rather than inside the
    // lock lets concurrent callers on one wallet sign at the same time. The `predecessor` await
    // then restores order at the only point it matters — handing the request to the transport.
    const pending = (async (): Promise<T> => {
      let response: Promise<T> | undefined;
      try {
        const built = build(nonce);
        const { action, signature, extras } = built instanceof Promise ? await race(built, signal) : built;
        if (signal?.aborted) throw signal.reason;
        const expiresAfter = extras?.expiresAfter;
        // Before the wire, in every mode. A seconds-scale or already-past expiry used to be
        // signed and posted under the ordered policy; bounded mode was the only check.
        if (typeof expiresAfter === "number") assertExpiresAfterTimestamp(expiresAfter, actionClock(config.runtime));
        if (prepareOnly) {
          const request = extras === undefined ? { action, signature, nonce } : { action, signature, nonce, ...extras };
          registerExchangeWireRequest(request, action);
          signingContexts.set(request, { key, isTestnet });
          return request as T;
        }
        if (predecessor !== undefined) await race(predecessor, signal);
        if (bounded !== undefined) await bounded.wait(signal);
        // Re-checked at dispatch for every policy: a request may have waited behind a stalled
        // signature, and the window is measured when the action arrives, not when it was signed.
        {
          const now = actionClock(config.runtime);
          assertNonceTimestamp(nonce, now);
          if (typeof expiresAfter === "number") assertExpiresAfterTimestamp(expiresAfter, now);
        }
        // `transport.request` runs synchronously up to its first await, so wire order is fixed
        // here. It is assigned rather than awaited so the gate below opens on dispatch, not on
        // the response.
        const request = extras === undefined ? { action, signature, nonce } : { action, signature, nonce, ...extras };
        registerExchangeWireRequest(request, action, config.transport);
        response = config.transport.request<T>("exchange", request, signal);
        // A bounded slot stays reserved until the response settles: until then the request may
        // still arrive after newer ones.
        if (bounded !== undefined) return await response;
      } finally {
        // Wait for our turn even when this request never reached the wire. A rejected signature
        // or an abort burns its nonce, which the server tolerates as a gap — but opening the gate
        // early would let a later nonce overtake an earlier one that is still being signed.
        if (predecessor !== undefined) await predecessor;
        bounded?.release();
        openGate();
        // Idle chain: drop the entry so the map does not grow one slot per key forever. Compared
        // by identity, so a successor that has already claimed the slot is left alone.
        if (dispatchChains.get(key) === dispatched) dispatchChains.delete(key);
      }
      return await response;
    })();

    // Hand the pending promise out in a plain (non-thenable) box, so the lock releases
    // without awaiting either the signature or the network response.
    return { pending };
  });

  // --- Await response (concurrently across calls) and validate
  const response = await box.pending;
  if (!prepareOnly) assertSuccessResponse(response);
  return response;
}
