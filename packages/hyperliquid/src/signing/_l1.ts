/**
 * L1 (phantom-agent) signing for trading actions.
 * @module
 */

import { bytesToHex } from "@noble/hashes/utils.js";
import {
  type AbstractWallet,
  type Signature,
  signRawDigestBytes,
  signRawDigestBytesSync,
  signTypedData,
} from "./_abstractWallet.ts";
import { createL1AgentDigestBytes } from "./_fastDigest.ts";
import { keccak256 } from "./_keccak.ts";
import { writeL1Action } from "./_l1Cache.ts";
import { MsgpackWriter } from "./_msgpack.ts";
import { trimSignature } from "./_multiSig.ts";

/**
 * Scratch for decoding a 20-byte vault/sub-account address into the L1 hash preimage without a
 * per-call `hexToBytes` allocation. Safe: {@linkcode createL1ActionHashBytes} is synchronous and
 * the bytes are copied into the msgpack buffer before the next call.
 */
const VAULT_ADDR_BYTES = new Uint8Array(20);

/** Decode one ASCII hex nibble; assumes the caller already validated the address shape. */
function hexNibble(code: number): number {
  // '0'-'9' → 0-9; 'a'-'f' / 'A'-'F' → 10-15
  return code < 58 ? code - 48 : (code | 32) - 87;
}

/** Whether `code` is an ASCII hex digit. */
function isHexCode(code: number): boolean {
  return (code >= 48 && code <= 57) || (code >= 97 && code <= 102) || (code >= 65 && code <= 70);
}

/**
 * Decode a `0x`-prefixed 20-byte address into {@linkcode VAULT_ADDR_BYTES} and return that scratch.
 *
 * The shape is checked here rather than trusted from the schema: `createL1ActionHash` is public and
 * takes `vaultAddress` straight from the caller, and a `0x${string}` template type constrains
 * neither length nor charset at runtime (and constrains nothing at all for JavaScript callers).
 * Without this, a malformed address would silently hash to a different action than the caller
 * described — and a 32-byte address would hash identically to its 20-byte truncation. The scan is
 * 42 character compares against a keccak, so it does not register on the signing path.
 */
function decodeAddressIntoScratch(address: `0x${string}`): Uint8Array {
  if (
    typeof address !== "string" ||
    address.length !== 42 ||
    address.charCodeAt(0) !== 48 ||
    (address.charCodeAt(1) | 32) !== 120
  ) {
    throw new Error("Invalid vault address: expected a 0x-prefixed 20-byte hex string");
  }
  for (let i = 0; i < 20; i++) {
    const hiCode = address.charCodeAt(2 + i * 2);
    const loCode = address.charCodeAt(3 + i * 2);
    if (!isHexCode(hiCode) || !isHexCode(loCode)) {
      throw new Error("Invalid vault address: expected a 0x-prefixed 20-byte hex string");
    }
    VAULT_ADDR_BYTES[i] = (hexNibble(hiCode) << 4) | hexNibble(loCode);
  }
  return VAULT_ADDR_BYTES;
}

/** EIP-712 domain for L1 (phantom-agent) signing. */
const L1_DOMAIN = Object.freeze({
  name: "Exchange",
  version: "1",
  chainId: 1337,
  verifyingContract: "0x0000000000000000000000000000000000000000" as `0x${string}`,
});

/** EIP-712 types for the L1 `Agent` message. */
const L1_AGENT_TYPES = Object.freeze({
  Agent: [
    { name: "source", type: "string" },
    { name: "connectionId", type: "bytes32" },
  ],
});

/**
 * Reused across calls so the hash preimage costs no allocation beyond the writer's one-time buffer.
 * Safe because {@linkcode createL1ActionHash} is synchronous; {@linkcode ACTION_WRITER_BUSY} covers the one
 * way it can still overlap with itself.
 */
const ACTION_WRITER = new MsgpackWriter();

/**
 * Guards {@linkcode ACTION_WRITER} against re-entrancy. The encoder walks the caller's own object, so a
 * getter on a caller-supplied action can call back into {@linkcode createL1ActionHash} while the outer call
 * is mid-write. Sharing one buffer across those two calls would splice the inner preimage into the outer
 * one and hash — and sign — the wrong bytes, so a nested call gets its own writer instead.
 */
let ACTION_WRITER_BUSY = false;

/**
 * Creates a hash of the L1 action.
 *
 * @param args The action and metadata to hash.
 * @return The keccak256 hash as a hex string.
 *
 * @example
 * ```ts
 * import { createL1ActionHash } from "@bloxwap/hyperliquid/signing";
 *
 * const action = { type: "cancel", cancels: [{ a: 0, o: 12345 }] };
 * const nonce = Date.now();
 *
 * const actionHash = createL1ActionHash({ action, nonce });
 * ```
 */
export function createL1ActionHash(args: {
  /** The action to be hashed (hash depends on key order). */
  action: Record<string, unknown> | unknown[];
  /** The current timestamp in ms. */
  nonce: number;
  /** Optional vault address used in the action. */
  vaultAddress?: `0x${string}`;
  /** Optional expiration time of the action in ms since the epoch. */
  expiresAfter?: number;
}): `0x${string}` {
  return `0x${bytesToHex(createL1ActionHashBytes(args))}`;
}

/**
 * Bytes-level variant of {@linkcode createL1ActionHash}: returns the 32-byte hash as `Uint8Array`,
 * so the L1 signing path passes bytes end-to-end (hash → Agent digest → raw-digest wallet) instead
 * of round-tripping through hex. Package-internal — not re-exported from `mod.ts`.
 *
 * @param args The action and metadata to hash.
 * @return The 32-byte keccak256 hash.
 */
export function createL1ActionHashBytes(args: {
  /** The action to be hashed (hash depends on key order). */
  action: Record<string, unknown> | unknown[];
  /** The current timestamp in ms. */
  nonce: number;
  /** Optional vault address used in the action. */
  vaultAddress?: `0x${string}`;
  /** Optional expiration time of the action in ms since the epoch. */
  expiresAfter?: number;
}): Uint8Array {
  const { action, nonce, vaultAddress, expiresAfter } = args;

  const nested = ACTION_WRITER_BUSY;
  const writer = nested ? new MsgpackWriter() : ACTION_WRITER;
  ACTION_WRITER_BUSY = true;
  try {
    // Layout: actionBytes ‖ nonce(u64) ‖ vaultMarker ‖ vault(20) ‖ expiresMarker ‖ expires(u64)
    writer.reset();
    const hashTail = writeL1Action(writer, action);
    writer.uint64(nonce);

    if (vaultAddress) {
      writer.byte(1);
      // Inline hex decode into a retained scratch — avoids a 20-byte alloc per vault order.
      writer.raw(decodeAddressIntoScratch(vaultAddress));
    } else {
      writer.byte(0);
    }

    if (expiresAfter !== undefined) {
      writer.byte(0);
      writer.uint64(expiresAfter);
    }

    // `view()` aliases the writer's buffer; nothing writes to it again before `keccak256` consumes it.
    return hashTail !== undefined ? hashTail(writer.view()) : keccak256(writer.view());
  } finally {
    ACTION_WRITER_BUSY = nested;
  }
}

/**
 * Signs an L1 action.
 *
 * @param args The wallet, action, and signing parameters.
 * @return The ECDSA signature.
 *
 * @throws {AbstractWalletError} If signing fails.
 *
 * @example
 * ```ts
 * import { signL1Action } from "@bloxwap/hyperliquid/signing";
 * import { privateKeyToAccount } from "viem/accounts";
 *
 * const wallet = privateKeyToAccount("0x..."); // or any `AbstractWallet`
 *
 * const action = { type: "cancel", cancels: [{ a: 0, o: 12345 }] };
 * const nonce = Date.now();
 *
 * const signature = await signL1Action({ wallet, action, nonce });
 * ```
 *
 * @example
 * \- Full cycle of signing and sending an L1 action to the Hyperliquid API
 * ```ts
 * import { canonicalize, signL1Action } from "@bloxwap/hyperliquid/signing";
 * import { CancelRequest } from "@bloxwap/hyperliquid/api/exchange";
 * import { privateKeyToAccount } from "viem/accounts";
 *
 * const wallet = privateKeyToAccount("0x..."); // or any `AbstractWallet`
 *
 * //             For correct hashing, keys in the L1 action must be in
 * //             the same order as in the schema definition
 * //             ⌄⌄⌄⌄⌄⌄⌄⌄⌄
 * const action = canonicalize(CancelRequest.entries.action, {
 *   type: "cancel",
 *   cancels: [{ a: 0, o: 12345 }],
 * });
 * const nonce = Date.now();
 *
 * const signature = await signL1Action({ wallet, action, nonce });
 *
 * // Send the signed action to the Hyperliquid API
 * const response = await fetch("https://api.hyperliquid.xyz/exchange", {
 *   method: "POST",
 *   headers: { "Content-Type": "application/json" },
 *   body: JSON.stringify({ action, signature, nonce }),
 * });
 * const body = await response.json();
 * ```
 */
export function signL1Action<TAction extends Record<string, unknown> | unknown[]>(args: {
  /** Wallet to sign the action. */
  wallet: AbstractWallet;
  /** The action to be signed (hash depends on key order). */
  action: TAction;
  /** The current timestamp in ms. */
  nonce: number;
  /**
   * Indicates if the action is for the testnet.
   *
   * Default: `false`
   */
  isTestnet?: boolean;
  /** Optional vault address used in the action. */
  vaultAddress?: `0x${string}`;
  /** Optional expiration time of the action in ms since the epoch. */
  expiresAfter?: number;
}): Promise<Signature> {
  try {
    const { wallet, action, nonce, isTestnet = false, vaultAddress, expiresAfter } = args;
    const actionHashBytes = createL1ActionHashBytes({ action, nonce, vaultAddress, expiresAfter });
    const syncSig = signRawDigestBytesSync(wallet, () => createL1AgentDigestBytes(actionHashBytes, isTestnet));
    if (syncSig !== undefined) return Promise.resolve(syncSig);
    return signL1ActionHash({ wallet, actionHashBytes, isTestnet });
  } catch (error) {
    return Promise.reject(error);
  }
}

/**
 * Synchronous L1 signing fast path for ready in-process signers (warmed raw key or
 * `createFastLocalWallet`). Returns `undefined` when the wallet requires async signing.
 * Package-internal — not re-exported from `mod.ts`.
 */
export function signL1ActionSync<TAction extends Record<string, unknown> | unknown[]>(args: {
  wallet: AbstractWallet;
  action: TAction;
  nonce: number;
  isTestnet?: boolean;
  vaultAddress?: `0x${string}`;
  expiresAfter?: number;
}): Signature | undefined {
  const { wallet, action, nonce, isTestnet = false, vaultAddress, expiresAfter } = args;
  return signRawDigestBytesSync(wallet, () =>
    createL1AgentDigestBytes(createL1ActionHashBytes({ action, nonce, vaultAddress, expiresAfter }), isTestnet),
  );
}

/** Signs a precomputed L1 action hash as the `connectionId` of an `Agent` message. */
async function signL1ActionHash(args: {
  /** Wallet to sign the hash. */
  wallet: AbstractWallet;
  /** The precomputed 32-byte action hash. */
  actionHashBytes: Uint8Array;
  /**
   * Indicates if the action is for the testnet.
   *
   * Default: `false`
   */
  isTestnet?: boolean;
  /** Shared lazy digest for multi-sig inner signers; invoked only by a raw-capable wallet. */
  digestThunk?: () => Uint8Array;
}): Promise<Signature> {
  const { wallet, actionHashBytes, isTestnet = false } = args;

  // Fast path: a wallet that can sign a raw digest (viem local accounts expose `sign`) signs the
  // hand-rolled Agent digest directly and skips viem's whole EIP-712 encoding. The digest is
  // byte-identical — the differential test pins it against viem's `hashTypedData`. The thunk keeps
  // it lazy: wallets without the capability (those that can only sign remotely) fall through to the unchanged
  // typed-data path without paying for a digest they would discard.
  const fast = await signRawDigestBytes({
    wallet,
    digest: args.digestThunk ?? (() => createL1AgentDigestBytes(actionHashBytes, isTestnet)),
  });
  if (fast !== undefined) return fast;

  return signTypedData({
    wallet,
    domain: L1_DOMAIN,
    types: L1_AGENT_TYPES,
    primaryType: "Agent",
    message: {
      source: isTestnet ? "b" : "a",
      connectionId: `0x${bytesToHex(actionHashBytes)}`,
    },
  });
}

/**
 * Signs an inner per-signer contribution to a multi-sig L1 action from its precomputed 32-byte
 * action hash, passing bytes straight through from `createL1ActionHashBytes` without a hex round
 * trip per signer. Package-internal — not re-exported from `mod.ts`.
 *
 * @param args The signer and signing parameters.
 * @return The trimmed ECDSA signature.
 *
 * @throws {AbstractWalletError} If signing fails.
 */
export async function signL1InnerBytes(args: {
  /** Inner signer (one of the multi-sig authorized users). */
  signer: AbstractWallet;
  /** Precomputed 32-byte hash of `[multiSigUser, outerSigner, action]` (addresses lowercased) with the request nonce. */
  actionHashBytes: Uint8Array;
  /**
   * Indicates if the action is for the testnet.
   *
   * Default: `false`
   */
  isTestnet?: boolean;
  /** Shared lazy Agent digest; typed-data-only signers never invoke it. */
  digestThunk?: () => Uint8Array;
}): Promise<Signature> {
  const signature = await signL1ActionHash({
    wallet: args.signer,
    actionHashBytes: args.actionHashBytes,
    isTestnet: args.isTestnet,
    digestThunk: args.digestThunk,
  });
  return trimSignature(signature);
}
