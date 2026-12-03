/**
 * Explicit invariant tests for signing, MessagePack encoding, fast EIP-712 digests,
 * multi-sig construction, wallet signature parsing, and decimal schema bounds.
 * @module
 */

import { describe, expect, test } from "bun:test";
import * as v from "valibot";
import { privateKeyToAccount } from "viem/accounts";

import { parse, ValidationError } from "../../src/_base.ts";
import { Decimal, UnsignedDecimal } from "../../src/api/_schemas.ts";
import { buildAction } from "../../src/api/exchange/_methods/_base/_action.ts";
import { OrderRequest } from "../../src/api/exchange/_methods/order.ts";
import { parseSignature } from "../../src/signing/_abstractWallet.ts";
import { canonicalize } from "../../src/signing/_canonicalize.ts";
import {
  createL1AgentDigest,
  createL1AgentDigestBytes,
  createMultiSigDigest,
  createMultiSigDigestBytes,
  createUserSignedDigestBytes,
} from "../../src/signing/_fastDigest.ts";
import { signL1Action } from "../../src/signing/_l1.ts";
import { MsgpackWriter } from "../../src/signing/_msgpack.ts";
import { signMultiSigUserSigned } from "../../src/signing/_multiSig.ts";
import { _setPrivateKeyBackendLoaderForTests, createPrivateKeyWallet } from "../../src/signing/_privateKeyWallet.ts";
import {
  buildMultiSigInner,
  createUserSignedInnerDigestThunk,
  signUserSignedAction,
} from "../../src/signing/_userSigned.ts";

const TEST_KEY = "0x0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef" as const;
const TEST_KEY_2 = "0xabcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789" as const;

describe("Signing & Schema Invariants", () => {
  describe("MsgpackWriter.uint64 bounds", () => {
    test("rejects negative and >= 2^64 values with RangeError instead of wrapping", () => {
      const w = new MsgpackWriter();
      expect(() => w.uint64(-1)).toThrow(RangeError);
      expect(() => w.uint64(-1n)).toThrow(RangeError);
      expect(() => w.uint64(1n << 64n)).toThrow(RangeError);
      expect(() => w.uint64(2 ** 64)).toThrow(RangeError);
      expect(() => w.uint64(Number.NaN)).toThrow(RangeError);
      expect(() => w.uint64(Number.POSITIVE_INFINITY)).toThrow(RangeError);
      expect(() => w.uint64(1.5)).toThrow(RangeError);
      // Valid boundary values succeed
      w.reset();
      w.uint64(0);
      w.uint64(Number.MAX_SAFE_INTEGER);
      w.uint64((1n << 64n) - 1n);
      expect(w.view().length).toBe(24);
    });
  });

  describe("Fast EIP-712 digest invariants", () => {
    const validHashBytes = new Uint8Array(32).fill(0x11);
    const validHashHex = `0x${"11".repeat(32)}` as const;

    test("createL1AgentDigest / Bytes reject non-32-byte hashes", () => {
      expect(() => createL1AgentDigestBytes(new Uint8Array(16), false)).toThrow(RangeError);
      expect(() => createL1AgentDigestBytes(new Uint8Array(31), false)).toThrow(RangeError);
      expect(() => createL1AgentDigestBytes(new Uint8Array(33), false)).toThrow(RangeError);
      expect(() => createL1AgentDigest("0x1234", false)).toThrow(RangeError);
      expect(() => createL1AgentDigest(`0x${"gg".repeat(32)}` as `0x${string}`, false)).toThrow(RangeError);
    });

    test("createMultiSigDigest / Bytes reject malformed chainId, hash, and nonce", () => {
      expect(() => createMultiSigDigestBytes(new Uint8Array(16), 1, "0x1", false)).toThrow(RangeError);
      expect(() => createMultiSigDigestBytes(new Uint8Array(33), 1, "0x1", false)).toThrow(RangeError);
      expect(() => createMultiSigDigestBytes(validHashBytes, -1, "0x1", false)).toThrow(RangeError);
      expect(() => createMultiSigDigestBytes(validHashBytes, 1.5, "0x1", false)).toThrow(RangeError);
      expect(() => createMultiSigDigestBytes(validHashBytes, 1, "0x1z", false)).toThrow(RangeError);
      expect(() => createMultiSigDigestBytes(validHashBytes, 1, "0x", false)).toThrow(RangeError);
      expect(() => createMultiSigDigestBytes(validHashBytes, 1, "1" as `0x${string}`, false)).toThrow(RangeError);
      expect(() => createMultiSigDigest(validHashHex, 1, "0x1z", false)).toThrow(RangeError);
      expect(createMultiSigDigestBytes(validHashBytes, 1, "0x1", false).length).toBe(32);
    });

    test("createUserSignedDigestBytes falls back on malformed chainId or uintN overflow", () => {
      const types = {
        "HyperliquidTransaction:Test": [
          { name: "hyperliquidChain", type: "string" },
          { name: "small", type: "uint8" },
        ],
      };
      // Valid uint8 succeeds
      const ok = createUserSignedDigestBytes({ hyperliquidChain: "Mainnet", small: 255 }, types, "0x1");
      expect(ok).toBeInstanceOf(Uint8Array);
      expect(ok!.length).toBe(32);

      // Malformed chainId with trailing garbage falls back (returns undefined)
      const badChain = createUserSignedDigestBytes({ hyperliquidChain: "Mainnet", small: 1 }, types, "0x1z");
      expect(badChain).toBeUndefined();

      // uint8 overflow (256 >= 2^8) falls back instead of silently encoding out-of-range bits
      const overflow = createUserSignedDigestBytes({ hyperliquidChain: "Mainnet", small: 256 }, types, "0x1");
      expect(overflow).toBeUndefined();
    });
  });

  describe("Multi-sig & user-signed invariants", () => {
    const usdSendTypes = {
      "HyperliquidTransaction:UsdSend": [
        { name: "hyperliquidChain", type: "string" },
        { name: "destination", type: "string" },
        { name: "amount", type: "string" },
        { name: "time", type: "uint64" },
      ],
    };

    test("createUserSignedInnerDigestThunk returns independent copies per signer", () => {
      const thunk = createUserSignedInnerDigestThunk({
        action: {
          hyperliquidChain: "Mainnet",
          signatureChainId: "0x1",
          destination: "0x0000000000000000000000000000000000000001",
          amount: "1",
          time: 1000,
        },
        types: usdSendTypes,
        multiSigUser: "0x1111111111111111111111111111111111111111",
        outerSigner: "0x2222222222222222222222222222222222222222",
      });
      const first = thunk();
      expect(first).toBeInstanceOf(Uint8Array);
      const expectedFirstByte = first![0]!;
      // Mutate first signer's buffer in place
      first![0] = expectedFirstByte ^ 0xff;
      const second = thunk();
      expect(second![0]).toBe(expectedFirstByte);
      expect(second).not.toBe(first);
    });

    test("buildMultiSigInner prevents args.action from spoofing payloadMultiSigUser or outerSigner", () => {
      const realUser = "0x1111111111111111111111111111111111111111" as const;
      const realOuter = "0x2222222222222222222222222222222222222222" as const;
      const spoofed = "0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
      const { action } = buildMultiSigInner({
        action: {
          hyperliquidChain: "Mainnet",
          signatureChainId: "0x1",
          payloadMultiSigUser: spoofed,
          outerSigner: spoofed,
          destination: realUser,
          amount: "10",
          time: 1000,
        },
        types: usdSendTypes,
        multiSigUser: realUser,
        outerSigner: realOuter,
      });
      expect(action.payloadMultiSigUser).toBe(realUser);
      expect(action.outerSigner).toBe(realOuter);
    });

    test("signUserSignedAction and signMultiSigUserSigned reject malformed signatureChainId", async () => {
      const a1 = privateKeyToAccount(TEST_KEY);
      const a2 = privateKeyToAccount(TEST_KEY_2);
      const badAction = {
        type: "usdSend",
        hyperliquidChain: "Mainnet" as const,
        signatureChainId: "0x1z" as `0x${string}`,
        destination: a2.address,
        amount: "1",
        time: 1000,
      };
      await expect(
        signUserSignedAction({
          wallet: a1,
          action: badAction,
          types: usdSendTypes,
        }),
      ).rejects.toThrow(RangeError);

      await expect(
        signMultiSigUserSigned({
          signers: [a1, a2],
          multiSigUser: a1.address,
          action: badAction,
          types: usdSendTypes,
        }),
      ).rejects.toThrow(RangeError);
    });
  });

  describe("Signature parsing & privateKeyWallet invariants", () => {
    test("parseSignature rejects non-0x prefix and non-hex characters", () => {
      const valid = `0x${"ab".repeat(32)}${"cd".repeat(32)}1b` as `0x${string}`;
      expect(parseSignature(valid)).toEqual({
        r: `0x${"ab".repeat(32)}`,
        s: `0x${"cd".repeat(32)}`,
        v: 27,
      });
      // Wrong prefix, same length (132)
      expect(() => parseSignature(`1x${"ab".repeat(32)}${"cd".repeat(32)}1b` as `0x${string}`)).toThrow();
      // Non-hex character in r
      expect(() => parseSignature(`0xzz${"ab".repeat(31)}${"cd".repeat(32)}1b` as `0x${string}`)).toThrow();
      // Non-hex character in v
      expect(() => parseSignature(`0x${"ab".repeat(32)}${"cd".repeat(32)}1z` as `0x${string}`)).toThrow();
      // Invalid v value (29 = 0x1d)
      expect(() => parseSignature(`0x${"ab".repeat(32)}${"cd".repeat(32)}1d` as `0x${string}`)).toThrow();
    });

    test("raw private key signing rejects malformed WASM backend signatures and falls back cleanly", async () => {
      const real = privateKeyToAccount(TEST_KEY);
      _setPrivateKeyBackendLoaderForTests(() =>
        Promise.resolve({
          isPrivate: () => true,
          pointFromScalar: () => new Uint8Array(65).fill(4),
          signRecoverable: () => ({ signature: new Uint8Array(64).fill(1), recoveryId: 2 }),
        }),
      );
      try {
        const wallet = createPrivateKeyWallet(TEST_KEY);
        // Broken WASM backend fails KAT and falls back cleanly to noble JS backend
        const sig = await signL1Action({ wallet, action: { type: "noop" }, nonce: 1 });
        const expected = await signL1Action({ wallet: real, action: { type: "noop" }, nonce: 1 });
        expect(sig).toEqual(expected);
      } finally {
        _setPrivateKeyBackendLoaderForTests(undefined);
      }
    });
  });

  describe("Schema & parse() invariants", () => {
    test("UnsignedDecimal and Decimal reject huge exponents cleanly with ValidationError instead of RangeError", () => {
      expect(() => parse(UnsignedDecimal, "1e999999999")).toThrow(ValidationError);
      expect(() => parse(UnsignedDecimal, "1e-999999999")).toThrow(ValidationError);
      expect(() => parse(Decimal, "-1e999999999")).toThrow(ValidationError);
    });

    test("parse() rethrows non-Valibot errors cleanly without crashing inside v.summarize", () => {
      const schema = v.object({ a: v.string() });
      const boom = new Error("getter exploded");
      const hostile = {
        get a(): string {
          throw boom;
        },
      };
      expect(() => parse(schema, hostile)).toThrow(boom);
    });

    test("buildAction output matches canonicalize(schema, parse(schema, input))", () => {
      const input = {
        type: "order",
        orders: [
          {
            c: undefined,
            t: { limit: { tif: "Gtc" as const } },
            r: false,
            s: "0.015",
            p: "95000.5",
            b: true,
            a: 0,
          },
        ],
        grouping: "na" as const,
      };
      const actionSchema = OrderRequest.entries.action;
      const built = buildAction(actionSchema, input);
      const expected = canonicalize(actionSchema, parse(actionSchema, input));
      expect(built).toEqual(expected);
      expect(Object.keys(built)).toEqual(Object.keys(expected));
      expect(Object.keys(built.orders[0]!)).toEqual(Object.keys(expected.orders[0]!));
    });
  });
});
