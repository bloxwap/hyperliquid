/**
 * Multi-sig wrapper construction and outer signing.
 * @module
 */

import { bytesToHex } from "@noble/hashes/utils.js";
import {
  type AbstractWallet,
  AbstractWalletError,
  getWalletAddress,
  getWalletAddressSync,
  type Signature,
  signRawDigestBytes,
  signTypedData,
} from "./_abstractWallet.ts";
import { createL1AgentDigestBytes, createMultiSigDigestBytes, parseHexChainId } from "./_fastDigest.ts";
import { createL1ActionHashBytes, signL1InnerBytes } from "./_l1.ts";
import { encodeL1ActionBytes } from "./_l1Cache.ts";
import { RawMsgpack } from "./_msgpack.ts";
import { buildMultiSigInner, createUserSignedInnerDigestThunk, signUserSignedInner } from "./_userSigned.ts";
import type { UserSignedActionTypes } from "./_userSignedShape.ts";

/** EIP-712 types for the multi-sig outer wrapper. Primary type first; `hyperliquidChain` leads it. */
export const MULTI_SIG_TYPES: UserSignedActionTypes = {
  "HyperliquidTransaction:SendMultiSig": [
    { name: "hyperliquidChain", type: "string" },
    { name: "multiSigActionHash", type: "bytes32" },
    { name: "nonce", type: "uint64" },
  ],
};

/** A multi-sig wrapper as it appears on the wire. */
interface MultiSigAction {
  /** Wire-level discriminator. */
  type: "multiSig";
  /** Chain ID in hex format for [EIP-712](https://eips.ethereum.org/EIPS/eip-712) signing. */
  signatureChainId: `0x${string}`;
  /** Trimmed inner signatures from the authorized signers. */
  signatures: readonly Signature[];
  /** The inner authorization payload. */
  payload: {
    /** The multi-sig account address (lowercased). */
    multiSigUser: `0x${string}`;
    /** The leader address (lowercased). */
    outerSigner: `0x${string}`;
    /** The action being authorized. */
    action: Record<string, unknown> | readonly unknown[];
  };
}

/**
 * Signs the multi-sig outer wrapper with the leader's wallet.
 *
 * @param args The leader wallet, the wrapper, and signing parameters.
 * @return The leader's ECDSA signature.
 *
 * @throws {AbstractWalletError} If signing fails.
 */
async function signMultiSigOuter(args: {
  /** Leader wallet (its address must match `wrapper.payload.outerSigner`). */
  leader: AbstractWallet;
  /** The wrapper to sign. */
  wrapper: MultiSigAction;
  /**
   * Pre-encoded `RawMsgpack` bytes for `wrapper.payload.action`. When present, it stands in for
   * `wrapper.payload.action` inside the hash preimage, avoiding re-encoding the action tree. The
   * wrapper itself (and its wire form) is untouched.
   */
  adjustedAction?: unknown;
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
  const { leader, wrapper, nonce, isTestnet = false, vaultAddress, expiresAfter } = args;
  const { type: _, ...wrapperWithoutType } = wrapper;
  const multiSigActionHashBytes = createL1ActionHashBytes({
    action:
      args.adjustedAction === undefined
        ? wrapperWithoutType
        : // Property overwrites keep their original positions, so the preimage key order —
          // `signatureChainId, signatures, payload` / `multiSigUser, outerSigner, action` —
          // is identical to hashing the wrapper itself.
          { ...wrapperWithoutType, payload: { ...wrapper.payload, action: args.adjustedAction } },
    nonce,
    vaultAddress,
    expiresAfter,
  });

  const chainId = parseHexChainId(wrapper.signatureChainId);

  // Fast path: a wallet that can sign a raw digest (viem local accounts expose `sign`) signs the
  // hand-rolled SendMultiSig digest directly and skips viem's whole EIP-712 encoding. The digest
  // is byte-identical — the differential test pins it against viem's `hashTypedData`. The thunk
  // keeps it lazy: wallets without the capability (those that can only sign remotely) fall through to the
  // unchanged typed-data path without paying for a digest they would discard. A chain ID that did
  // not parse strictly to a safe uint256 word, or an invalid nonce, falls through too: viem rejects
  // it, while the hand-rolled digest would silently sign under the wrong domain.
  const fast =
    chainId !== undefined && Number.isSafeInteger(nonce) && nonce >= 0
      ? await signRawDigestBytes({
          wallet: leader,
          digest: () => createMultiSigDigestBytes(multiSigActionHashBytes, nonce, wrapper.signatureChainId, isTestnet),
        })
      : undefined;
  if (fast !== undefined) return fast;

  if (chainId === undefined) {
    throw new RangeError(`Invalid signatureChainId: ${String(wrapper.signatureChainId)}`);
  }

  return await signTypedData({
    wallet: leader,
    domain: {
      name: "HyperliquidSignTransaction",
      version: "1",
      chainId,
      verifyingContract: "0x0000000000000000000000000000000000000000",
    },
    types: MULTI_SIG_TYPES,
    primaryType: "HyperliquidTransaction:SendMultiSig",
    message: {
      hyperliquidChain: isTestnet ? "Testnet" : "Mainnet",
      multiSigActionHash: `0x${bytesToHex(multiSigActionHashBytes)}`,
      nonce,
    },
  });
}

function requireLeader(signers: readonly AbstractWallet[]): AbstractWallet {
  if (!Array.isArray(signers) || signers.length === 0) {
    throw new AbstractWalletError("Multi-sig requires at least one signer");
  }
  return signers[0];
}

/**
 * Signs an L1 action with multi-sig orchestration.
 *
 * Collects inner signatures from each signer over `[multiSigUser, outerSigner, action]`,
 * builds the multi-sig wrapper, and signs the wrapper with the leader (first signer).
 *
 * @param args The signers, action, and signing parameters.
 * @return The wrapper action (modified) and the leader's signature.
 *
 * @throws {AbstractWalletError} If signing fails.
 *
 * @example
 * ```ts
 * import { signMultiSigL1 } from "@bloxwap/hyperliquid/signing";
 * import { privateKeyToAccount } from "viem/accounts";
 *
 * const signers = [
 *   privateKeyToAccount("0x..."),
 *   privateKeyToAccount("0x..."),
 *   // ...more signers if needed
 * ] as const;
 *
 * const action = { type: "cancel", cancels: [{ a: 0, o: 12345 }] };
 * const nonce = Date.now();
 *
 * const { action: wrapper, signature } = await signMultiSigL1({
 *   signers,
 *   multiSigUser: "0x...",
 *   signatureChainId: "0x66eee",
 *   action,
 *   nonce,
 * });
 * ```
 *
 * @example
 * \- Full cycle of signing and sending a multi-sig L1 action to the Hyperliquid API
 * ```ts
 * import { canonicalize, signMultiSigL1 } from "@bloxwap/hyperliquid/signing";
 * import { CancelRequest } from "@bloxwap/hyperliquid/api/exchange";
 * import { privateKeyToAccount } from "viem/accounts";
 *
 * const signers = [
 *   privateKeyToAccount("0x..."),
 *   privateKeyToAccount("0x..."),
 *   // ...more signers if needed
 * ] as const;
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
 * const { action: wrapper, signature } = await signMultiSigL1({
 *   signers,
 *   multiSigUser: "0x...",
 *   signatureChainId: "0x66eee",
 *   action,
 *   nonce,
 * });
 *
 * // Send the multi-sig wrapper to the Hyperliquid API
 * const response = await fetch("https://api.hyperliquid.xyz/exchange", {
 *   method: "POST",
 *   headers: { "Content-Type": "application/json" },
 *   body: JSON.stringify({ action: wrapper, signature, nonce }),
 * });
 * const body = await response.json();
 * ```
 */
export async function signMultiSigL1(args: {
  /** Array of wallets for multi-sig. First wallet is the leader. */
  signers: readonly [AbstractWallet, ...AbstractWallet[]];
  /** The multi-signature account address. */
  multiSigUser: `0x${string}`;
  /** Chain ID in hex format for [EIP-712](https://eips.ethereum.org/EIPS/eip-712) signing. */
  signatureChainId: `0x${string}`;
  /** The action payload. */
  action: Record<string, unknown> | unknown[];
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
}): Promise<{ action: MultiSigAction; signature: Signature }> {
  // --- Resolve leader (outer signer) address ---------------
  const leader = requireLeader(args.signers);
  const outerSigner = getWalletAddressSync(leader) ?? (await getWalletAddress(leader));

  // --- Encode the action ONCE for both hashes --------------
  // The action sits in two preimages — the inner payload every signer signs and the outer
  // wrapper the leader signs. Encode it once (or reuse cached bytes for an immutable SDK action)
  // and splice the raw MessagePack bytes into both preimages instead of walking & encoding the
  // action tree three times. The wrapper that goes on the wire keeps the caller's original action.
  const encodedAction = new RawMsgpack(encodeL1ActionBytes(args.action));
  const multiSigUserLower = args.multiSigUser.toLowerCase() as `0x${string}`;

  // --- Hash the inner payload (identical for every signer) -
  // Bytes end-to-end: the hash feeds straight into the per-signer digests without a hex round trip.
  const innerActionHashBytes = createL1ActionHashBytes({
    action: [multiSigUserLower, outerSigner.toLowerCase(), encodedAction],
    nonce: args.nonce,
    vaultAddress: args.vaultAddress,
    expiresAfter: args.expiresAfter,
  });
  // Every raw-capable signer authorizes the same Agent digest. Compute it once, lazily so
  // typed-data-only signers do not pay for it. Each wallet gets its own bytes because a custom
  // SIGN_DIGEST_BYTES implementation may retain or mutate its argument.
  let innerDigest: Uint8Array | undefined;
  const innerDigestThunk = (): Uint8Array =>
    (innerDigest ??= createL1AgentDigestBytes(innerActionHashBytes, args.isTestnet ?? false)).slice();

  // --- Collect inner signatures from all signers -----------
  const innerSignatures = await Promise.all(
    args.signers.map((signer) =>
      signL1InnerBytes({
        signer,
        actionHashBytes: innerActionHashBytes,
        isTestnet: args.isTestnet,
        digestThunk: innerDigestThunk,
      }),
    ),
  );

  // --- Build wrapper ---------------------------------------
  const wrapper: MultiSigAction = {
    type: "multiSig",
    signatureChainId: args.signatureChainId,
    signatures: innerSignatures,
    payload: {
      multiSigUser: multiSigUserLower,
      outerSigner,
      action: args.action,
    },
  };

  // --- Sign wrapper with leader ----------------------------
  const signature = await signMultiSigOuter({
    leader: args.signers[0],
    wrapper,
    adjustedAction: encodedAction,
    nonce: args.nonce,
    isTestnet: args.isTestnet,
    vaultAddress: args.vaultAddress,
    expiresAfter: args.expiresAfter,
  });

  return { action: wrapper, signature };
}

/**
 * Signs a user-signed action with multi-sig orchestration.
 *
 * Collects inner signatures from each signer over the action with multi-sig
 * fields injected into its [EIP-712](https://eips.ethereum.org/EIPS/eip-712) type, builds the wrapper, and signs the
 * wrapper with the leader.
 *
 * @param args The signers, action, types, and signing parameters.
 * @return The wrapper action and the leader's signature.
 *
 * @throws {AbstractWalletError} If signing fails.
 *
 * @example
 * ```ts
 * import { signMultiSigUserSigned } from "@bloxwap/hyperliquid/signing";
 * import { ApproveAgentTypes } from "@bloxwap/hyperliquid/api/exchange";
 * import { privateKeyToAccount } from "viem/accounts";
 *
 * const signers = [
 *   privateKeyToAccount("0x..."),
 *   privateKeyToAccount("0x..."),
 *   // ...more signers if needed
 * ] as const;
 *
 * const types = ApproveAgentTypes; // or custom EIP-712 types matching the action
 * const action = {
 *   type: "approveAgent",
 *   signatureChainId: "0x66eee" as const,
 *   hyperliquidChain: "Mainnet" as const,
 *   agentAddress: "0x...",
 *   agentName: "Agent",
 *   nonce: Date.now(),
 * };
 *
 * const { action: wrapper, signature } = await signMultiSigUserSigned({
 *   signers,
 *   multiSigUser: "0x...",
 *   action,
 *   types,
 * });
 * ```
 *
 * @example
 * \- Full cycle of signing and sending a multi-sig user-signed action to the Hyperliquid API
 * ```ts
 * import { signMultiSigUserSigned } from "@bloxwap/hyperliquid/signing";
 * import { ApproveAgentTypes } from "@bloxwap/hyperliquid/api/exchange";
 * import { privateKeyToAccount } from "viem/accounts";
 *
 * const signers = [
 *   privateKeyToAccount("0x..."),
 *   privateKeyToAccount("0x..."),
 *   // ...more signers if needed
 * ] as const;
 *
 * const types = ApproveAgentTypes; // or custom EIP-712 types matching the action
 * const action = {
 *   type: "approveAgent",
 *   signatureChainId: "0x66eee" as const,
 *   hyperliquidChain: "Mainnet" as const,
 *   agentAddress: "0x...",
 *   agentName: "Agent",
 *   nonce: Date.now(),
 * };
 *
 * const { action: wrapper, signature } = await signMultiSigUserSigned({
 *   signers,
 *   multiSigUser: "0x...",
 *   action,
 *   types,
 * });
 *
 * // Send the multi-sig wrapper to the Hyperliquid API
 * const response = await fetch("https://api.hyperliquid.xyz/exchange", {
 *   method: "POST",
 *   headers: { "Content-Type": "application/json" },
 *   body: JSON.stringify({ action: wrapper, signature, nonce: action.nonce }),
 * });
 * const body = await response.json();
 * ```
 *
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/hypercore/multi-sig
 */
export async function signMultiSigUserSigned(args: {
  /** Array of wallets for multi-sig. First wallet is the leader. */
  signers: readonly [AbstractWallet, ...AbstractWallet[]];
  /** The multi-signature account address. */
  multiSigUser: `0x${string}`;
  /** The action payload (must include `signatureChainId`, `hyperliquidChain`, and `nonce` or `time`). */
  action: {
    signatureChainId: `0x${string}`;
    hyperliquidChain: "Mainnet" | "Testnet";
    [key: string]: unknown;
  } & ({ nonce: number; time?: never } | { time: number; nonce?: never });
  /** Action serialized into the outer multi-sig payload; defaults to `action`. */
  payloadAction?: Record<string, unknown>;
  /** [EIP-712](https://eips.ethereum.org/EIPS/eip-712) type definitions. */
  types: Record<string, readonly { name: string; type: string }[]>;
}): Promise<{ action: MultiSigAction; signature: Signature }> {
  // --- Resolve leader (outer signer) address ---------------
  const leader = requireLeader(args.signers);
  const outerSigner = getWalletAddressSync(leader) ?? (await getWalletAddress(leader));

  // --- Collect inner signatures from all signers -----------
  // Build the multi-sig-extended inner pair ONCE and share it across all signers and the lazy digest
  // thunk, avoiding N+1 object spreads and address lowercasings.
  const inner = buildMultiSigInner({
    action: args.action,
    types: args.types,
    multiSigUser: args.multiSigUser,
    outerSigner,
  });
  const innerDigestThunk = createUserSignedInnerDigestThunk({
    action: args.action,
    types: args.types,
    multiSigUser: args.multiSigUser,
    outerSigner,
    inner,
  });
  const innerSignatures = await Promise.all(
    args.signers.map((signer) =>
      signUserSignedInner({
        signer,
        action: args.action,
        types: args.types,
        multiSigUser: args.multiSigUser,
        outerSigner,
        digestThunk: innerDigestThunk,
        inner,
      }),
    ),
  );

  // --- Build wrapper ---------------------------------------
  const wrapper: MultiSigAction = {
    type: "multiSig",
    signatureChainId: args.action.signatureChainId,
    signatures: innerSignatures,
    payload: {
      multiSigUser: args.multiSigUser.toLowerCase() as `0x${string}`,
      outerSigner,
      action: args.payloadAction ?? args.action,
    },
  };

  // --- Sign wrapper with leader ----------------------------
  const signature = await signMultiSigOuter({
    leader: args.signers[0],
    wrapper,
    nonce: args.action.nonce ?? args.action.time,
    isTestnet: args.action.hyperliquidChain === "Testnet",
  });

  return { action: wrapper, signature };
}

/** Removes leading zeros from a `0x`-prefixed hex scalar without regex on the 15/16 common case. */
function trimHexScalar(hex: `0x${string}`): `0x${string}` {
  if (hex.charCodeAt(2) !== 48 /* '0' */) return hex;
  let i = 3;
  while (i < hex.length && hex.charCodeAt(i) === 48) i++;
  return `0x${hex.slice(i)}` as `0x${string}`;
}

/** Removes leading zeros from signature `r` and `s` (required for multi-sig signatures). */
export function trimSignature(sig: Signature): Signature {
  const r = trimHexScalar(sig.r);
  const s = trimHexScalar(sig.s);
  return { r, s, v: sig.v };
}
