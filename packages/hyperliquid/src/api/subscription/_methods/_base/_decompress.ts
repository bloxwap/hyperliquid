/**
 * Shared base64 + raw DEFLATE (RFC 1951) JSON decompression hot path for compressed Hyperliquid
 * subscription channels (`fastAssetCtxs`, `l2`, `pac`, `sac`).
 *
 * @module
 */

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
 * Grows to the largest decoded base64 body seen and is retained between frames, so steady-state
 * base64 decode allocates nothing beyond the inflated output.
 */
let base64Scratch: Uint8Array<ArrayBuffer> = new Uint8Array(0);

/**
 * Grows to the largest inflated JSON body seen and is retained between frames, so multi-chunk
 * stream merges allocate nothing in steady state.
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

/** Structural typing for the `Buffer` global so browser/RN type-checks stay clean. */
interface BufferConstructorLike {
  from(data: string, enc: string): Uint8Array;
}

/**
 * Decode strict standard base64 into {@linkcode base64Scratch} via TC39
 * `Uint8Array.prototype.setFromBase64` (zero per-frame allocation, SIMD throughput).
 * Enforces exact length (non-zero multiple of 4, no ASCII whitespace or stray padding) in O(1):
 * `setFromBase64` ignores ASCII whitespace, and any whitespace drops `written` strictly below
 * {@linkcode expectedBase64Bytes}.
 */
function decodeBase64ScratchNative(data: string): Uint8Array<ArrayBuffer> {
  if (data.length === 0 || data.length % 4 !== 0) throw new Error("Invalid base64");
  const expected = expectedBase64Bytes(data);
  if (base64Scratch.length < expected) base64Scratch = new Uint8Array(expected);
  let res: { read: number; written: number };
  try {
    res = (
      base64Scratch as Uint8Array<ArrayBuffer> & {
        setFromBase64(input: string): { read: number; written: number };
      }
    ).setFromBase64(data);
  } catch {
    throw new Error("Invalid base64");
  }
  if (res.read !== data.length || res.written !== expected) throw new Error("Invalid base64");
  return base64Scratch.subarray(0, expected);
}

/**
 * Decode strict standard base64 via Node/Bun `Buffer.from(..., "base64")` for runtimes without
 * `Uint8Array.prototype.setFromBase64` (e.g. Node 22–24).
 */
function decodeBase64Buffer(data: string, Buf: BufferConstructorLike): Uint8Array {
  if (data.length === 0 || data.length % 4 !== 0) throw new Error("Invalid base64");
  // `Buffer` also decodes the base64url alphabet; reject it so every runtime accepts the same input
  // as `setFromBase64` (other non-alphabet characters already fail the length check below).
  if (data.indexOf("-") !== -1 || data.indexOf("_") !== -1) throw new Error("Invalid base64");
  const pooled = Buf.from(data, "base64");
  if (pooled.byteLength !== expectedBase64Bytes(data)) throw new Error("Invalid base64");
  return pooled;
}

/**
 * Resolves the fastest synchronous base64 decoder for the current runtime.
 *
 * Prefers TC39 `Uint8Array.prototype.setFromBase64` when available (Bun 1.4+, Node 25+, modern
 * browsers) so steady-state decode allocates no `Buffer` and runs at SIMD speed; falls back to
 * `Buffer.from(..., "base64")` on Node 22–24. Exported (never from `mod.ts`) so tests can resolve
 * against an empty prototype and cover the `Buffer` fallback arm on Bun.
 */
export function resolveBase64Sync(uint8Proto: object): (data: string, Buf: BufferConstructorLike) => Uint8Array {
  if (typeof (uint8Proto as { setFromBase64?: unknown }).setFromBase64 === "function") {
    return decodeBase64ScratchNative;
  }
  return decodeBase64Buffer;
}

/** The runtime's sync base64 decoder, resolved once at module load. */
const BASE64_SYNC = /* @__PURE__ */ resolveBase64Sync(Uint8Array.prototype);

/**
 * Decode a standard base64 string into binary.
 *
 * Used by the async `DecompressionStream` path only; the sync path decodes through
 * {@linkcode BASE64_SYNC} instead. Prefers the platform `Buffer` when available (Node, Bun — far
 * faster than a per-character JS loop). Falls back to a table-driven decoder for environments
 * without `Buffer` (e.g. some browser / RN builds), writing into the module-level scratch buffer;
 * callers that hold the result past a microtask must copy it.
 *
 * Invalid input throws, matching `atob`: `Buffer.from(..., "base64")` is lenient and would
 * otherwise feed garbage into the inflater, which rejects asynchronously and can surface as an
 * unhandled rejection on the write side of the stream.
 */
function decodeBase64(data: string): Uint8Array<ArrayBuffer> {
  // Length must be a non-zero multiple of 4 (standard base64 with padding).
  if (data.length === 0 || data.length % 4 !== 0) {
    throw new Error("Invalid base64");
  }

  // `Buffer` is a global on Node and Bun; avoid a bare identifier so browser/RN type-check stays clean.
  const Buf = (globalThis as { Buffer?: BufferConstructorLike }).Buffer;
  if (Buf !== undefined) {
    // Reject non-alphabet input before the lenient Buffer decoder can accept it.
    if (!/^[A-Za-z0-9+/]*={0,2}$/.test(data)) {
      throw new Error("Invalid base64");
    }
    // Own the bytes in a fresh `Uint8Array` so the result is `ArrayBuffer`-backed (not
    // `ArrayBufferLike` / SharedArrayBuffer) and is accepted by `DecompressionStream.write`
    // without a cast. The copy is dwarfed by inflate; Buffer's base64 decode is still far faster
    // than a JS loop.
    const buf = Buf.from(data, "base64");
    const out: Uint8Array<ArrayBuffer> = new Uint8Array(buf.byteLength);
    out.set(buf);
    return out;
  }

  // Table path (no Buffer): alphabet is validated via the LUT so invalid characters throw here.
  // Length without padding: each 4 chars → 3 bytes; trailing `=` reduce the last group.
  let padding = 0;
  if (data.charCodeAt(data.length - 1) === 0x3d) padding++;
  if (data.charCodeAt(data.length - 2) === 0x3d) padding++;
  const outLen = (data.length >> 2) * 3 - padding;
  if (base64Scratch.length < outLen) base64Scratch = new Uint8Array(outLen);
  const out = base64Scratch;
  const lut = BASE64_LUT;

  let o = 0;
  for (let i = 0; i < data.length; i += 4) {
    const a = lut[data.charCodeAt(i)!] ?? 255;
    const b = lut[data.charCodeAt(i + 1)!] ?? 255;
    const c = lut[data.charCodeAt(i + 2)!] ?? 255;
    const d = lut[data.charCodeAt(i + 3)!] ?? 255;
    // Codes outside ASCII or outside the alphabet leave 255 in the LUT (and non-ASCII
    // `charCodeAt` yields `undefined` → 255 via `??` above).
    if (a === 255 || b === 255 || c === 255 || d === 255) throw new Error("Invalid base64");
    const triple = (a << 18) | (b << 12) | (c << 6) | d;
    if (o < outLen) out[o++] = (triple >> 16) & 0xff;
    if (o < outLen) out[o++] = (triple >> 8) & 0xff;
    if (o < outLen) out[o++] = triple & 0xff;
  }
  // subarray keeps the ArrayBuffer generic parameter.
  return out.subarray(0, outLen);
}

/**
 * Resolves a native synchronous raw-inflate straight to text, when the runtime has one.
 *
 * Bun's own `Bun.inflateSync` (raw DEFLATE by default) is preferred there: it measured ~40% faster
 * than `node:zlib` on a delta frame (1.9 vs 3.5 µs, most of it fixed per-call cost) and ~20% on a
 * snapshot, with byte-identical output. It returns a plain `Uint8Array`, decoded with the shared
 * `TextDecoder`. Elsewhere, `node:zlib` is reachable through `process.getBuiltinModule` on
 * Node >= 22.3; its `inflateRawSync` returns a `Buffer`, whose `toString("utf8")` decodes the
 * ASCII-heavy JSON measurably faster than a `TextDecoder`. Either collapses the whole per-frame
 * stream pipeline — a `DecompressionStream`, a writer, a reader and four-plus promises — into one
 * native call, which also removes the cross-task window that made a frame's payload observable to a
 * later frame. Browser / RN builds have neither, so they keep the `DecompressionStream` path below.
 * Exported (never from `mod.ts`) so tests can resolve against a scope without `Bun` and reach the
 * `node:zlib` arm, which Bun itself never takes.
 *
 * @param scope The global object to probe; production always passes `globalThis`.
 */
export function resolveInflateRawSync(scope: object): ((data: Uint8Array) => string) | undefined {
  const bun = (scope as { Bun?: { inflateSync?: (data: Uint8Array) => Uint8Array } }).Bun;
  const bunInflate = bun?.inflateSync;
  if (typeof bunInflate === "function") return (data: Uint8Array): string => TEXT_DECODER.decode(bunInflate(data));

  const proc = (scope as { process?: { getBuiltinModule?: (id: string) => unknown } }).process;
  const zlib = proc?.getBuiltinModule?.("node:zlib") as { inflateRawSync?: (d: Uint8Array) => Uint8Array } | undefined;
  const zlibInflate = zlib?.inflateRawSync;
  if (typeof zlibInflate !== "function") return undefined;
  // The cast is structural: the declared return type stays `Uint8Array` so the browser/RN
  // type-check stays clean, but node:zlib hands back a `Buffer`.
  return (data: Uint8Array): string =>
    (zlibInflate.call(zlib, data) as Uint8Array & { toString(encoding: "utf8"): string }).toString("utf8");
}

/** The runtime's native sync inflater, resolved once at module load: the answer cannot change. */
const INFLATE_RAW_SYNC: ((data: Uint8Array) => string) | undefined = /* @__PURE__ */ resolveInflateRawSync(globalThis);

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

/**
 * Native decode of a base64 + raw DEFLATE payload. Only valid when {@linkcode canDecompressSync}
 * is `true`; callers check that first.
 *
 * Decoded bytes feed the inflater synchronously and are fully consumed before this returns, so
 * reusing {@linkcode base64Scratch} (via `setFromBase64`) or a pooled `Buffer` avoids the
 * defensive copy `decodeBase64` makes for `DecompressionStream.write`.
 */
export function decompressJsonSync<T>(data: string): T {
  const inflateToText = INFLATE_RAW_SYNC as (data: Uint8Array) => string;
  const Buf = (globalThis as { Buffer?: BufferConstructorLike }).Buffer;
  if (Buf === undefined) {
    // No `Buffer` to decode through: fall back to the table decoder, but keep the sync inflater.
    return JSON.parse(inflateToText(decodeBase64(data))) as T;
  }
  return JSON.parse(inflateToText(BASE64_SYNC(data, Buf))) as T;
}

/** Decode a base64 + raw DEFLATE (RFC 1951) payload into parsed JSON. */
export async function decompressJson<T>(data: string): Promise<T> {
  if (INFLATE_RAW_SYNC !== undefined && !forceStreamDecompressForTests) return decompressJsonSync<T>(data);

  // `decodeBase64`'s table path returns a view of the shared `base64Scratch`. `writer.write` queues
  // the chunk by reference until the stream starts (a microtask later), so a sibling channel's
  // decode in the same checkpoint could overwrite it: copy scratch-backed views before writing.
  const decoded = decodeBase64(data);
  const bytes = decoded.buffer === base64Scratch.buffer ? decoded.slice() : decoded;
  const stream = new DecompressionStream("deflate-raw");
  const writer = stream.writable.getWriter();
  // Do not await write/close before draining: backpressure on multi-chunk output would deadlock.
  // Absorb write-side rejections so a corrupt payload that fails inflate cannot surface as an
  // unhandled rejection after the reader has already thrown into the caller's catch.
  const writeSide = writer.write(bytes).then(() => writer.close());
  writeSide.catch(() => {});

  const reader = stream.readable.getReader();
  // Fast path: the common small update fits in one stream chunk — no merge, no scratch grow.
  const first = await reader.read();
  if (first.done) return JSON.parse(TEXT_DECODER.decode(new Uint8Array(0))) as T;
  const second = await reader.read();
  if (second.done) {
    // Single chunk: decode in place. `first.value` is owned by the stream and is not retained.
    return JSON.parse(TEXT_DECODER.decode(first.value)) as T;
  }

  // Multi-chunk: merge into the retained scratch, growing only when a frame exceeds the previous max.
  let total = first.value.length + second.value.length;
  const chunks: Uint8Array[] = [first.value, second.value];
  let result = await reader.read();
  while (!result.done) {
    chunks.push(result.value);
    total += result.value.length;
    result = await reader.read();
  }
  if (inflateScratch.length < total) inflateScratch = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    inflateScratch.set(chunk, offset);
    offset += chunk.length;
  }
  return JSON.parse(TEXT_DECODER.decode(inflateScratch.subarray(0, total))) as T;
}
