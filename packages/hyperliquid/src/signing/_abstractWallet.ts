/**
 * Abstract wallet interfaces and signing utilities for [EIP-712](https://eips.ethereum.org/EIPS/eip-712) typed data.
 * @module
 */

import { bytesToHex, hexToBytes } from "@noble/hashes/utils.js";
import { HyperliquidError } from "../_errors.ts";

let hexByteLut: string[] | undefined;

/**
 * Encodes 32 bytes starting at `offset` directly as a lowercase `0x`-prefixed 66-character hex
 * string, avoiding intermediate `.subarray()` views and template concatenations on signing hot paths.
 */
export function bytes32ToHex0x(bytes: Uint8Array, offset: number): `0x${string}` {
  let lut = hexByteLut;
  if (lut === undefined) {
    lut = new Array<string>(256);
    for (let i = 0; i < 256; i++) lut[i] = i.toString(16).padStart(2, "0");
    hexByteLut = lut;
  }
  let out = "0x";
  for (let i = 0; i < 32; i++) out += lut[bytes[offset + i]!];
  return out as `0x${string}`;
}

// ============================================================
// Error
// ============================================================

/** Thrown when an error occurs in AbstractWallet operations (e.g., signing, getting address). */
export class AbstractWalletError extends HyperliquidError {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "AbstractWalletError";
  }
}

// ============================================================
// Signer Adapter Infrastructure
// ============================================================

/** Common domain type for EIP-712 typed data signing. */
export interface TypedDataDomain {
  name: string;
  version: string;
  chainId: number;
  verifyingContract: `0x${string}`;
}

/** Common types structure for EIP-712 typed data. */
export interface TypedDataTypes {
  [key: string]: readonly { name: string; type: string }[];
}

/** Arguments passed to {@link Signer.signTypedData}. */
export interface TypedDataArgs {
  domain: TypedDataDomain;
  types: TypedDataTypes;
  primaryType: string;
  message: Record<string, unknown>;
}

/** ECDSA signature components. */
export interface Signature {
  /** First 32-byte component of ECDSA signature. */
  r: `0x${string}`;
  /** Second 32-byte component of ECDSA signature. */
  s: `0x${string}`;
  /** Recovery identifier. */
  v: 27 | 28;
}

/** Uniform interface produced by adapting any {@link AbstractWallet}. */
export interface Signer {
  /** Wallet kind label, used in error messages. */
  readonly kind: "viem-local" | "viem-jsonrpc" | "local-key";
  /** Sign EIP-712 typed data and return the parsed signature. */
  signTypedData(args: TypedDataArgs): Promise<Signature>;
  /**
   * Sign a raw 32-byte digest directly, skipping EIP-712 encoding entirely. Present only when the
   * wallet can do so locally: a viem local account exposes `sign`, and a JSON-RPC-shaped wallet
   * has it too when it wraps one (see {@linkcode embeddedLocalAccount}). A wallet that signs only
   * through a remote endpoint never has it. Takes the digest as bytes so the L1 path avoids a hex
   * round trip per signature; adapters whose wallet speaks hex (`sign({ hash })`) convert here.
   */
  signDigest?(digest: Uint8Array): Promise<Signature>;
  /**
   * Optional synchronous raw-digest signing for ready in-process signers (warmed raw private key
   * wallets and `createFastLocalWallet`). Returns `undefined` while lazy initialization is still
   * pending so callers seamlessly fall through to {@linkcode signDigest}.
   */
  signDigestSync?(digest: Uint8Array): Signature | undefined;
  /** Lowercase wallet address. */
  getAddress(): Promise<`0x${string}`>;
  /** Wallet chain ID as a hex string. */
  getChainId(): Promise<`0x${string}`>;
}

/**
 * Property key for the internal ready-made-{@linkcode Signer} capability. A raw private key passed
 * as `ExchangeSingleWalletConfig.wallet` is carried by an opaque object (see
 * `_privateKeyWallet.ts`) whose only meaningful property is this symbol; {@linkcode createSigner}
 * returns the carried signer as-is instead of running the structural guards, which no
 * string-keyed carrier could satisfy. Package-internal: never re-exported from `mod.ts`.
 */
export const PRIVATE_KEY_SIGNER: unique symbol = Symbol("hyperliquid.privateKeySigner");

/** Internal capability interface for a wallet object carrying a ready-made {@linkcode Signer}. */
export interface PrivateKeySignerCarrier {
  [PRIVATE_KEY_SIGNER]?: Signer;
}

/** Decode one ASCII hex nibble; assumes the caller already validated the character. */
function hexNibble(code: number): number {
  return code < 58 ? code - 48 : (code | 32) - 87;
}

/**
 * Parse a 65-byte hex signature into `{r, s, v}`. Normalizes raw recovery 0/1 to 27/28.
 * Exported (never from `mod.ts`) so the private-key wallet's viem delegation parses identically.
 */
export function parseSignature(hex: `0x${string}`): Signature {
  if (typeof hex !== "string" || hex.length !== 132) {
    throw new AbstractWalletError(
      `Expected 65-byte signature (132 hex chars), got ${typeof hex === "string" ? hex.length : typeof hex}`,
    );
  }
  if (hex.charCodeAt(0) !== 48 || (hex.charCodeAt(1) | 32) !== 120) {
    throw new AbstractWalletError("Expected 65-byte signature starting with 0x");
  }
  for (let i = 2; i < 132; i++) {
    const c = hex.charCodeAt(i);
    if (!((c >= 48 && c <= 57) || (c >= 97 && c <= 102) || (c >= 65 && c <= 70))) {
      throw new AbstractWalletError("Invalid hexadecimal character in 65-byte signature");
    }
  }
  const r = `0x${hex.slice(2, 66)}` as `0x${string}`;
  const s = `0x${hex.slice(66, 130)}` as `0x${string}`;
  let v = (hexNibble(hex.charCodeAt(130)) << 4) | hexNibble(hex.charCodeAt(131));
  if (v === 0 || v === 1) v += 27;
  if (v !== 27 && v !== 28) {
    throw new AbstractWalletError(`Invalid signature recovery value: ${v}, expected 0/1 or 27/28`);
  }
  return { r, s, v };
}

// ============================================================
// Viem JSON-RPC Account
// ============================================================

/** EIP-712 domain type definition; viem wallet adapters require it in `types`. */
const EIP712_DOMAIN_TYPE = [
  { name: "name", type: "string" },
  { name: "version", type: "string" },
  { name: "chainId", type: "uint256" },
  { name: "verifyingContract", type: "address" },
];

/** Cache of viem `types` objects merged with `EIP712Domain` (keyed by the original `types` object identity). */
const viemTypesCache = new WeakMap<TypedDataTypes, TypedDataTypes>();

/**
 * Merges `EIP712Domain` into `types` for viem wallets (memoized per `types` object).
 * Exported (never from `mod.ts`) so the private-key wallet's viem delegation merges identically.
 */
export function mergeViemTypes(types: TypedDataTypes): TypedDataTypes {
  let merged = viemTypesCache.get(types);
  if (merged === undefined) {
    merged = { EIP712Domain: EIP712_DOMAIN_TYPE, ...types };
    viemTypesCache.set(types, merged);
  }
  return merged;
}

/** Viem-style typed data parameters. */
interface ViemTypedDataParams {
  domain: {
    name: string;
    version: string;
    chainId: number;
    verifyingContract: `0x${string}`;
  };
  types: TypedDataTypes;
  primaryType: string;
  message: Record<string, unknown>;
}

/**
 * Abstract interface for a {@link https://viem.sh/docs/accounts/jsonRpc#json-rpc-account | viem JSON-RPC Account}.
 *
 * Detection is structural and by member PRESENCE only — declared parameter counts are never
 * inspected — so a hand-rolled adapter declaring `signTypedData(...args)` or using default
 * parameters (e.g. around an embedded-wallet provider) qualifies just like a real viem client.
 */
export interface AbstractViemJsonRpcAccount {
  /**
   * `options` is not in {@link https://viem.sh/docs/actions/wallet/signTypedData | base viem};
   * accepted for wallet extensions like {@link https://docs.privy.io/wallets/using-wallets/ethereum/sign-typed-data | Privy}.
   */
  signTypedData(params: ViemTypedDataParams, options?: unknown): Promise<`0x${string}`>;
  getAddresses(): Promise<`0x${string}`[]>;
  getChainId(): Promise<number>;
}

/**
 * Structural guard for the JSON-RPC shape: callable `signTypedData` + callable `getAddresses` +
 * callable `getChainId`. Membership only — `Function.length` is deliberately not consulted,
 * because it counts declared parameters before the first default/rest parameter and therefore
 * misreports wrapped or adapted wallets (a `signTypedData(...args)` adapter has length 0).
 * The one shape membership cannot separate — a positional ethers-style `signTypedData(domain,
 * types, value)` — is rejected up front in {@linkcode createSigner}.
 */
function isViemJsonRpc(wallet: AbstractWallet): wallet is AbstractViemJsonRpcAccount {
  return (
    "signTypedData" in wallet &&
    typeof wallet.signTypedData === "function" &&
    "getAddresses" in wallet &&
    typeof wallet.getAddresses === "function" &&
    "getChainId" in wallet &&
    typeof wallet.getChainId === "function"
  );
}

/**
 * A viem `WalletClient` configured with a local account, e.g. `createWalletClient({ account:
 * privateKeyToAccount(key), … })` — the shape wagmi and viem hand around when the key lives in
 * process.
 *
 * Such a client satisfies {@linkcode isViemJsonRpc} unconditionally (it always carries
 * `signTypedData`, `getAddresses` and `getChainId`), so without this it would be adapted as a
 * remote wallet and every L1 action would go through generic typed-data encoding — even though the
 * key is right there and can sign the digest directly.
 */
interface LocalAccountCarrier {
  account?: { type?: string } & AbstractViemLocalAccount & DigestBytesCapable;
}

/**
 * The embedded local account of a JSON-RPC-shaped wallet, when it has one that can sign raw digests.
 *
 * Deliberately narrow: only viem's own `type: "local"` marker counts. A remote account (`type:
 * "json-rpc"`) must keep going through the client, and a wallet whose `account` cannot sign a
 * digest has nothing to offer here.
 */
function embeddedLocalAccount(wallet: AbstractWallet): (AbstractViemLocalAccount & DigestBytesCapable) | undefined {
  const account = (wallet as LocalAccountCarrier).account;
  if (account === undefined || account === null || account.type !== "local") return undefined;
  if (typeof account.address !== "string") return undefined;
  const canSignDigest =
    typeof account.sign === "function" ||
    typeof account[SIGN_DIGEST_BYTES] === "function" ||
    typeof account[SIGN_DIGEST_PARSED] === "function";
  return canSignDigest ? account : undefined;
}

/**
 * Raw-digest signer built from a viem local account, or `undefined` when it cannot sign digests.
 *
 * Shared by {@linkcode adaptViemLocal} and the JSON-RPC adapter, so a local account signs L1
 * digests the same way whether it was passed directly or wrapped in a `WalletClient`.
 */
function digestSignerFor(
  account: AbstractViemLocalAccount & DigestBytesCapable,
): ((digest: Uint8Array) => Promise<Signature>) | undefined {
  // Prefer the parsed-signature sync capability when present and `SIGN_DIGEST_BYTES` was not
  // monkey-patched (tests wrap `SIGN_DIGEST_BYTES` to spy on fast-wallet invocations).
  const parsed = account[SIGN_DIGEST_PARSED];
  if (parsed !== undefined && account[SIGN_DIGEST_BYTES] === parsed.originalBytes) {
    const signParsed = parsed.sign;
    return (digest: Uint8Array): Promise<Signature> => Promise.resolve(signParsed(digest));
  }
  // A wallet carrying the bytes-level capability (the WASM fast wallet) skips the hex conversion
  // the hex-speaking `sign` requires.
  const signDigestBytes = account[SIGN_DIGEST_BYTES];
  if (typeof signDigestBytes === "function") {
    return async (digest: Uint8Array): Promise<Signature> => parseSignature(await signDigestBytes(digest));
  }
  if (typeof account.sign === "function") {
    return async (digest: Uint8Array): Promise<Signature> =>
      parseSignature(await account.sign!({ hash: `0x${bytesToHex(digest)}` }));
  }
  return undefined;
}

/** Synchronous raw-digest signer for local accounts carrying an unpatched {@linkcode SIGN_DIGEST_PARSED}. */
function digestSignerSyncFor(
  account: AbstractViemLocalAccount & DigestBytesCapable,
): ((digest: Uint8Array) => Signature) | undefined {
  const parsed = account[SIGN_DIGEST_PARSED];
  return parsed !== undefined && account[SIGN_DIGEST_BYTES] === parsed.originalBytes ? parsed.sign : undefined;
}

function adaptViemJsonRpc(wallet: AbstractViemJsonRpcAccount): Signer {
  // When the client wraps an in-process key, L1 actions sign the digest through that account.
  // Everything else — typed data, address, chain ID — still goes through the client, so a wallet
  // that switches chains or accounts behaves exactly as it did before.
  const localAccount = embeddedLocalAccount(wallet);
  return {
    kind: "viem-jsonrpc",
    signDigest: localAccount === undefined ? undefined : digestSignerFor(localAccount),
    signDigestSync: localAccount === undefined ? undefined : digestSignerSyncFor(localAccount),
    async signTypedData(args: TypedDataArgs): Promise<Signature> {
      const hex = await wallet.signTypedData({
        domain: args.domain,
        types: mergeViemTypes(args.types),
        primaryType: args.primaryType,
        message: args.message,
      });
      return parseSignature(hex);
    },
    async getAddress(): Promise<`0x${string}`> {
      const addresses = await wallet.getAddresses();
      if (!addresses.length) throw new AbstractWalletError("Wallet returned no addresses");
      return addresses[0].toLowerCase() as `0x${string}`;
    },
    async getChainId(): Promise<`0x${string}`> {
      const id = await wallet.getChainId();
      return `0x${id.toString(16)}`;
    },
  };
}

// ============================================================
// Viem Local Account
// ============================================================

/**
 * Abstract interface for a {@link https://viem.sh/docs/accounts/local | viem Local Account}.
 *
 * Detection is structural and by member PRESENCE only — declared parameter counts are never
 * inspected — so a custom signer (HSM, MPC, remote service) or a wrapped adapter declaring
 * `signTypedData(...args)` or default parameters qualifies just like a real viem account.
 */
export interface AbstractViemLocalAccount {
  /**
   * `options` is not in {@link https://viem.sh/docs/actions/wallet/signTypedData | base viem};
   * accepted for wallet extensions like {@link https://docs.privy.io/wallets/using-wallets/ethereum/sign-typed-data | Privy}.
   */
  signTypedData(params: ViemTypedDataParams, options?: unknown): Promise<`0x${string}`>;
  /**
   * Optional raw-digest signing, matching {@link https://viem.sh/docs/accounts/local#sign-optional | viem's
   * `LocalAccount.sign`}. When present, L1 action signing uses it to sign the action's EIP-712 digest
   * directly — skipping the generic typed-data encoding — while producing a byte-identical signature.
   * Wallets without it (or JSON-RPC wallets) are unaffected and keep going through `signTypedData`.
   */
  sign?(args: { hash: `0x${string}` }): Promise<`0x${string}`>;
  address: `0x${string}`;
}

/**
 * Property key for the internal bytes-level raw-digest capability. `createFastLocalWallet` carries
 * it, so the L1 signing path hands the WASM signer the 32 digest bytes directly instead of paying
 * a hex encode in the adapter and a hex decode in the wallet for every signature. Package-internal:
 * not part of {@linkcode AbstractViemLocalAccount} and never re-exported from `mod.ts` — external
 * wallets keep exposing hex `sign`, which the adapter converts.
 */
export const SIGN_DIGEST_BYTES: unique symbol = Symbol("hyperliquid.signDigestBytes");

/**
 * Property key for the internal synchronous parsed-signature capability. `createFastLocalWallet`
 * carries it alongside {@linkcode SIGN_DIGEST_BYTES} so the L1 signing path returns `{ r, s, v }`
 * directly without a 132-char hex join + `parseSignature` round trip or extra microtask hops.
 * Package-internal: never re-exported from `mod.ts`.
 */
export const SIGN_DIGEST_PARSED: unique symbol = Symbol("hyperliquid.signDigestParsed");

/** Internal capability interface for a wallet that can sign a raw digest given as bytes. */
export interface DigestBytesCapable {
  [SIGN_DIGEST_BYTES]?(digest: Uint8Array): Promise<`0x${string}`>;
  [SIGN_DIGEST_PARSED]?: {
    readonly originalBytes: (digest: Uint8Array) => Promise<`0x${string}`>;
    readonly sign: (digest: Uint8Array) => Signature;
  };
}

/**
 * Structural guard for the local shape: callable `signTypedData` + string `address`. Membership
 * only — see {@linkcode isViemJsonRpc} for why `Function.length` is deliberately not consulted.
 */
function isViemLocal(wallet: AbstractWallet): wallet is AbstractViemLocalAccount {
  return (
    "signTypedData" in wallet &&
    typeof wallet.signTypedData === "function" &&
    "address" in wallet &&
    typeof wallet.address === "string"
  );
}

function adaptViemLocal(wallet: AbstractViemLocalAccount): Signer {
  return {
    kind: "viem-local",
    async signTypedData(args: TypedDataArgs): Promise<Signature> {
      const hex = await wallet.signTypedData({
        domain: args.domain,
        types: mergeViemTypes(args.types),
        primaryType: args.primaryType,
        message: args.message,
      });
      return parseSignature(hex);
    },
    // A viem local account can sign a raw 32-byte digest locally; wire that up so callers with a
    // precomputed digest can skip the typed-data encoding round trip entirely.
    signDigest: digestSignerFor(wallet as AbstractViemLocalAccount & DigestBytesCapable),
    signDigestSync: digestSignerSyncFor(wallet as AbstractViemLocalAccount & DigestBytesCapable),
    getAddress(): Promise<`0x${string}`> {
      return Promise.resolve(wallet.address.toLowerCase() as `0x${string}`);
    },
    getChainId(): Promise<`0x${string}`> {
      // Local accounts have no notion of chain; default to "0x1".
      return Promise.resolve("0x1");
    },
  };
}

// ============================================================
// AbstractWallet & Dispatcher
// ============================================================

/** Abstract interface for a wallet that can sign typed data. */
export type AbstractWallet = AbstractViemJsonRpcAccount | AbstractViemLocalAccount;

/** Cache of wallet adapters (keyed by wallet object identity; adaptation re-runs structural guards). */
const adapterCache = new WeakMap<AbstractWallet, Signer>();

/** Adapt a wallet of any supported kind to the uniform {@link Signer} interface (memoized per wallet object). */
function adapt(wallet: AbstractWallet): Signer {
  let signer = adapterCache.get(wallet);
  if (signer === undefined) {
    signer = createSigner(wallet);
    adapterCache.set(wallet, signer);
  }
  return signer;
}

/**
 * Build the uniform {@link Signer} adapter for a wallet of any supported kind.
 *
 * Only viem-shaped wallets are supported: `signTypedData` must take a single params object
 * (`{ domain, types, primaryType, message }`). The guards match on member presence, never on
 * declared parameter count — but a positional ethers-style `signTypedData(domain, types, value)`
 * would satisfy the local guard's membership and then fail cryptically at sign time (its first
 * positional argument would receive the whole params object). Declaring >= 3 parameters is a
 * signature no viem-style wallet or adapter has, so that shape is rejected up front with an
 * explanation instead. When neither guard matches, the error enumerates exactly which members
 * are missing so an integrator can fix their adapter from the message alone.
 *
 * @throws {AbstractWalletError} If the wallet is ethers-shaped or matches neither supported shape.
 */
function createSigner(wallet: AbstractWallet): Signer {
  // A carrier produced from a raw private key (`_privateKeyWallet.ts`) brings its own signer;
  // return it before the structural guards, none of which a key-carrying object could satisfy.
  const carried = (wallet as PrivateKeySignerCarrier)[PRIVATE_KEY_SIGNER];
  if (carried !== undefined) return carried;
  const signTypedData = (wallet as Partial<Record<"signTypedData", unknown>>).signTypedData;
  if (typeof signTypedData === "function" && signTypedData.length >= 3) {
    throw new AbstractWalletError(
      "Failed to adapt wallet: signTypedData declares 3+ parameters, which looks like the positional" +
        " ethers-style signTypedData(domain, types, value). That shape is not supported — provide a" +
        " viem-style wallet whose signTypedData takes a single params object" +
        " ({ domain, types, primaryType, message }), or wrap the wallet in an adapter with that signature.",
    );
  }
  if (isViemJsonRpc(wallet)) return adaptViemJsonRpc(wallet);
  if (isViemLocal(wallet)) return adaptViemLocal(wallet);
  // Neither guard matched. Enumerate what is missing — for BOTH shapes, whatever the entry
  // point of the failure: an integrator must be able to fix the adapter from the message
  // alone, in one iteration (JSON-RPC needs callable signTypedData + getAddresses +
  // getChainId; local needs callable signTypedData + a string address).
  const members = wallet as Partial<Record<"getAddresses" | "getChainId" | "address", unknown>>;
  const jsonRpcMissing = (["getAddresses", "getChainId"] as const)
    .filter((name) => typeof members[name] !== "function")
    .map((name) => `callable ${name} (found ${typeof members[name]})`);
  if (typeof signTypedData !== "function") {
    // The other members are enumerated too: a wallet already carrying getAddresses and
    // getChainId (or a string address) learns that adding viem-style signTypedData alone
    // completes its shape.
    const jsonRpcRest = jsonRpcMissing.length === 0 ? "nothing else" : jsonRpcMissing.join(" and ");
    const localRest =
      typeof members.address === "string"
        ? "nothing else"
        : `a string address property (found ${typeof members.address})`;
    throw new AbstractWalletError(
      `Failed to adapt wallet: no callable signTypedData (found ${typeof signTypedData}). A supported wallet` +
        " exposes viem-style signTypedData({ domain, types, primaryType, message }) plus either callable" +
        " getAddresses and getChainId (JSON-RPC shape) or a string address property (local shape). Besides" +
        ` signTypedData, the JSON-RPC shape is missing ${jsonRpcRest}; the local shape is missing ${localRest}.`,
    );
  }
  throw new AbstractWalletError(
    "Failed to adapt wallet: signTypedData is callable, but the wallet completes neither supported" +
      ` shape. The JSON-RPC shape is missing ${jsonRpcMissing.join(" and ")};` +
      ` the local shape is missing a string address property (found ${typeof members.address}).` +
      " Add one of those member sets to the wallet or its adapter.",
  );
}

// ============================================================
// Public API
// ============================================================

/** Cache of declared field names per EIP-712 type-fields array (keyed by array object identity). */
const typeFieldNamesCache = new WeakMap<readonly { name: string; type: string }[], Set<string>>();

/** Cache of wallet address promises (dedupes concurrent lookups, e.g. a live `eth_accounts` RPC per order). */
const addressCache = new WeakMap<AbstractWallet, Promise<`0x${string}`>>();

/** Cache of wallet chain ID promises. */
const chainIdCache = new WeakMap<AbstractWallet, Promise<`0x${string}`>>();

/**
 * Resolved wallet addresses for stable-identity wallets. Lets {@linkcode getWalletAddress} return a
 * settled value without awaiting the cached promise (an async hop) or re-deriving identity stability.
 */
const resolvedAddressCache = new WeakMap<AbstractWallet, `0x${string}`>();

/** Resolved chain IDs for stable-identity wallets — see {@linkcode resolvedAddressCache}. */
const resolvedChainIdCache = new WeakMap<AbstractWallet, `0x${string}`>();

/**
 * Returns the cached promise for a wallet, computing and caching it on first use.
 *
 * `stable` decides how long a *fulfilled* value may be reused:
 * - `true` — keep it for the life of the wallet object. Only correct when the answer cannot
 *   change: a viem local account carries a fixed address and has no notion of chain. The settled
 *   value is also recorded in `resolvedCache`, unlocking the synchronous fast path in the callers.
 * - `false` — evict as soon as the promise settles. A JSON-RPC wallet is a live connection whose
 *   selected account and network the user can change at any moment, so a fulfilled value must
 *   never outlive the call that produced it. Concurrent callers (a burst of orders sharing one
 *   wallet) still collapse onto a single round trip, which is where the cost actually was;
 *   the next burst re-reads the live value instead of signing against a stale one.
 *
 * A rejected promise is always evicted (and never reaches `resolvedCache`), so a transient
 * failure can be retried.
 */
function cachedPerWallet<T>(
  cache: WeakMap<AbstractWallet, Promise<T>>,
  wallet: AbstractWallet,
  stable: boolean,
  compute: () => Promise<T>,
  resolvedCache?: WeakMap<AbstractWallet, T>,
): Promise<T> {
  const cached = cache.get(wallet);
  if (cached !== undefined) return cached;

  const promise = compute();
  cache.set(wallet, promise);
  // Compare before deleting: a later call may already have replaced this entry.
  const evict = (): void => {
    if (cache.get(wallet) === promise) cache.delete(wallet);
  };
  if (stable) promise.then((value) => resolvedCache?.set(wallet, value), evict);
  else promise.then(evict, evict);
  return promise;
}

/** True when a wallet's address and chain cannot change under us, making a fulfilled value reusable. */
function hasStableIdentity(wallet: AbstractWallet): boolean {
  // `local-key` (a raw private key carried by `_privateKeyWallet.ts`) is exactly as stable as a
  // viem local account: fixed address, and no notion of chain ("0x1").
  const kind = adapt(wallet).kind;
  return kind === "viem-local" || kind === "local-key";
}

/**
 * Signs [EIP-712](https://eips.ethereum.org/EIPS/eip-712) typed data using the provided wallet.
 *
 * @param args The wallet, domain, types, primary type, and message to sign.
 * @return The ECDSA signature components.
 *
 * @throws {AbstractWalletError} If the wallet type is unknown or signing fails.
 */
export async function signTypedData(args: {
  wallet: AbstractWallet;
  domain: TypedDataDomain;
  types: TypedDataTypes;
  primaryType: string;
  message: Record<string, unknown>;
}): Promise<Signature> {
  try {
    // Filter message to only contain fields defined in types (required by some wallets)
    const typeFields = args.types[args.primaryType];
    let message = args.message;
    if (typeFields) {
      let fieldNames = typeFieldNamesCache.get(typeFields);
      if (fieldNames === undefined) {
        fieldNames = new Set(typeFields.map((f) => f.name));
        typeFieldNamesCache.set(typeFields, fieldNames);
      }
      // Fast path: skip the rebuild when every message key is already declared
      let needsFilter = false;
      for (const key in message) {
        if (!fieldNames.has(key)) {
          needsFilter = true;
          break;
        }
      }
      if (needsFilter) {
        const filtered: Record<string, unknown> = {};
        for (const key in message) {
          if (Object.hasOwn(message, key) && fieldNames.has(key)) {
            // Assignment is the fast path; a declared `__proto__` field would set the prototype
            // instead of an own property, so only that key is defined explicitly.
            if (key === "__proto__") {
              Object.defineProperty(filtered, key, {
                value: message[key],
                enumerable: true,
                configurable: true,
                writable: true,
              });
            } else {
              filtered[key] = message[key];
            }
          }
        }
        message = filtered;
      }
    }

    return await adapt(args.wallet).signTypedData({
      domain: args.domain,
      types: args.types,
      primaryType: args.primaryType,
      message,
    });
  } catch (error) {
    if (error instanceof AbstractWalletError) throw error;
    throw new AbstractWalletError(`Failed to sign the typed data using the wallet`, { cause: error });
  }
}

/**
 * Signs a raw 32-byte digest directly when the wallet supports it (a viem local account exposing
 * `sign`), bypassing EIP-712 encoding. Returns `undefined` for wallets without that capability —
 * wallets that can only sign remotely among them — so the caller can fall back to
 * {@linkcode signTypedData}.
 *
 * Internal to the signing module: the caller is responsible for computing a digest that is
 * byte-identical to what the typed-data path would have produced.
 *
 * @param args The wallet and the digest to sign.
 * @return The ECDSA signature components, or `undefined` when raw-digest signing is unsupported.
 *
 * @throws {AbstractWalletError} If the wallet type is unknown or signing fails.
 */
export async function signRawDigest(args: {
  /** Wallet to sign the digest. */
  wallet: AbstractWallet;
  /** The 32-byte digest to sign. */
  digest: `0x${string}`;
}): Promise<Signature | undefined> {
  return signRawDigestBytes({ wallet: args.wallet, digest: () => hexToBytes(args.digest.slice(2)) });
}

/**
 * Bytes-level, lazy variant of {@linkcode signRawDigest}. The digest is produced by a thunk that
 * runs ONLY after the wallet's raw-digest capability is confirmed — a wallet without it (every
 * JSON-RPC wallet) returns `undefined` without paying for a digest that would be discarded.
 * Package-internal — not re-exported from `mod.ts`.
 *
 * @param args The wallet and a thunk producing the 32-byte digest.
 * @return The ECDSA signature components, or `undefined` when raw-digest signing is unsupported.
 *
 * @throws {AbstractWalletError} If the wallet type is unknown or signing fails.
 */
export async function signRawDigestBytes(args: {
  /** Wallet to sign the digest. */
  wallet: AbstractWallet;
  /** Produces the 32-byte digest; invoked only when the wallet can sign it. */
  digest: () => Uint8Array;
}): Promise<Signature | undefined> {
  const signer = adapt(args.wallet);
  const signDigest = signer.signDigest;
  if (signDigest === undefined) return undefined;
  try {
    const digestBytes = args.digest();
    const syncSig = signer.signDigestSync?.(digestBytes);
    if (syncSig !== undefined) return syncSig;
    return await signDigest(digestBytes);
  } catch (error) {
    if (error instanceof AbstractWalletError) throw error;
    throw new AbstractWalletError(`Failed to sign the digest using the wallet`, { cause: error });
  }
}

/**
 * Synchronous raw-digest signing for ready in-process signers (warmed raw key or
 * `createFastLocalWallet`). Returns `undefined` if the wallet requires async signing or lazy init.
 * Package-internal — not re-exported from `mod.ts`.
 */
export function signRawDigestBytesSync(wallet: AbstractWallet, digest: () => Uint8Array): Signature | undefined {
  const signDigestSync = adapt(wallet).signDigestSync;
  if (signDigestSync === undefined) return undefined;
  try {
    return signDigestSync(digest());
  } catch (error) {
    if (error instanceof AbstractWalletError) throw error;
    throw new AbstractWalletError(`Failed to sign the digest using the wallet`, { cause: error });
  }
}

/**
 * Synchronous lookup of a stable-identity wallet's already-resolved lowercase address.
 * Returns `undefined` when the address is not yet cached or the wallet's identity is dynamic.
 * Package-internal — not re-exported from `mod.ts`.
 */
export function getWalletAddressSync(wallet: AbstractWallet): `0x${string}` | undefined {
  return resolvedAddressCache.get(wallet);
}

/**
 * Whether the wallet can sign a raw 32-byte digest locally (memoized per wallet object by the
 * adapter cache). Package-internal — not re-exported from `mod.ts`: callers use it to skip
 * COMPUTING a digest the wallet would only discard, when the digest is data-dependent enough
 * that the lazy-thunk form of {@linkcode signRawDigestBytes} cannot express the fallback
 * (the user-signed path, where an unencodable action must still reach `signTypedData`).
 * Signing itself still goes through {@linkcode signRawDigestBytes}.
 *
 * @param wallet The wallet to inspect.
 * @return `true` when {@linkcode signRawDigestBytes} would sign for this wallet.
 *
 * @throws {AbstractWalletError} If the wallet type is unknown.
 */
export function canSignRawDigest(wallet: AbstractWallet): boolean {
  return adapt(wallet).signDigest !== undefined;
}

/**
 * Gets the lowercase wallet address from various wallet types.
 *
 * Concurrent calls for the same wallet share a single lookup. For a local account the resolved
 * address is reused thereafter; for a JSON-RPC wallet it is re-read on the next call, because the
 * user may have switched accounts in the meantime.
 *
 * @param wallet The wallet to query.
 * @return The lowercase wallet address as a hex string.
 *
 * @throws {AbstractWalletError} If getting the address fails or the wallet type is unknown.
 */
export async function getWalletAddress(wallet: AbstractWallet): Promise<`0x${string}`> {
  // Fast path: a settled stable-identity value — return it without the await hop and without
  // re-evaluating `hasStableIdentity`. Pending and non-stable wallets fall through unchanged.
  const resolved = resolvedAddressCache.get(wallet);
  if (resolved !== undefined) return resolved;
  try {
    return await cachedPerWallet(
      addressCache,
      wallet,
      hasStableIdentity(wallet),
      () => adapt(wallet).getAddress(),
      resolvedAddressCache,
    );
  } catch (error) {
    if (error instanceof AbstractWalletError) throw error;
    throw new AbstractWalletError("Failed to get an address from the wallet", { cause: error });
  }
}

/**
 * Gets the chain ID of the wallet.
 *
 * For wallets that have no notion of chain (e.g., a viem local account), defaults to `"0x1"`.
 *
 * Concurrent calls for the same wallet share a single lookup. For a local account the answer is a
 * constant and is reused; for a JSON-RPC wallet it is re-read on the next call, because the user may
 * have switched networks — and this value becomes the EIP-712 domain `chainId`, so a stale one would
 * produce a signature for the wrong chain.
 *
 * @param wallet The wallet to query.
 * @return The chain ID as a hex string.
 *
 * @throws {AbstractWalletError} If getting the chain ID fails or the wallet type is unknown.
 */
export async function getWalletChainId(wallet: AbstractWallet): Promise<`0x${string}`> {
  // Fast path: a settled stable-identity value — return it without the await hop and without
  // re-evaluating `hasStableIdentity`. Pending and non-stable wallets fall through unchanged.
  const resolved = resolvedChainIdCache.get(wallet);
  if (resolved !== undefined) return resolved;
  try {
    return await cachedPerWallet(
      chainIdCache,
      wallet,
      hasStableIdentity(wallet),
      () => adapt(wallet).getChainId(),
      resolvedChainIdCache,
    );
  } catch (error) {
    if (error instanceof AbstractWalletError) throw error;
    throw new AbstractWalletError("Failed to get the chain ID from the wallet", { cause: error });
  }
}
