/** Serialization reuse for SDK-owned immutable L1 actions. @module */
import { createKeccakPrefix } from "./_keccak.ts";
import { immutableL1Actions } from "./_l1Registry.ts";
import { type L1Value, MsgpackWriter } from "./_msgpack.ts";

/** Below two Keccak blocks, restoring state costs more than rehashing with WASM. */
const CHECKPOINT_MIN_BYTES = 272;

/** Reused writer for one-shot L1 action serialization (e.g. multi-sig encoding an action once). */
const ENCODE_WRITER = new MsgpackWriter();
let ENCODE_WRITER_BUSY = false;

/**
 * Write an action at the beginning of a reset writer, or return a prefix hasher and leave
 * the writer empty for the fresh tail. Only a registered immutable payload reused after
 * its first hash can take the checkpoint path; small actions continue reusing bytes.
 * Ordinary public signing inputs are encoded on every call. Nonce, vault, expiry, digest,
 * and signature remain fresh on every execution.
 *
 * @param writer The reset preimage writer.
 * @param action The action to hash.
 * @return A checkpoint hasher when only the metadata tail should be written.
 */
export function writeL1Action(
  writer: MsgpackWriter,
  action: Record<string, unknown> | unknown[],
): ((tail: Uint8Array) => Uint8Array) | undefined {
  const entry = immutableL1Actions.get(action);
  if (entry?.bytes !== undefined) {
    if (entry.bytes.length >= CHECKPOINT_MIN_BYTES) {
      return (entry.hashTail ??= createKeccakPrefix(entry.bytes));
    }
    writer.raw(entry.bytes);
    return undefined;
  }
  writer.valueL1(action as L1Value);
  if (entry) entry.bytes = writer.view().slice();
  return undefined;
}

/**
 * Returns the L1-normalized MessagePack bytes of `action`: reuses the cached bytes for an
 * SDK-owned immutable action, or encodes once via `MsgpackWriter.valueL1` and slices.
 *
 * Used by multi-sig L1 signing so the action is normalized and encoded at most once, then spliced
 * into both the inner `[multiSigUser, outerSigner, action]` hash and the outer wrapper hash.
 */
export function encodeL1ActionBytes(action: Record<string, unknown> | unknown[]): Uint8Array {
  const entry = immutableL1Actions.get(action);
  if (entry?.bytes !== undefined) return entry.bytes;
  const nested = ENCODE_WRITER_BUSY;
  const writer = nested ? new MsgpackWriter() : ENCODE_WRITER;
  ENCODE_WRITER_BUSY = true;
  try {
    writer.reset();
    writer.valueL1(action as L1Value);
    const bytes = writer.view().slice();
    if (entry) entry.bytes = bytes;
    return bytes;
  } finally {
    ENCODE_WRITER_BUSY = nested;
  }
}
