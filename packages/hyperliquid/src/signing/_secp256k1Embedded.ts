/**
 * Embedded WASM secp256k1 signer: libsecp256k1 0.6.0 built for signing only.
 *
 * About 3x faster than `tiny-secp256k1` for the same RFC 6979, low-S signature bytes. That package
 * compiles an older libsecp256k1 with a small generator table; this build uses the 43x6 signed
 * comb table, 32-bit-limb field multiplication (WASM has no 64x64 to 128-bit multiply), and SIMD.
 *
 * Loading rejects where WebAssembly, SIMD, or compilation from bytes is unavailable (some CSPs,
 * React Native), and the callers then fall back to `tiny-secp256k1` and `@noble/curves`.
 * @module
 */

import type { TinySecp256k1 } from "./_secp256k1SelfCheck.ts";
import { SECP256K1_WASM_BASE64 } from "./_secp256k1WasmBytes.ts";

/** Exports of `.dev/build/secp256k1/shim.c`. */
interface Secp256k1Exports {
  memory: WebAssembly.Memory;
  io(): number;
  init(): number;
  blind(): number;
  valid(): number;
  pub(): number;
  sign(): number;
}

/** Byte offsets in the module's I/O buffer; must match `shim.c`. */
const HASH = 0;
const KEY = 32;
const SIGNATURE = 64;
const PUBLIC_KEY = 128;
const IO_LENGTH = 256;

/** Compiles the embedded module and blinds its signing context with fresh randomness. */
export async function loadEmbeddedSecp256k1(): Promise<TinySecp256k1> {
  const binary = atob(SECP256K1_WASM_BASE64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  const { instance } = await WebAssembly.instantiate(bytes, {});
  const wasm = instance.exports as unknown as Secp256k1Exports;
  if (wasm.init() !== 1) throw new Error("Failed to initialize the embedded secp256k1 signer");
  // The module never grows its memory, so this view stays attached.
  const io = new Uint8Array(wasm.memory.buffer, wasm.io(), IO_LENGTH);
  crypto.getRandomValues(io.subarray(HASH, KEY));
  const blinded = wasm.blind();
  io.fill(0);
  if (blinded !== 1) throw new Error("Failed to blind the embedded secp256k1 signer");

  return {
    isPrivate(d: Uint8Array): boolean {
      if (d.length !== 32) return false;
      io.set(d, KEY);
      const valid = wasm.valid() === 1;
      io.fill(0, KEY, SIGNATURE);
      return valid;
    },
    pointFromScalar(d: Uint8Array): Uint8Array | null {
      if (d.length !== 32) throw new Error("Expected a 32-byte private key");
      io.set(d, KEY);
      const point = wasm.pub() === 1 ? io.slice(PUBLIC_KEY, PUBLIC_KEY + 65) : null;
      io.fill(0);
      return point;
    },
    signRecoverable(h: Uint8Array, d: Uint8Array): { signature: Uint8Array; recoveryId: number } {
      // `io.set` would sign a zero-padded or truncated value instead of rejecting it.
      if (h.length !== 32) throw new Error("Expected a 32-byte hash");
      if (d.length !== 32) throw new Error("Expected a 32-byte private key");
      io.set(h, HASH);
      io.set(d, KEY);
      const recoveryId = wasm.sign();
      const signature = io.slice(SIGNATURE, PUBLIC_KEY);
      io.fill(0, HASH, PUBLIC_KEY);
      if (recoveryId < 0) throw new Error("Private key is outside the secp256k1 scalar range");
      return { signature, recoveryId };
    },
  };
}
