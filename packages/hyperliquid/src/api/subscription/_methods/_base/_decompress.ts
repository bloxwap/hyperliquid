/**
 * Shared base64 + raw DEFLATE (RFC 1951) JSON decompression hot path for compressed Hyperliquid
 * subscription channels (`fastAssetCtxs`, `l2`, `pac`, `sac`).
 *
 * @module
 */

/** Maximum decompressed JSON payload size (16 MiB safety cap against raw-DEFLATE bombs). */
export const MAX_DECOMPRESSED_BYTES = 16 * 1024 * 1024;

/** Maximum retained stream merge scratch capacity (4 MiB), matching Rust `MAX_RETAINED_SCRATCH_BYTES`. */
const MAX_RETAINED_SCRATCH_BYTES = 4 * 1024 * 1024;

/** Reused across frames so UTF-8 decode allocates no decoder state. */
const TEXT_DECODER = new TextDecoder();

/**
 * Standard base64 alphabet lookup: index is the char code, value is the 6-bit sextet (or 255 for
 * padding / invalid). Built once so decoding never walks a string table per character.
 */
const BASE64_LUT = /* @__PURE__ */ (() => {
  const table = new Uint8Array(128).fill(255);
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  for (let i = 0; i < alphabet.length; i++) table[alphabet.charCodeAt(i)] = i;
  table["=".charCodeAt(0)] = 0; // padding contributes zero bits; length logic drops them
  return table;
})();

/**
 * Grows up to {@linkcode MAX_RETAINED_SCRATCH_BYTES} and is retained between frames, so
 * steady-state multi-chunk stream merges allocate nothing while oversized frames never pin memory.
 */
let inflateScratch: Uint8Array<ArrayBuffer> = new Uint8Array(0);

/**
 * Bytes a well-formed standard-base64 string of this length decodes to: each 4 characters carry 3
 * bytes, and each trailing `=` drops one. `Buffer`'s decoder silently skips anything outside the
 * alphabet, so comparing its output length against this is an O(1) validity check — it catches
 * exactly the inputs a full-string alphabet scan would, without walking the string a second time.
 */
function expectedBase64Bytes(data: string): number {
  let padding = 0;
  if (data.charCodeAt(data.length - 1) === 0x3d) padding++;
  if (data.charCodeAt(data.length - 2) === 0x3d) padding++;
  return (data.length >> 2) * 3 - padding;
}

/**
 * Decode a standard base64 string into an owned binary buffer.
 *
 * Prefers the platform `Buffer` when available (Node, Bun — SIMD-backed and far faster than a
 * per-character JS loop). Falls back to a table-driven decoder for environments without `Buffer`
 * (e.g. some browser / RN builds), allocating an owned `Uint8Array` so concurrent asynchronous
 * `DecompressionStream` pipelines cannot overwrite each other's input bytes.
 *
 * Invalid input throws, matching `atob`: `Buffer.from(..., "base64")` is lenient and would
 * otherwise feed garbage into the inflater, which rejects asynchronously and can surface as an
 * unhandled rejection on the write side of the stream.
 */
const BASE64_PATTERN = /^[A-Za-z0-9+/]*={0,2}$/;

function decodeBase64(data: string): Uint8Array<ArrayBuffer> {
  // Length must be a non-zero multiple of 4 and use valid standard base64 alphabet + trailing padding.
  if (typeof data !== "string" || data.length === 0 || data.length % 4 !== 0 || !BASE64_PATTERN.test(data)) {
    throw new Error("Invalid base64");
  }

  // `Buffer` is a global on Node and Bun; avoid a bare identifier so browser/RN type-check stays clean.
  const Buf = (globalThis as { Buffer?: { from(data: string, enc: string): Uint8Array } }).Buffer;
  if (Buf !== undefined) {
    // Own the bytes in a fresh `Uint8Array` so the result is `ArrayBuffer`-backed (not
    // `ArrayBufferLike` / SharedArrayBuffer) and is accepted by `DecompressionStream.write`
    // without a cast. The copy is dwarfed by inflate; Buffer's base64 decode is still far faster
    // than a JS loop.
    const buf = Buf.from(data, "base64");
    const out: Uint8Array<ArrayBuffer> = new Uint8Array(buf.byteLength);
    out.set(buf);
    return out;
  }

  // Table path (no Buffer): alphabet and trailing padding are already validated above.
  // Allocates an owned Uint8Array so concurrent async DecompressionStream calls never race on shared state.
  const outLen = expectedBase64Bytes(data);
  const out: Uint8Array<ArrayBuffer> = new Uint8Array(outLen);
  const lut = BASE64_LUT;

  let o = 0;
  for (let i = 0; i < data.length; i += 4) {
    const a = lut[data.charCodeAt(i)];
    const b = lut[data.charCodeAt(i + 1)];
    const c = lut[data.charCodeAt(i + 2)];
    const d = lut[data.charCodeAt(i + 3)];
    const triple = (a << 18) | (b << 12) | (c << 6) | d;
    if (o < outLen) out[o++] = (triple >> 16) & 0xff;
    if (o < outLen) out[o++] = (triple >> 8) & 0xff;
    if (o < outLen) out[o++] = triple & 0xff;
  }
  return out;
}

/**
 * Resolves a bounded native synchronous raw-inflate straight to text, when the runtime has one.
 *
 * Uses `node:zlib`'s `inflateRawSync(data, { maxOutputLength })` (available via
 * `process.getBuiltinModule` on both Bun and Node >= 22.3) so decompression bombs fail closed at
 * the native layer instead of OOM-crashing the process (`Bun.inflateSync` has no output cap).
 * Browser / RN builds have no `node:zlib` and use the bounded `DecompressionStream` path below.
 *
 * @param scope The global object to probe; production always passes `globalThis`.
 */
export function resolveInflateRawSync(scope: object): ((data: Uint8Array, maxBytes?: number) => string) | undefined {
  const proc = (scope as { process?: { getBuiltinModule?: (id: string) => unknown } }).process;
  const zlib = proc?.getBuiltinModule?.("node:zlib") as
    | { inflateRawSync?: (d: Uint8Array, opts?: { maxOutputLength?: number }) => Uint8Array }
    | undefined;
  const zlibInflate = zlib?.inflateRawSync;
  if (typeof zlibInflate !== "function") return undefined;
  // The cast is structural: the declared return type stays `Uint8Array` so the browser/RN
  // type-check stays clean, but node:zlib hands back a `Buffer`.
  return (data: Uint8Array, maxBytes: number = MAX_DECOMPRESSED_BYTES): string =>
    (
      zlibInflate.call(zlib, data, { maxOutputLength: maxBytes }) as Uint8Array & {
        toString(encoding: "utf8"): string;
      }
    ).toString("utf8");
}

/** The runtime's native sync inflater, resolved once at module load: the answer cannot change. */
const INFLATE_RAW_SYNC: ((data: Uint8Array, maxBytes?: number) => string) | undefined =
  /* @__PURE__ */ resolveInflateRawSync(globalThis);

/**
 * When `true`, {@linkcode decompressJson} skips the native sync inflater and uses `DecompressionStream`.
 * Package-internal test hook so Bun/Node coverage still exercises the browser stream path.
 */
let forceStreamDecompressForTests = false;

/** Package-internal: force the `DecompressionStream` path for the next decompress calls. */
export function _setForceStreamDecompressForTests(force: boolean): void {
  forceStreamDecompressForTests = force;
}

/** Whether the synchronous native raw-inflate path is active right now. */
export function canDecompressSync(): boolean {
  return INFLATE_RAW_SYNC !== undefined && !forceStreamDecompressForTests;
}

function assertValidMaxBytes(maxBytes: number): void {
  if (!Number.isSafeInteger(maxBytes) || maxBytes < 0) {
    throw new RangeError("maxBytes must be a non-negative safe integer");
  }
}

/**
 * Native decode of a base64 + raw DEFLATE payload. Only valid when {@linkcode canDecompressSync}
 * is `true`; callers check that first.
 */
export function decompressJsonSync<T>(data: string, maxBytes: number = MAX_DECOMPRESSED_BYTES): T {
  assertValidMaxBytes(maxBytes);
  const inflateToText = INFLATE_RAW_SYNC as (data: Uint8Array, maxBytes?: number) => string;
  const Buf = (globalThis as { Buffer?: { from(data: string, enc: string): Uint8Array } }).Buffer;
  if (Buf === undefined) {
    // No `Buffer` to decode through: fall back to the table decoder, but keep the sync inflater.
    return JSON.parse(inflateToText(decodeBase64(data), maxBytes)) as T;
  }
  if (typeof data !== "string" || data.length === 0 || data.length % 4 !== 0 || !BASE64_PATTERN.test(data)) {
    throw new Error("Invalid base64");
  }
  const pooled = Buf.from(data, "base64");
  if (pooled.byteLength !== expectedBase64Bytes(data)) throw new Error("Invalid base64");
  return JSON.parse(inflateToText(pooled, maxBytes)) as T;
}

/** Decode a base64 + raw DEFLATE (RFC 1951) payload into parsed JSON with strict output cap. */
export async function decompressJson<T>(data: string, maxBytes: number = MAX_DECOMPRESSED_BYTES): Promise<T> {
  if (INFLATE_RAW_SYNC !== undefined && !forceStreamDecompressForTests) return decompressJsonSync<T>(data, maxBytes);
  assertValidMaxBytes(maxBytes);

  const bytes = decodeBase64(data);
  const stream = new DecompressionStream("deflate-raw");
  const writer = stream.writable.getWriter();
  // Do not await write/close before draining: backpressure on multi-chunk output would deadlock.
  // Absorb write-side rejections so a corrupt payload that fails inflate cannot surface as an
  // unhandled rejection after the reader has already thrown into the caller's catch.
  const writeSide = writer.write(bytes).then(() => writer.close());
  writeSide.catch(() => {});

  const reader = stream.readable.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;

  while (true) {
    const result = await reader.read();
    if (result.done) break;
    const chunk = result.value;
    if (!(total + chunk.length <= maxBytes)) {
      await Promise.allSettled([reader.cancel()]);
      throw new Error("Decompressed payload exceeds safety limit");
    }
    chunks.push(chunk);
    total += chunk.length;
  }

  if (chunks.length === 0) return JSON.parse(TEXT_DECODER.decode(new Uint8Array(0))) as T;
  if (chunks.length === 1) return JSON.parse(TEXT_DECODER.decode(chunks[0]!)) as T;

  // Multi-chunk: reuse retained scratch up to MAX_RETAINED_SCRATCH_BYTES; oversized frames use a
  // one-shot buffer so peak frames never pin unbounded heap memory.
  let merged: Uint8Array<ArrayBuffer>;
  if (total <= MAX_RETAINED_SCRATCH_BYTES) {
    if (inflateScratch.length < total) inflateScratch = new Uint8Array(total);
    merged = inflateScratch;
  } else {
    merged = new Uint8Array(total);
  }
  let offset = 0;
  for (const chunk of chunks) {
    merged.set(chunk, offset);
    offset += chunk.length;
  }
  return JSON.parse(TEXT_DECODER.decode(merged.subarray(0, total))) as T;
}
