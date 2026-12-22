//! Base64 + raw DEFLATE (RFC 1951) JSON decompression for compressed Hyperliquid
//! subscription channels (`fastAssetCtxs`, `l2`, `pac`, `sac`).
//!
//! Mirrors `packages/hyperliquid/src/api/subscription/_methods/_base/_decompress.ts`.

use crate::errors::{HyperliquidError, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::cell::RefCell;
use std::io::{Read, Write};

/// Maximum decompressed JSON frame size (16 MiB safety cap against raw-DEFLATE bombs).
pub const MAX_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
/// Maximum retained per-thread scratch capacity (4 MiB) so occasional huge snapshots
/// do not pin unbounded memory across quiet periods.
const MAX_SCRATCH_CAPACITY: usize = 4 * 1024 * 1024;

struct ScratchBuffers {
    b64: Vec<u8>,
    inflated: Vec<u8>,
}

impl ScratchBuffers {
    fn new() -> Self {
        Self {
            b64: Vec::with_capacity(4096),
            inflated: Vec::with_capacity(16384),
        }
    }

    #[inline]
    fn maybe_shrink(&mut self) {
        if self.b64.capacity() > MAX_SCRATCH_CAPACITY {
            self.b64 = Vec::with_capacity(4096);
        }
        if self.inflated.capacity() > MAX_SCRATCH_CAPACITY {
            self.inflated = Vec::with_capacity(16384);
        }
    }
}

thread_local! {
    static SCRATCH: RefCell<ScratchBuffers> = RefCell::new(ScratchBuffers::new());
}

/// Core decode + raw DEFLATE inflate + JSON parse into `T` using caller-provided buffers.
#[inline]
fn decode_inflate_parse<T: DeserializeOwned>(
    b64: &str,
    b64_buf: &mut Vec<u8>,
    inflated_buf: &mut Vec<u8>,
) -> Result<T> {
    // Match TS strict padded base64 contract: empty or non-multiple-of-4 is invalid.
    if b64.is_empty() || b64.len() % 4 != 0 {
        return Err(HyperliquidError::transport("Invalid base64"));
    }

    b64_buf.clear();
    STANDARD
        .decode_vec(b64, b64_buf)
        .map_err(|e| HyperliquidError::transport(format!("Invalid base64: {e}")))?;

    inflated_buf.clear();
    let mut decoder =
        DeflateDecoder::new(b64_buf.as_slice()).take((MAX_DECOMPRESSED_BYTES + 1) as u64);
    decoder.read_to_end(inflated_buf)?;
    if inflated_buf.len() > MAX_DECOMPRESSED_BYTES {
        return Err(HyperliquidError::transport(
            "Decompressed payload exceeds safety limit",
        ));
    }

    let parsed = serde_json::from_slice::<T>(inflated_buf)?;
    Ok(parsed)
}

/// Decode a strict standard-padded Base64 + raw DEFLATE (RFC 1951, no zlib/gzip header)
/// payload into any `serde::de::DeserializeOwned` type `T`.
///
/// Reuses thread-local scratch buffers so steady-state frames avoid intermediate
/// heap allocations.
pub fn decompress_json<T: DeserializeOwned>(b64: &str) -> Result<T> {
    SCRATCH.with(|cell| {
        if let Ok(mut scratch) = cell.try_borrow_mut() {
            let ScratchBuffers { b64: b64_buf, inflated: inflated_buf } = &mut *scratch;
            let res = decode_inflate_parse(b64, b64_buf, inflated_buf);
            scratch.maybe_shrink();
            res
        } else {
            // Re-entrant call fallback: allocate local buffers without panicking.
            let mut b64_buf = Vec::new();
            let mut inflated_buf = Vec::new();
            decode_inflate_parse(b64, &mut b64_buf, &mut inflated_buf)
        }
    })
}

/// Decode a strict standard-padded Base64 + raw DEFLATE (RFC 1951) payload into
/// a dynamic `serde_json::Value`.
#[inline]
pub fn decompress_json_value(b64: &str) -> Result<Value> {
    decompress_json::<Value>(b64)
}

/// Encode a UTF-8 JSON string using raw DEFLATE (RFC 1951) + standard Base64 padding.
///
/// Useful for unit tests, loopback servers, and microbenchmarks.
pub fn compress_json_for_test(json: &str) -> String {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(json.as_bytes())
        .expect("in-memory DeflateEncoder write cannot fail");
    let compressed = encoder
        .finish()
        .expect("in-memory DeflateEncoder finish cannot fail");
    STANDARD.encode(&compressed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roundtrip_json_value() {
        let payload = json!({
            "coin": "BTC",
            "levels": [[{"px": "100000.0", "sz": "1.5", "n": 3}], []],
            "time": 1700000000000u64
        });
        let raw = serde_json::to_string(&payload).unwrap();
        let compressed = compress_json_for_test(&raw);
        let decoded = decompress_json_value(&compressed).unwrap();
        assert_eq!(decoded, payload);
    }

    #[test]
    fn rejects_empty_and_invalid_base64() {
        assert!(decompress_json_value("").is_err());
        assert!(decompress_json_value("abc").is_err());
        assert!(decompress_json_value("!!!!").is_err());
        // Missing padding
        let valid = compress_json_for_test(r#"{"a":1}"#);
        if let Some(unpadded) = valid.strip_suffix('=') {
            assert!(decompress_json_value(unpadded).is_err());
        }
    }

    #[test]
    fn rejects_zlib_header_and_corrupt_deflate() {
        use flate2::write::ZlibEncoder;
        let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
        z.write_all(br#"{"a":1}"#).unwrap();
        let b64 = STANDARD.encode(z.finish().unwrap());
        // Raw DEFLATE must reject zlib-wrapped payloads.
        assert!(decompress_json_value(&b64).is_err());

        // Valid base64 of garbage bytes.
        let garbage = STANDARD.encode(b"not valid raw deflate stream");
        assert!(decompress_json_value(&garbage).is_err());
    }

    #[test]
    fn rejects_invalid_json_inside_valid_deflate() {
        let compressed = compress_json_for_test("{not valid json");
        assert!(decompress_json_value(&compressed).is_err());
    }
}
