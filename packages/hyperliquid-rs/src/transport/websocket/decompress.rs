//! Base64 + raw DEFLATE (RFC 1951) JSON decompression for compressed Hyperliquid
//! subscription channels (`fastAssetCtxs`, `l2`, `pac`, `sac`).
//!
//! Mirrors `packages/hyperliquid/src/api/subscription/_methods/_base/_decompress.ts`.

use crate::errors::{HyperliquidError, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use flate2::write::DeflateEncoder;
use flate2::{Compression, Decompress, FlushDecompress, Status};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::cell::RefCell;
use std::io::Write;

/// Maximum decompressed JSON frame size (16 MiB safety cap against raw-DEFLATE bombs).
pub const MAX_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
/// Maximum retained per-thread scratch capacity (4 MiB) so occasional huge snapshots
/// do not pin unbounded memory across quiet periods.
const MAX_RETAINED_SCRATCH_BYTES: usize = 4 * 1024 * 1024;

struct DecompressScratch {
    b64_buf: Vec<u8>,
    out_buf: Vec<u8>,
    decompressor: Decompress,
}

impl DecompressScratch {
    fn new() -> Self {
        Self {
            b64_buf: Vec::with_capacity(4096),
            out_buf: Vec::with_capacity(16 * 1024),
            // `false` = raw DEFLATE (RFC 1951), no zlib/gzip wrapper.
            decompressor: Decompress::new(false),
        }
    }

    #[inline]
    fn maybe_shrink(&mut self) {
        if self.b64_buf.capacity() > MAX_RETAINED_SCRATCH_BYTES {
            self.b64_buf.clear();
            self.b64_buf.shrink_to(64 * 1024);
        }
        if self.out_buf.capacity() > MAX_RETAINED_SCRATCH_BYTES {
            self.out_buf.clear();
            self.out_buf.shrink_to(64 * 1024);
        }
    }
}

thread_local! {
    static DECOMPRESS_SCRATCH: RefCell<DecompressScratch> = RefCell::new(DecompressScratch::new());
}

#[cfg(test)]
thread_local! {
    static TEST_DECOMPRESS_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn test_decompress_calls() -> usize {
    TEST_DECOMPRESS_CALLS.with(|c| c.get())
}

/// Core decode + raw DEFLATE inflate using caller-provided scratch buffers (zero
/// `InflateState` re-allocation per frame).
#[inline]
fn inflate_with_scratch<R>(
    b64: &str,
    scratch: &mut DecompressScratch,
    f: impl FnOnce(&[u8]) -> Result<R>,
) -> Result<R> {
    scratch.b64_buf.clear();
    STANDARD
        .decode_vec(b64, &mut scratch.b64_buf)
        .map_err(|e| HyperliquidError::transport(format!("Invalid base64: {e}")))?;

    scratch.out_buf.clear();
    scratch.decompressor.reset(false);

    let DecompressScratch {
        b64_buf,
        out_buf,
        decompressor,
    } = scratch;

    let mut chunk_buf = [0u8; 16 * 1024];
    let inflate_result = loop {
        let before_in = decompressor.total_in();
        let before_out = decompressor.total_out();
        let input = &b64_buf[before_in as usize..];
        match decompressor.decompress(input, &mut chunk_buf, FlushDecompress::None) {
            Ok(status) => {
                let produced = (decompressor.total_out() - before_out) as usize;
                if produced > 0 {
                    if out_buf.len().saturating_add(produced) > MAX_DECOMPRESSED_BYTES {
                        break Err(HyperliquidError::transport(
                            "Decompressed payload exceeds safety limit",
                        ));
                    }
                    out_buf.extend_from_slice(&chunk_buf[..produced]);
                }
                match status {
                    Status::StreamEnd => break Ok(()),
                    Status::Ok => {
                        if decompressor.total_in() == before_in && produced == 0 {
                            break Err(HyperliquidError::transport(
                                "Invalid raw deflate stream: truncated input",
                            ));
                        }
                    }
                    Status::BufError => {
                        if decompressor.total_in() == before_in && produced == 0 {
                            break Err(HyperliquidError::transport(
                                "Invalid raw deflate stream: unexpected EOF",
                            ));
                        }
                    }
                }
            }
            Err(e) => {
                break Err(HyperliquidError::transport(format!(
                    "Invalid raw deflate stream: {e}"
                )));
            }
        }
    };

    inflate_result.and_then(|()| f(out_buf))
}

/// Decode standard base64 + raw DEFLATE (RFC 1951) into a borrowed byte slice using
/// thread-local reusable scratch buffers (zero `InflateState` re-allocation per frame).
pub(crate) fn with_decompressed_bytes<R>(b64: &str, f: impl FnOnce(&[u8]) -> Result<R>) -> Result<R> {
    #[cfg(test)]
    TEST_DECOMPRESS_CALLS.with(|c| c.set(c.get() + 1));

    // Match TS strict padded base64 contract: empty or non-multiple-of-4 is invalid.
    if b64.is_empty() || b64.len() % 4 != 0 {
        return Err(HyperliquidError::transport("Invalid base64"));
    }

    DECOMPRESS_SCRATCH.with(|cell| {
        if let Ok(mut scratch) = cell.try_borrow_mut() {
            let res = inflate_with_scratch(b64, &mut scratch, f);
            scratch.maybe_shrink();
            res
        } else {
            // Re-entrant call fallback: allocate local scratch without panicking.
            let mut scratch = DecompressScratch::new();
            inflate_with_scratch(b64, &mut scratch, f)
        }
    })
}

/// Decode a strict standard-padded Base64 + raw DEFLATE (RFC 1951, no zlib/gzip header)
/// payload into any `serde::de::DeserializeOwned` type `T`.
///
/// Reuses thread-local scratch buffers so steady-state frames avoid intermediate
/// heap allocations.
pub fn decompress_json<T: DeserializeOwned>(b64: &str) -> Result<T> {
    with_decompressed_bytes(b64, |bytes| {
        serde_json::from_slice::<T>(bytes).map_err(HyperliquidError::Json)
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
