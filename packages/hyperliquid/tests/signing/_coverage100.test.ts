/**
 * Offline unit tests targeting 100% line and function coverage across Group A
 * (signing modules and base schema fast-parser).
 * @module
 */

import { describe, expect, mock, spyOn, test } from "bun:test";
import * as originalNobleSecp256k1 from "@noble/curves/secp256k1.js";
import { keccak_256 } from "@noble/hashes/sha3.js";
import * as originalViemAccounts from "viem/accounts";
import * as v from "valibot";

import { FAST_ACCEPT, fastParseOutcome, isAbortSignal, parse } from "../../src/_base.ts";
import {
  type AbstractViemLocalAccount,
  type AbstractWallet,
  AbstractWalletError,
  canSignRawDigest,
  type DigestBytesCapable,
  PRIVATE_KEY_SIGNER,
  type PrivateKeySignerCarrier,
  SIGN_DIGEST_BYTES,
  SIGN_DIGEST_PARSED,
  type Signature,
  signRawDigestBytes,
  signRawDigestBytesSync,
  signTypedData,
} from "../../src/signing/_abstractWallet.ts";
import { CanonicalizeError, canonicalize } from "../../src/signing/_canonicalize.ts";
import { createMultiSigDigest, createUserSignedDigestBytes } from "../../src/signing/_fastDigest.ts";
import { _setEccLoaderForTests, createFastLocalWallet } from "../../src/signing/_fastWallet.ts";
import {
  _setKeccakLoaderForTests,
  createKeccakPrefix,
  keccak256,
  preloadWasmKeccak,
} from "../../src/signing/_keccak.ts";
import { type L1Value, MsgpackWriter, type MsgpackValue, RawMsgpack } from "../../src/signing/_msgpack.ts";
import { signMultiSigL1 } from "../../src/signing/_multiSig.ts";
import {
  _setPrivateKeyBackendLoaderForTests,
  createPrivateKeyWallet,
  getWalletChainId,
  preloadPrivateKeyWallet,
} from "../../src/signing/_privateKeyWallet.ts";

// Snapshot original module exports at load time so `mock.module` can restore them cleanly.
const ORIGINAL_VIEM_ACCOUNTS = { ...originalViemAccounts };
const ORIGINAL_NOBLE_SECP256K1 = { ...originalNobleSecp256k1 };

// Default Foundry/Anvil account #0 (0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266).
const ANVIL_ACCOUNT_0 = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80" as const;
const ZERO_ADDRESS = "0x0000000000000000000000000000000000000000" as const;
const VALID_SIG_HEX = `0x${"11".repeat(32)}${"22".repeat(32)}1b` as const;
const VALID_SIG: Signature = {
  r: `0x${"11".repeat(32)}`,
  s: `0x${"22".repeat(32)}`,
  v: 27,
};

function throwNonError(value: unknown): never {
  throw value;
}

// ============================================================
// 1. src/signing/_msgpack.ts
// ============================================================

describe("src/signing/_msgpack.ts coverage", () => {
  test("strict value() splices RawMsgpack bytes verbatim", () => {
    const writer = new MsgpackWriter();
    const raw = new Uint8Array([0xde, 0x00, 0x01, 0xa1, 0x61, 0x01]);
    writer.value(new RawMsgpack(raw) as unknown as MsgpackValue);
    expect(writer.view()).toEqual(raw);
  });

  test("stringHeader writes str32 header for >= 65536-byte non-ASCII UTF-8 strings", () => {
    const writer = new MsgpackWriter();
    const str = "é".repeat(32768); // 32768 chars, 65536 UTF-8 bytes
    writer.value(str);
    const bytes = writer.view();
    expect(bytes[0]).toBe(0xdb);
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    expect(view.getUint32(1)).toBe(65536);
    expect(bytes.length).toBe(5 + 65536);
  });

  test("string() and stringHeader() reject sizes >= 2^32", () => {
    const writer = new MsgpackWriter();

    // string() length >= 2^32 reached via Object.keys returning an oversized key-like object
    const originalKeys = Object.keys;
    Object.keys = (() => [{ length: 4294967296 }]) as unknown as typeof Object.keys;
    try {
      expect(() => writer.value({})).toThrow("Cannot safely encode string with size larger than 32 bits");
    } finally {
      Object.keys = originalKeys;
    }

    // stringHeader() length >= 2^32 reached when TextEncoder.encode yields >= 2^32 bytes
    const originalEncode = TextEncoder.prototype.encode;
    TextEncoder.prototype.encode = (() => ({ length: 4294967296 })) as unknown as typeof originalEncode;
    try {
      writer.reset();
      expect(() => writer.value("é")).toThrow("Cannot safely encode string with size larger than 32 bits");
    } finally {
      TextEncoder.prototype.encode = originalEncode;
    }
  });

  test("binary(), array(), and arrayL1() reject sizes >= 2^32 and arrayL1() encodes array32", () => {
    const writer = new MsgpackWriter();

    const oversizedBin = Object.create(Uint8Array.prototype, {
      length: { value: 4294967296 },
    }) as Uint8Array;
    expect(() => writer.value(oversizedBin)).toThrow("Cannot safely encode Uint8Array with size larger than 32 bits");

    const oversizedArr = new Proxy([] as MsgpackValue[], {
      get(target, prop, receiver) {
        if (prop === "length") return 4294967296;
        return Reflect.get(target, prop, receiver);
      },
    });
    writer.reset();
    expect(() => writer.value(oversizedArr)).toThrow("Cannot safely encode array with size larger than 32 bits");

    writer.reset();
    expect(() => writer.valueL1(oversizedArr as unknown as L1Value)).toThrow(
      "Cannot safely encode array with size larger than 32 bits",
    );

    // arrayL1() 32-bit header (>= 65536 items)
    writer.reset();
    writer.valueL1(new Array<number>(65536).fill(0));
    const arrBytes = writer.view();
    expect(arrBytes[0]).toBe(0xdd);
    expect(new DataView(arrBytes.buffer, arrBytes.byteOffset, arrBytes.byteLength).getUint32(1)).toBe(65536);
    expect(arrBytes.length).toBe(5 + 65536);
  });

  test("map(), mapL1(), expandMapHeader(), mapL1Exotic(), and mapL1Counted() handle map32 and >= 2^32 guards", () => {
    const writer = new MsgpackWriter();

    // 65536-entry map through both plain mapL1 (expandMapHeader 0xdf) and exotic mapL1Exotic (mapL1Counted 0xdf)
    const bigMap: Record<string, number> = {};
    for (let i = 0; i < 65536; i++) bigMap[`k${i}`] = 0;

    writer.valueL1(bigMap);
    const plainBytes = writer.view();
    expect(plainBytes[0]).toBe(0xdf);
    expect(new DataView(plainBytes.buffer, plainBytes.byteOffset, plainBytes.byteLength).getUint32(1)).toBe(65536);

    class ExoticMap {}
    Object.setPrototypeOf(bigMap, ExoticMap.prototype);
    writer.reset();
    writer.valueL1(bigMap);
    const exoticBytes = writer.view();
    expect(exoticBytes[0]).toBe(0xdf);
    expect(new DataView(exoticBytes.buffer, exoticBytes.byteOffset, exoticBytes.byteLength).getUint32(1)).toBe(65536);

    // map() and mapL1Exotic() >= 2^32 guards via Object.keys
    const originalKeys = Object.keys;
    Object.keys = (() => ({ length: 4294967296 })) as unknown as typeof Object.keys;
    try {
      writer.reset();
      expect(() => writer.value({})).toThrow("Cannot safely encode map with size larger than 32 bits");

      writer.reset();
      expect(() => writer.valueL1(new Date() as unknown as L1Value)).toThrow(
        "Cannot safely encode map with size larger than 32 bits",
      );
    } finally {
      Object.keys = originalKeys;
    }

    // expandMapHeader() >= 2^32 guard (for..in cannot yield 2^32 keys in JS, so exercise the method directly)
    writer.reset();
    const internal = writer as unknown as { expandMapHeader(headerAt: number, count: number): void };
    expect(() => internal.expandMapHeader(0, 4294967296)).toThrow(
      "Cannot safely encode map with size larger than 32 bits",
    );
  });
});

// ============================================================
// 2. src/_base.ts
// ============================================================

describe("src/_base.ts coverage", () => {
  test("unsupported pipe validation, pipe transformation, unknown pipe item kind, and unsupported base schema return uncompiled", () => {
    expect(fastParseOutcome(v.pipe(v.string(), v.startsWith("a")), "ab")).toEqual({ kind: "uncompiled" });
    expect(fastParseOutcome(v.pipe(v.string(), v.trim()), " x ")).toEqual({ kind: "uncompiled" });
    expect(fastParseOutcome(v.bigint(), 1n)).toEqual({ kind: "uncompiled" });

    const unknownPipeItem = {
      kind: "schema",
      type: "string",
      pipe: [v.string(), { kind: "custom_kind", type: "custom" }],
    } as unknown as v.GenericSchema;
    expect(fastParseOutcome(unknownPipeItem, "x")).toEqual({ kind: "uncompiled" });
  });

  test("to_number, to_string, parse_json, and stringify_json catch arms reject Errors and rethrow non-Errors", () => {
    const toNumberThrows = v.pipe(
      v.string(),
      v.transform(() => Object.create(null)),
      v.toNumber(),
    );
    expect(fastParseOutcome(toNumberThrows, "x")).toEqual({ kind: "reject" });

    const toStringThrows = v.pipe(
      v.string(),
      v.transform(() => Object.create(null)),
      v.toString(),
    );
    expect(fastParseOutcome(toStringThrows, "x")).toEqual({ kind: "reject" });

    const parseJsonNonError = v.pipe(v.string(), v.parseJson({ reviver: () => throwNonError("reviver-non-error") }));
    expect(() => fastParseOutcome(parseJsonNonError, "1")).toThrow("reviver-non-error");

    const stringifyBigInt = v.pipe(
      v.string(),
      v.transform(() => 1n),
      v.stringifyJson(),
    );
    expect(fastParseOutcome(stringifyBigInt, "x")).toEqual({ kind: "reject" });

    const stringifyNonError = v.pipe(
      v.string(),
      v.transform(() => ({ toJSON: () => throwNonError("tojson-non-error") })),
      v.stringifyJson(),
    );
    expect(() => fastParseOutcome(stringifyNonError, "x")).toThrow("tojson-non-error");
  });

  test("FAST_ACCEPT on an uncompilable structure falls back cleanly when accept returns false", () => {
    const leaf = Object.assign(v.pipe(v.string(), v.trim()), {
      [FAST_ACCEPT]: (val: unknown): boolean => val === "ok",
    });
    expect(fastParseOutcome(leaf, "ok")).toEqual({ kind: "ok", value: "ok" });
    expect(fastParseOutcome(leaf, " ok ")).toEqual({ kind: "fallback" });
    expect(parse(leaf, " ok ")).toBe("ok");
  });

  test("standalone nullish without default, object function defaults, and KIND_OPTIONAL_GENERIC object entries", () => {
    const standaloneNullish = v.nullish(v.string());
    expect(fastParseOutcome(standaloneNullish, undefined)).toEqual({ kind: "ok", value: undefined });
    expect(fastParseOutcome(standaloneNullish, null)).toEqual({ kind: "ok", value: null });
    expect(fastParseOutcome(standaloneNullish, "hi")).toEqual({ kind: "ok", value: "hi" });
    expect(fastParseOutcome(standaloneNullish, 123)).toEqual({ kind: "reject" });

    const fnDefaultObj = v.object({ a: v.optional(v.string(), () => "x") });
    expect(fastParseOutcome(fnDefaultObj, {})).toEqual({ kind: "uncompiled" });

    const exactOptObj = v.object({ a: v.exactOptional(v.string()) });
    expect(fastParseOutcome(exactOptObj, {})).toEqual({ kind: "uncompiled" });

    const pipedOptionalObj = v.object({
      a: v.pipe(
        v.optional(v.string()),
        v.transform((x) => x ?? "none"),
      ),
    });
    expect(fastParseOutcome(pipedOptionalObj, { a: undefined })).toEqual({ kind: "ok", value: { a: "none" } });
    expect(fastParseOutcome(pipedOptionalObj, {})).toEqual({ kind: "ok", value: {} });
    expect(fastParseOutcome(pipedOptionalObj, { a: "hi" })).toEqual({ kind: "ok", value: { a: "hi" } });
  });

  test("isAbortSignal checks structural signal shape across realms", () => {
    expect(isAbortSignal(new AbortController().signal)).toBe(true);
    expect(isAbortSignal({ aborted: false, addEventListener: () => {} })).toBe(true);
    expect(isAbortSignal(null)).toBe(false);
    expect(isAbortSignal({})).toBe(false);
  });
});

// ============================================================
// 3. src/signing/_privateKeyWallet.ts
// ============================================================

/** `tiny-secp256k1` whose `pointFromScalar` works for the self-check, then returns `point`. */
function derivesOnce<T extends { pointFromScalar: (d: Uint8Array, compressed?: boolean) => Uint8Array | null }>(
  real: T,
  point: Uint8Array | null,
): T {
  let calls = 0;
  return { ...real, pointFromScalar: (d, compressed) => (calls++ === 0 ? real.pointFromScalar(d, compressed) : point) };
}

describe("src/signing/_privateKeyWallet.ts coverage", () => {
  test("getWalletChainId rejects malformed private key string", async () => {
    await expect(getWalletChainId("0xinvalid" as `0x${string}`)).rejects.toThrow(AbstractWalletError);
  });

  test("wasmBackend rejects failed public-key derivation", async () => {
    const real = await import("tiny-secp256k1");
    try {
      _setPrivateKeyBackendLoaderForTests(() => Promise.resolve(derivesOnce(real, null)));
      await expect(preloadPrivateKeyWallet(createPrivateKeyWallet(ANVIL_ACCOUNT_0))).rejects.toThrow(
        "Failed to derive the public key from the private key",
      );

      _setPrivateKeyBackendLoaderForTests(() => Promise.resolve(derivesOnce(real, new Uint8Array(33))));
      await expect(preloadPrivateKeyWallet(createPrivateKeyWallet(ANVIL_ACCOUNT_0))).rejects.toThrow(
        "Failed to derive the public key from the private key",
      );
    } finally {
      _setPrivateKeyBackendLoaderForTests(undefined);
    }
  });

  test("settled signDigest succeeds and rejects malformed WASM signatures", async () => {
    const real = await import("tiny-secp256k1");
    let armed = false;
    try {
      _setPrivateKeyBackendLoaderForTests(() =>
        Promise.resolve({
          isPrivate: (d: Uint8Array) => real.isPrivate(d),
          pointFromScalar: (d: Uint8Array, compressed?: boolean) => real.pointFromScalar(d, compressed),
          signRecoverable: (h: Uint8Array, d: Uint8Array) => {
            if (!armed) return real.signRecoverable(h, d);
            return { signature: new Uint8Array(32), recoveryId: 0 };
          },
        }),
      );

      const wallet = createPrivateKeyWallet(ANVIL_ACCOUNT_0);
      await preloadPrivateKeyWallet(wallet);
      const signer = (wallet as unknown as PrivateKeySignerCarrier)[PRIVATE_KEY_SIGNER]!;

      // Direct signDigest on a settled backend hits the fast Promise.resolve branch
      const sig = await signer.signDigest!(new Uint8Array(32).fill(0x11));
      expect(sig.v === 27 || sig.v === 28).toBe(true);

      // Armed bad signature hits wasmBackend validation error + settled signDigest catch branch
      armed = true;
      await expect(signer.signDigest!(new Uint8Array(32).fill(0x22))).rejects.toThrow(
        "tiny-secp256k1 returned a signature that cannot be recovered",
      );
    } finally {
      _setPrivateKeyBackendLoaderForTests(undefined);
    }
  });

  test("jsBackend rejects malformed @noble/curves signatures", async () => {
    try {
      _setPrivateKeyBackendLoaderForTests(() => Promise.resolve(undefined));
      mock.module("@noble/curves/secp256k1.js", () => ({
        ...ORIGINAL_NOBLE_SECP256K1,
        secp256k1: {
          ...ORIGINAL_NOBLE_SECP256K1.secp256k1,
          sign: () => new Uint8Array(32),
        },
      }));

      const wallet = createPrivateKeyWallet(ANVIL_ACCOUNT_0);
      await expect(signRawDigestBytes({ wallet, digest: () => new Uint8Array(32).fill(0x33) })).rejects.toThrow(
        "@noble/curves returned a signature that cannot be recovered",
      );
    } finally {
      mock.module("@noble/curves/secp256k1.js", () => ({ ...ORIGINAL_NOBLE_SECP256K1 }));
      _setPrivateKeyBackendLoaderForTests(undefined);
    }
  });

  test("signTypedData wraps missing viem/accounts privateKeyToAccount export in AbstractWalletError", async () => {
    try {
      mock.module("viem/accounts", () => ({
        ...ORIGINAL_VIEM_ACCOUNTS,
        privateKeyToAccount: undefined,
      }));

      const wallet = createPrivateKeyWallet(ANVIL_ACCOUNT_0);
      const err = await signTypedData({
        wallet,
        domain: { name: "Exchange", version: "1", chainId: 1337, verifyingContract: ZERO_ADDRESS },
        types: { Agent: [{ name: "source", type: "string" }] },
        primaryType: "Agent",
        message: { source: "a" },
      }).catch((e: unknown) => e);

      expect(err).toBeInstanceOf(AbstractWalletError);
      expect((err as Error).message).toContain("Signing typed data with a raw private key needs `viem/accounts`");
      expect(((err as Error).cause as Error).message).toContain("viem/accounts has no privateKeyToAccount export");
    } finally {
      mock.module("viem/accounts", () => ({ ...ORIGINAL_VIEM_ACCOUNTS }));
    }
  });
});

// ============================================================
// 4. src/signing/_canonicalize.ts
// ============================================================

describe("src/signing/_canonicalize.ts coverage", () => {
  test("tuple lazily copies when an earlier element changes and copies subsequent walked elements", () => {
    const schema = v.tuple([v.object({ a: v.number(), b: v.number() }), v.object({ c: v.number(), d: v.number() })]);
    const out = canonicalize(schema, [
      { b: 2, a: 1 },
      { d: 4, c: 3 },
    ]);
    expect(Object.keys(out[0])).toEqual(["a", "b"]);
    expect(Object.keys(out[1])).toEqual(["c", "d"]);
    expect(out).toEqual([
      { a: 1, b: 2 },
      { c: 3, d: 4 },
    ]);
  });

  test("reorderObjectWithWalked validates extra keys, walks trailing keys, and detects missing required keys", () => {
    const inner = v.object({ x: v.number(), y: v.number() });
    const outer = v.object({ first: inner, second: inner, third: v.string() });

    const ok = canonicalize(outer, {
      first: { y: 2, x: 1 },
      second: { y: 4, x: 3 },
      third: "ok",
    });
    expect(Object.keys(ok.first)).toEqual(["x", "y"]);
    expect(Object.keys(ok.second)).toEqual(["x", "y"]);
    expect(ok.third).toBe("ok");

    expect(() =>
      canonicalize(outer, {
        first: { y: 2, x: 1 },
        extra: 99,
      }),
    ).toThrow(CanonicalizeError);

    expect(() =>
      canonicalize(outer, {
        first: { y: 2, x: 1 },
      }),
    ).toThrow(CanonicalizeError);
  });
});

// ============================================================
// 5. src/signing/_abstractWallet.ts
// ============================================================

describe("src/signing/_abstractWallet.ts coverage", () => {
  test("embeddedLocalAccount checks SIGN_DIGEST_BYTES and SIGN_DIGEST_PARSED fallbacks", async () => {
    const jsonRpcNoDigest = {
      signTypedData: async () => VALID_SIG_HEX,
      getAddresses: async () => [ZERO_ADDRESS],
      getChainId: async () => 1,
      account: {
        type: "local",
        address: ZERO_ADDRESS,
        signTypedData: async () => VALID_SIG_HEX,
      },
    } as unknown as AbstractWallet;
    expect(canSignRawDigest(jsonRpcNoDigest)).toBe(false);

    const jsonRpcBytesOnly = {
      signTypedData: async () => VALID_SIG_HEX,
      getAddresses: async () => [ZERO_ADDRESS],
      getChainId: async () => 1,
      account: {
        type: "local",
        address: ZERO_ADDRESS,
        signTypedData: async () => VALID_SIG_HEX,
        [SIGN_DIGEST_BYTES]: async () => VALID_SIG_HEX,
      },
    } as unknown as AbstractWallet;
    expect(canSignRawDigest(jsonRpcBytesOnly)).toBe(true);
    expect(await signRawDigestBytes({ wallet: jsonRpcBytesOnly, digest: () => new Uint8Array(32) })).toEqual(VALID_SIG);
  });

  test("digestSignerFor invokes the SIGN_DIGEST_PARSED async closure when signDigestSync returns undefined", async () => {
    let calls = 0;
    const originalBytes = async () => VALID_SIG_HEX;
    const wallet: AbstractViemLocalAccount & DigestBytesCapable = {
      address: ZERO_ADDRESS,
      signTypedData: async () => VALID_SIG_HEX,
      [SIGN_DIGEST_BYTES]: originalBytes,
      [SIGN_DIGEST_PARSED]: {
        originalBytes,
        sign: () => {
          calls++;
          if (calls === 1) return undefined as unknown as Signature;
          return VALID_SIG;
        },
      },
    };
    const sig = await signRawDigestBytes({ wallet, digest: () => new Uint8Array(32) });
    expect(calls).toBe(2);
    expect(sig).toEqual(VALID_SIG);
  });

  test("createSigner reports 'nothing else' for local shape when string address is present without signTypedData", () => {
    const missingSignTypedData = { address: ZERO_ADDRESS } as unknown as AbstractWallet;
    expect(() => canSignRawDigest(missingSignTypedData)).toThrow("the local shape is missing nothing else");
  });

  test("signRawDigestBytesSync rethrows AbstractWalletError and wraps other errors", async () => {
    const fast = await createFastLocalWallet(ANVIL_ACCOUNT_0);
    const direct = new AbstractWalletError("already wrapped");
    expect(() =>
      signRawDigestBytesSync(fast, () => {
        throw direct;
      }),
    ).toThrow(direct);

    const raw = new Error("sync boom");
    let caught: unknown;
    try {
      signRawDigestBytesSync(fast, () => {
        throw raw;
      });
    } catch (error) {
      caught = error;
    }
    expect(caught).toBeInstanceOf(AbstractWalletError);
    expect((caught as Error).message).toBe("Failed to sign the digest using the wallet");
    expect((caught as Error).cause).toBe(raw);
  });
});

// ============================================================
// 6. src/signing/_fastDigest.ts
// ============================================================

describe("src/signing/_fastDigest.ts coverage", () => {
  test("createMultiSigDigest rejects negative or non-safe-integer nonce", () => {
    const hash = `0x${"11".repeat(32)}` as const;
    expect(() => createMultiSigDigest(hash, -1, "0x1", false)).toThrow(RangeError);
    expect(() => createMultiSigDigest(hash, 1.5, "0x1", false)).toThrow(RangeError);
  });

  test("createUserSignedDigestBytes handles reentrant getter calls via fresh scratch buffers", () => {
    const types = {
      "HyperliquidTransaction:Test": [
        { name: "hyperliquidChain", type: "string" },
        { name: "nonce", type: "uint64" },
      ],
    };
    const innerAction = { hyperliquidChain: "Testnet", nonce: 42 };
    const expectedInner = createUserSignedDigestBytes(innerAction, types, "0x66eee");
    const expectedOuter = createUserSignedDigestBytes({ hyperliquidChain: "Mainnet", nonce: 99 }, types, "0x66eee");

    let nestedDigest: Uint8Array | undefined;
    const reentrantAction = {
      get hyperliquidChain() {
        nestedDigest = createUserSignedDigestBytes(innerAction, types, "0x66eee");
        return "Mainnet";
      },
      nonce: 99,
    };

    const outerDigest = createUserSignedDigestBytes(reentrantAction, types, "0x66eee");
    expect(nestedDigest).toEqual(expectedInner);
    expect(outerDigest).toEqual(expectedOuter);
  });
});

// ============================================================
// 7. src/signing/_keccak.ts
// ============================================================

describe("src/signing/_keccak.ts coverage", () => {
  test("validateCheckpointHasher returns false when save() throws, falling back to noble for prefix hashing", async () => {
    try {
      let state = keccak_256.create();
      _setKeccakLoaderForTests(() =>
        Promise.resolve({
          init() {
            state = keccak_256.create();
          },
          update(data: Uint8Array) {
            state.update(data);
          },
          digest(_outputType: "binary") {
            return state.digest();
          },
          save() {
            throw new Error("save unsupported");
          },
          load() {},
        }),
      );

      await preloadWasmKeccak();

      const prefix = new Uint8Array([1, 2, 3]);
      const tail = new Uint8Array([4, 5, 6]);
      const expected = keccak_256(new Uint8Array([1, 2, 3, 4, 5, 6]));
      expect(keccak256(new Uint8Array([1, 2, 3, 4, 5, 6]))).toEqual(expected);
      expect(createKeccakPrefix(prefix)(tail)).toEqual(expected);
    } finally {
      _setKeccakLoaderForTests(undefined);
      await preloadWasmKeccak();
    }
  });
});

// ============================================================
// 8. src/signing/_multiSig.ts
// ============================================================

describe("src/signing/_multiSig.ts coverage", () => {
  test("signMultiSigL1 rejects malformed signatureChainId in signMultiSigOuter", async () => {
    const signer = originalViemAccounts.privateKeyToAccount(ANVIL_ACCOUNT_0);
    await expect(
      signMultiSigL1({
        signers: [signer],
        multiSigUser: ZERO_ADDRESS,
        signatureChainId: "not-hex" as `0x${string}`,
        action: { type: "cancel", cancels: [{ a: 0, o: 1 }] },
        nonce: 1700000000000,
      }),
    ).rejects.toThrow("Invalid signatureChainId: not-hex");
  });
});

// ============================================================
// 9. src/signing/_fastWallet.ts
// ============================================================

describe("src/signing/_fastWallet.ts coverage", () => {
  test("resolveEcc catches a rejecting test loader and falls back to viem", async () => {
    const warn = spyOn(console, "warn").mockImplementation(() => {});
    try {
      _setEccLoaderForTests(() => Promise.reject(new Error("loader rejected")));
      const wallet = await createFastLocalWallet(ANVIL_ACCOUNT_0, {
        privateKeyToAccount: originalViemAccounts.privateKeyToAccount,
      });
      expect(wallet.address).toBe(originalViemAccounts.privateKeyToAccount(ANVIL_ACCOUNT_0).address);
      expect(warn).toHaveBeenCalledTimes(1);
    } finally {
      warn.mockRestore();
      _setEccLoaderForTests(undefined);
    }
  });

  test("SIGN_DIGEST_BYTES async capability signs a 32-byte digest directly", async () => {
    const wallet = (await createFastLocalWallet(ANVIL_ACCOUNT_0)) as AbstractViemLocalAccount & DigestBytesCapable;
    const hex = await wallet[SIGN_DIGEST_BYTES]!(new Uint8Array(32).fill(0xab));
    expect(hex.length).toBe(132);
    expect(hex.startsWith("0x")).toBe(true);
  });
});
