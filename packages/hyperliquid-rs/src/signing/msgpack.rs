//! Single-buffer MessagePack encoder matching `@bloxwap/hyperliquid` / `@std/msgpack` L1 encoding
//! byte-for-byte.

use crate::errors::{HyperliquidError, Result};
use serde_json::Value;

/// Maximum JavaScript safe integer (`2^53 - 1`), used when classifying `f64` values.
const MAX_SAFE_INTEGER_F64: f64 = 9_007_199_254_740_991.0;

/// Single-buffer MessagePack writer preserving exact `serde_json::Map` key insertion order.
#[derive(Debug, Clone)]
pub struct MsgpackWriter {
    buf: Vec<u8>,
}

impl Default for MsgpackWriter {
    #[inline]
    fn default() -> Self {
        Self::with_capacity(1024)
    }
}

impl MsgpackWriter {
    /// Create a writer with default initial capacity (1024 bytes).
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a writer with preallocated byte capacity.
    #[inline]
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    /// Clear written bytes while retaining allocated capacity.
    #[inline]
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    /// Current encoded byte length.
    #[inline]
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// Returns `true` if no bytes have been written.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Allocated buffer capacity in bytes.
    #[inline]
    pub fn capacity(&self) -> usize {
        self.buf.capacity()
    }

    /// Borrow the encoded bytes written so far.
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    /// Consume the writer and return the underlying byte vector.
    #[inline]
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    /// Append raw untagged bytes verbatim.
    #[inline]
    pub fn write_raw(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Append a single raw untagged byte.
    #[inline]
    pub fn write_u8(&mut self, b: u8) {
        self.buf.push(b);
    }

    /// Append an untagged big-endian `u64`.
    #[inline]
    pub fn write_u64_be(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    /// Encode MessagePack `nil` (`0xc0`).
    #[inline]
    pub fn write_null(&mut self) {
        self.buf.push(0xc0);
    }

    /// Encode MessagePack `bool` (`0xc2` false / `0xc3` true).
    #[inline]
    pub fn write_bool(&mut self, v: bool) {
        self.buf.push(if v { 0xc3 } else { 0xc2 });
    }

    /// Encode an unsigned integer matching L1 MessagePack rules:
    /// - `0..=127`: positive fixint
    /// - `128..=255`: `0xcc` + `u8`
    /// - `256..=65535`: `0xcd` + `u16` BE
    /// - `65536..=u32::MAX`: `0xce` + `u32` BE
    /// - `> u32::MAX`: `0xcf` + `u64` BE
    #[inline]
    pub fn write_u64(&mut self, v: u64) {
        if v <= 0x7f {
            self.buf.push(v as u8);
        } else if v <= u8::MAX as u64 {
            self.buf.push(0xcc);
            self.buf.push(v as u8);
        } else if v <= u16::MAX as u64 {
            self.buf.push(0xcd);
            self.buf.extend_from_slice(&(v as u16).to_be_bytes());
        } else if v <= u32::MAX as u64 {
            self.buf.push(0xce);
            self.buf.extend_from_slice(&(v as u32).to_be_bytes());
        } else {
            self.buf.push(0xcf);
            self.buf.extend_from_slice(&v.to_be_bytes());
        }
    }

    /// Encode a signed integer matching L1 MessagePack rules:
    /// non-negative values use unsigned forms (`write_u64`), negative values use:
    /// - `-32..=-1`: negative fixint `(v as i8) as u8`
    /// - `-128..=-33`: `0xd0` + `i8`
    /// - `-32768..=-129`: `0xd1` + `i16` BE
    /// - `i32::MIN..=-32769`: `0xd2` + `i32` BE
    /// - `< i32::MIN`: `0xd3` + `i64` BE
    #[inline]
    pub fn write_i64(&mut self, v: i64) {
        if v >= 0 {
            self.write_u64(v as u64);
            return;
        }
        if v >= -32 {
            self.buf.push((v as i8) as u8);
        } else if v >= i8::MIN as i64 {
            self.buf.push(0xd0);
            self.buf.push((v as i8) as u8);
        } else if v >= i16::MIN as i64 {
            self.buf.push(0xd1);
            self.buf.extend_from_slice(&(v as i16).to_be_bytes());
        } else if v >= i32::MIN as i64 {
            self.buf.push(0xd2);
            self.buf.extend_from_slice(&(v as i32).to_be_bytes());
        } else {
            self.buf.push(0xd3);
            self.buf.extend_from_slice(&v.to_be_bytes());
        }
    }

    /// Encode an IEEE 754 `f64` as `0xcb` + 8-byte BE float64.
    #[inline]
    pub fn write_f64_raw(&mut self, v: f64) {
        self.buf.push(0xcb);
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    /// Encode a UTF-8 string using byte-length headers (`fixstr`/`str8`/`str16`/`str32`).
    #[inline]
    pub fn write_str(&mut self, s: &str) -> Result<()> {
        let len = s.len();
        if len < 32 {
            self.buf.push(0xa0 | (len as u8));
        } else if len <= u8::MAX as usize {
            self.buf.push(0xd9);
            self.buf.push(len as u8);
        } else if len <= u16::MAX as usize {
            self.buf.push(0xda);
            self.buf.extend_from_slice(&(len as u16).to_be_bytes());
        } else if len <= u32::MAX as usize {
            self.buf.push(0xdb);
            self.buf.extend_from_slice(&(len as u32).to_be_bytes());
        } else {
            return Err(HyperliquidError::validation(
                "Cannot safely encode string with size larger than 32 bits",
            ));
        }
        self.buf.extend_from_slice(s.as_bytes());
        Ok(())
    }

    /// Encode a MessagePack array header (`fixarray`/`array16`/`array32`).
    #[inline]
    pub fn write_array_header(&mut self, len: usize) -> Result<()> {
        if len < 16 {
            self.buf.push(0x90 | (len as u8));
        } else if len <= u16::MAX as usize {
            self.buf.push(0xdc);
            self.buf.extend_from_slice(&(len as u16).to_be_bytes());
        } else if len <= u32::MAX as usize {
            self.buf.push(0xdd);
            self.buf.extend_from_slice(&(len as u32).to_be_bytes());
        } else {
            return Err(HyperliquidError::validation(
                "Cannot safely encode array with size larger than 32 bits",
            ));
        }
        Ok(())
    }

    /// Encode a MessagePack map header (`fixmap`/`map16`/`map32`).
    #[inline]
    pub fn write_map_header(&mut self, len: usize) -> Result<()> {
        if len < 16 {
            self.buf.push(0x80 | (len as u8));
        } else if len <= u16::MAX as usize {
            self.buf.push(0xde);
            self.buf.extend_from_slice(&(len as u16).to_be_bytes());
        } else if len <= u32::MAX as usize {
            self.buf.push(0xdf);
            self.buf.extend_from_slice(&(len as u32).to_be_bytes());
        } else {
            return Err(HyperliquidError::validation(
                "Cannot safely encode map with size larger than 32 bits",
            ));
        }
        Ok(())
    }

    /// Encode an arbitrary JSON value using L1 action MessagePack rules, preserving exact object
    /// key insertion order (`serde_json` `preserve_order` feature).
    pub fn encode_l1_value(&mut self, value: &Value) -> Result<()> {
        self.encode_l1_value_depth(value, 0)
    }

    fn encode_l1_value_depth(&mut self, value: &Value, depth: usize) -> Result<()> {
        const MAX_MSGPACK_DEPTH: usize = 256;
        if depth > MAX_MSGPACK_DEPTH {
            return Err(HyperliquidError::validation(
                "MessagePack nesting depth exceeded",
            ));
        }
        match value {
            Value::Null => {
                self.write_null();
                Ok(())
            }
            Value::Bool(b) => {
                self.write_bool(*b);
                Ok(())
            }
            Value::Number(n) => {
                if let Some(u) = n.as_u64() {
                    self.write_u64(u);
                    Ok(())
                } else if let Some(i) = n.as_i64() {
                    self.write_i64(i);
                    Ok(())
                } else if let Some(f) = n.as_f64() {
                    // Match JS `@std/msgpack` + L1 `adjust`:
                    // - `-0.0` and `0.0` encode as positive fixint `0x00`
                    // - finite integral doubles in JS safe-integer range `[-(2^53-1), 2^53-1]`
                    //   encode as integers (including 64-bit widening outside int32/uint32)
                    // - fractional floats and out-of-safe-range doubles (e.g. `2^53`, `1e300`)
                    //   encode as IEEE-754 float64 (`0xcb`)
                    if f == 0.0 {
                        self.buf.push(0x00);
                    } else if f.is_finite()
                        && f.fract() == 0.0
                        && (-MAX_SAFE_INTEGER_F64..=MAX_SAFE_INTEGER_F64).contains(&f)
                    {
                        if f >= 0.0 {
                            self.write_u64(f as u64);
                        } else {
                            self.write_i64(f as i64);
                        }
                    } else {
                        self.write_f64_raw(f);
                    }
                    Ok(())
                } else {
                    Err(HyperliquidError::validation(
                        "Cannot safely encode number into messagepack",
                    ))
                }
            }
            Value::String(s) => self.write_str(s),
            Value::Array(arr) => {
                self.write_array_header(arr.len())?;
                for elem in arr {
                    self.encode_l1_value_depth(elem, depth + 1)?;
                }
                Ok(())
            }
            Value::Object(map) => {
                self.write_map_header(map.len())?;
                for (k, v) in map {
                    self.write_str(k)?;
                    self.encode_l1_value_depth(v, depth + 1)?;
                }
                Ok(())
            }
        }
    }
}

/// Encode a JSON value into an independent L1 MessagePack byte vector.
pub fn encode_l1_to_vec(value: &Value) -> Result<Vec<u8>> {
    let mut writer = MsgpackWriter::new();
    writer.encode_l1_value(value)?;
    Ok(writer.into_bytes())
}

/// Encode the 3-element multi-sig inner array `[multi_sig_user_lower, outer_signer_lower, <raw_action_msgpack>]`
/// in a single pass without re-encoding the action tree.
pub fn encode_multi_sig_inner(
    multi_sig_user_lower: &str,
    outer_signer_lower: &str,
    raw_action_msgpack: &[u8],
) -> Result<Vec<u8>> {
    let cap = 1
        + 5
        + multi_sig_user_lower.len()
        + 5
        + outer_signer_lower.len()
        + raw_action_msgpack.len();
    let mut writer = MsgpackWriter::with_capacity(cap);
    writer.write_u8(0x93); // fixarray of length 3
    writer.write_str(multi_sig_user_lower)?;
    writer.write_str(outer_signer_lower)?;
    writer.write_raw(raw_action_msgpack);
    Ok(writer.into_bytes())
}
