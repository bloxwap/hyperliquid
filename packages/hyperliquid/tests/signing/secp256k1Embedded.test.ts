/** The embedded libsecp256k1 signer must match `tiny-secp256k1` byte for byte, and fall back when unusable. */
import { describe, expect, test } from "bun:test";
import * as tiny from "tiny-secp256k1";
import { createFastLocalWallet } from "../../src/signing/_fastWallet.ts";
import { loadEmbeddedSecp256k1 } from "../../src/signing/_secp256k1Embedded.ts";
import { importSecp256k1, type TinySecp256k1, tinySecp256k1SelfCheck } from "../../src/signing/_secp256k1SelfCheck.ts";
import { SECP256K1_WASM_BASE64 } from "../../src/signing/_secp256k1WasmBytes.ts";

const ORDER = Uint8Array.from(Buffer.from("fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141", "hex"));

describe("embedded secp256k1", () => {
  test("signatures, recovery ids and public keys match tiny-secp256k1", async () => {
    const ecc = await loadEmbeddedSecp256k1();
    const edge = [new Uint8Array(32), new Uint8Array(32).fill(0xff), ORDER];
    for (let i = 0; i < 1000; i++) {
      const digest = edge[i] ?? crypto.getRandomValues(new Uint8Array(32));
      const key = crypto.getRandomValues(new Uint8Array(32));
      key[0]! &= 0x7f;
      expect(ecc.signRecoverable(digest, key)).toEqual(tiny.signRecoverable(digest, key));
      expect(ecc.pointFromScalar(key, false)).toEqual(tiny.pointFromScalar(key, false));
    }
  }, 30_000);

  test("keys outside the scalar range are rejected", async () => {
    const ecc = await loadEmbeddedSecp256k1();
    const one = new Uint8Array(32);
    one[31] = 1;
    const last = ORDER.slice();
    last[31]! -= 1;
    expect([one, last].map((key) => ecc.isPrivate(key))).toEqual([true, true]);
    expect([new Uint8Array(32), ORDER, new Uint8Array(31)].map((key) => ecc.isPrivate(key))).toEqual([
      false,
      false,
      false,
    ]);
    expect(ecc.pointFromScalar(ORDER, false)).toBeNull();
    expect(() => ecc.signRecoverable(one, ORDER)).toThrow("scalar range");
  });

  test("hashes and keys of the wrong length are rejected, not padded or truncated", async () => {
    const ecc = await loadEmbeddedSecp256k1();
    const good = new Uint8Array(32).fill(7);
    for (const length of [0, 31, 33, 64, 257]) {
      const bad = new Uint8Array(length).fill(7);
      expect(() => ecc.signRecoverable(bad, good)).toThrow("32-byte hash");
      expect(() => ecc.signRecoverable(good, bad)).toThrow("32-byte private key");
      expect(() => ecc.pointFromScalar(bad)).toThrow("32-byte private key");
    }
    const wallet = await createFastLocalWallet(`0x${"07".repeat(32)}`);
    for (const hash of ["0x", `0x${"07".repeat(31)}`, `0x${"07".repeat(33)}`] as const) {
      await expect(wallet.sign!({ hash })).rejects.toThrow("32-byte hash");
    }
  });

  test("no call leaves secret-dependent bytes in the module's memory", async () => {
    const { instance } = await WebAssembly.instantiate(Buffer.from(SECP256K1_WASM_BASE64, "base64"), {});
    const wasm = instance.exports as Record<"io" | "init" | "blind" | "valid" | "pub" | "sign", () => number> & {
      memory: WebAssembly.Memory;
    };
    const memory = new Uint8Array(wasm.memory.buffer);
    const io = memory.subarray(wasm.io(), wasm.io() + 256);
    expect([wasm.init(), wasm.blind()]).toEqual([1, 1]);
    const before = memory.slice();
    for (const call of ["valid", "pub", "sign"] as const) {
      crypto.getRandomValues(io.subarray(0, 64));
      io[32]! &= 0x7f;
      wasm[call]();
      io.fill(0);
      expect(Buffer.compare(memory, before)).toBe(0);
    }
  });

  test("the self-check refuses a module that signs correctly but derives or validates keys wrongly", () => {
    const module = { ...tiny } as unknown as TinySecp256k1;
    expect(tinySecp256k1SelfCheck(module)).toBe(true);
    expect(tinySecp256k1SelfCheck({ ...module, pointFromScalar: () => new Uint8Array(65) })).toBe(false);
    expect(tinySecp256k1SelfCheck({ ...module, pointFromScalar: () => null })).toBe(false);
    expect(tinySecp256k1SelfCheck({ ...module, isPrivate: () => true })).toBe(false);
  });

  test("falls back to tiny-secp256k1 when the embedded module throws or is wrong", async () => {
    const importTiny = () => Promise.resolve("tiny");
    expect(await importSecp256k1(importTiny, () => Promise.reject(new Error("no wasm")))).toBe("tiny");
    expect(await importSecp256k1(importTiny, () => Promise.resolve({}))).toBe("tiny");
    expect(await importSecp256k1(importTiny)).not.toBe("tiny");
    const real = await importSecp256k1(undefined, () => Promise.reject(new Error("no wasm")));
    expect((real as typeof tiny).signRecoverable).toBe(tiny.signRecoverable);
  });
});
