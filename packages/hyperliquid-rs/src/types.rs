//! Shared validated wire primitives matching `packages/hyperliquid/src/api/_schemas.ts`.

use crate::errors::{HyperliquidError, Result};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Maximum exponent magnitude expanded to plain digits in `normalize_decimal_string`.
const MAX_DECIMAL_EXPONENT: i64 = 1000;

/// Lowercase hex LUT for fast zero-overhead byte encoding.
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Encode a 32-byte slice as lowercase `"0x" + 64 hex chars`.
#[inline]
pub fn bytes32_to_hex0x(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(66);
    out.push_str("0x");
    for &b in bytes {
        out.push(HEX_DIGITS[(b >> 4) as usize] as char);
        out.push(HEX_DIGITS[(b & 0x0f) as usize] as char);
    }
    out
}

/// Encode arbitrary bytes as lowercase `"0x..."`.
#[inline]
pub fn bytes_to_hex0x(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 + bytes.len() * 2);
    out.push_str("0x");
    for &b in bytes {
        out.push(HEX_DIGITS[(b >> 4) as usize] as char);
        out.push(HEX_DIGITS[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decode a `0x`-prefixed hex string of exact byte length `N`.
#[inline]
pub fn decode_hex_fixed<const N: usize>(s: &str) -> Result<[u8; N]> {
    let raw = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .ok_or_else(|| HyperliquidError::validation(format!("Expected 0x-prefixed hex, got {s}")))?;
    if raw.len() != N * 2 {
        return Err(HyperliquidError::validation(format!(
            "Expected {}-byte hex string ({} chars), got {} chars",
            N,
            N * 2 + 2,
            s.len()
        )));
    }
    let mut out = [0u8; N];
    let bytes = raw.as_bytes();
    for i in 0..N {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

#[inline(always)]
pub(crate) fn hex_nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(HyperliquidError::validation(format!(
            "Invalid hex character: 0x{b:02x}"
        ))),
    }
}

/// Returns `true` when `value` is a lowercase `0x`-prefixed hex string (with optional exact length).
#[inline]
pub fn is_lower_hex(value: &str, exact_length: Option<usize>) -> bool {
    let bytes = value.as_bytes();
    if let Some(len) = exact_length {
        if bytes.len() != len {
            return false;
        }
    } else if bytes.len() < 3 {
        return false;
    }
    if bytes[0] != b'0' || bytes[1] != b'x' {
        return false;
    }
    bytes[2..]
        .iter()
        .all(|&c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// Normalize and validate a `0x`-prefixed hex string (lowercased).
pub fn normalize_hex(value: &str) -> Result<String> {
    if is_lower_hex(value, None) {
        return Ok(value.to_owned());
    }
    let bytes = value.as_bytes();
    if bytes.len() < 3 || bytes[0] != b'0' || (bytes[1] != b'x' && bytes[1] != b'X') {
        return Err(HyperliquidError::validation(format!(
            "Invalid hex string: {value}"
        )));
    }
    if !bytes[2..].iter().all(u8::is_ascii_hexdigit) {
        return Err(HyperliquidError::validation(format!(
            "Invalid hex string: {value}"
        )));
    }
    Ok(value.to_ascii_lowercase())
}

/// Normalize and validate a 42-char Ethereum address (`0x` + 40 lowercase hex chars).
pub fn normalize_address(value: &str) -> Result<String> {
    if is_lower_hex(value, Some(42)) {
        return Ok(value.to_owned());
    }
    if value.len() != 42 {
        return Err(HyperliquidError::validation(format!(
            "Invalid address length (expected 42): {value}"
        )));
    }
    normalize_hex(value)
}

/// Normalize and validate a 34-char client order ID (`0x` + 32 lowercase hex chars).
pub fn normalize_cloid(value: &str) -> Result<String> {
    if is_lower_hex(value, Some(34)) {
        return Ok(value.to_owned());
    }
    if value.len() != 34 {
        return Err(HyperliquidError::validation(format!(
            "Invalid cloid length (expected 34): {value}"
        )));
    }
    normalize_hex(value)
}

/// Build a client order ID from a `u128` (`0 <= n < 2^128`), matching `cloidFromInt`.
#[inline]
pub fn cloid_from_int(n: u128) -> String {
    format!("0x{n:032x}")
}

/// Parse a `0x`-prefixed hex chain ID into a non-negative `u64` (within JS safe integer range `<= 2^53 - 1`).
pub fn parse_hex_chain_id(chain_id: &str) -> Result<u64> {
    let raw = chain_id
        .strip_prefix("0x")
        .or_else(|| chain_id.strip_prefix("0X"))
        .ok_or_else(|| {
            HyperliquidError::validation(format!(
                "Invalid signatureChainId: expected 0x-prefixed hex, got {chain_id}"
            ))
        })?;
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HyperliquidError::validation(format!(
            "Invalid signatureChainId: {chain_id}"
        )));
    }
    let val = u64::from_str_radix(raw, 16).map_err(|_| {
        HyperliquidError::validation(format!("signatureChainId out of range: {chain_id}"))
    })?;
    if val > 9_007_199_254_740_991 {
        return Err(HyperliquidError::validation(format!(
            "signatureChainId exceeds safe integer range: {chain_id}"
        )));
    }
    Ok(val)
}

/// Fast check: already-normalized unsigned decimal string (no leading/trailing zeros or exponent).
#[inline]
pub fn is_canonical_unsigned_decimal(value: &str) -> bool {
    let bytes = value.as_bytes();
    let len = bytes.len();
    if len == 0 {
        return false;
    }
    let first = bytes[0];
    if first == b'0' {
        if len == 1 {
            return true;
        }
        if bytes[1] != b'.' || len == 2 || bytes[len - 1] == b'0' {
            return false;
        }
        return bytes[2..].iter().all(u8::is_ascii_digit);
    }
    if !(b'1'..=b'9').contains(&first) {
        return false;
    }
    let mut has_dot = false;
    for (i, &c) in bytes.iter().enumerate().skip(1) {
        if c == b'.' {
            if has_dot || i == len - 1 {
                return false;
            }
            has_dot = true;
        } else if !c.is_ascii_digit() {
            return false;
        }
    }
    !has_dot || bytes[len - 1] != b'0'
}

/// Fast check: already-normalized signed decimal string (excluding `"-0"`).
#[inline]
pub fn is_canonical_decimal(value: &str) -> bool {
    if let Some(rest) = value.strip_prefix('-') {
        if rest == "0" {
            return false;
        }
        is_canonical_unsigned_decimal(rest)
    } else {
        is_canonical_unsigned_decimal(value)
    }
}

/// Expand scientific notation (`1e-8`, `1.5E+3`) up to `|exp| <= 1000`.
fn expand_exponent_notation(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let e_pos = bytes.iter().position(|&b| b == b'e' || b == b'E')?;
    let mantissa = &value[..e_pos];
    let exp_part = &value[e_pos + 1..];
    if exp_part.is_empty() {
        return None;
    }
    let (exp_neg, exp_digits) = if let Some(r) = exp_part.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = exp_part.strip_prefix('+') {
        (false, r)
    } else {
        (false, exp_part)
    };
    if exp_digits.is_empty() || !exp_digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let exp_abs: i64 = exp_digits.parse().ok()?;
    let exp = if exp_neg { -exp_abs } else { exp_abs };
    if exp.abs() > MAX_DECIMAL_EXPONENT {
        return None;
    }

    let (sign, unsigned) = if let Some(r) = mantissa.strip_prefix('-') {
        ("-", r)
    } else {
        ("", mantissa)
    };
    let (int_part, frac_part) = match unsigned.split_once('.') {
        Some((i, f)) => {
            if i.is_empty() || f.is_empty() {
                return None;
            }
            (i, f)
        }
        None => {
            if unsigned.is_empty() {
                return None;
            }
            (unsigned, "")
        }
    };
    if !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }

    let digits = format!("{int_part}{frac_part}");
    let point = int_part.len() as i64 + exp;
    let expanded = if point <= 0 {
        format!("{sign}0.{}{digits}", "0".repeat((-point) as usize))
    } else if (point as usize) >= digits.len() {
        format!("{sign}{digits}{}", "0".repeat(point as usize - digits.len()))
    } else {
        let p = point as usize;
        format!("{sign}{}.{}", &digits[..p], &digits[p..])
    };
    Some(expanded)
}

/// Exact port of `normalizeDecimalString` from `src/api/_schemas.ts`.
pub fn normalize_decimal_string(value: &str) -> String {
    if is_canonical_decimal(value) {
        return value.to_owned();
    }
    let expanded_owned = expand_exponent_notation(value);
    let s = expanded_owned.as_deref().unwrap_or(value);
    let (sign, rest) = if let Some(r) = s.strip_prefix('-') {
        ("-", r)
    } else {
        ("", s)
    };
    let (int_raw, frac_raw) = match rest.split_once('.') {
        Some((i, f)) => {
            if f.contains('.') {
                return value.to_owned();
            }
            (i, f)
        }
        None => (rest, ""),
    };
    if (int_raw.is_empty() && frac_raw.is_empty())
        || !int_raw.bytes().all(|b| b.is_ascii_digit())
        || !frac_raw.bytes().all(|b| b.is_ascii_digit())
    {
        return value.to_owned();
    }

    let int_trimmed = int_raw.trim_start_matches('0');
    let int = if int_trimmed.is_empty() {
        "0"
    } else {
        int_trimmed
    };
    let frac = frac_raw.trim_end_matches('0');
    let body = if frac.is_empty() {
        int.to_owned()
    } else {
        format!("{int}.{frac}")
    };
    if sign == "-" && body != "0" {
        format!("-{body}")
    } else {
        body
    }
}

/// Normalize & validate an unsigned decimal string (matches `UnsignedDecimal` schema).
pub fn normalize_unsigned_decimal(value: &str) -> Result<String> {
    if is_canonical_unsigned_decimal(value) {
        return Ok(value.to_owned());
    }
    let norm = normalize_decimal_string(value);
    if is_canonical_unsigned_decimal(&norm) {
        Ok(norm)
    } else {
        Err(HyperliquidError::validation(format!(
            "Invalid unsigned decimal: {value}"
        )))
    }
}

/// Normalize & validate a signed decimal string (matches `Decimal` schema).
pub fn normalize_signed_decimal(value: &str) -> Result<String> {
    if is_canonical_decimal(value) {
        return Ok(value.to_owned());
    }
    let norm = normalize_decimal_string(value);
    if is_canonical_decimal(&norm) {
        Ok(norm)
    } else {
        Err(HyperliquidError::validation(format!(
            "Invalid decimal: {value}"
        )))
    }
}

/// Validate a percentage string (`/^[0-9]+(\.[0-9]+)?%$/`).
pub fn validate_percent(value: &str) -> Result<String> {
    let Some(num) = value.strip_suffix('%') else {
        return Err(HyperliquidError::validation(format!(
            "Invalid percent: {value}"
        )));
    };
    let ok = match num.split_once('.') {
        Some((i, f)) => {
            !i.is_empty()
                && !f.is_empty()
                && i.bytes().all(|b| b.is_ascii_digit())
                && f.bytes().all(|b| b.is_ascii_digit())
        }
        None => !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()),
    };
    if ok {
        Ok(value.to_owned())
    } else {
        Err(HyperliquidError::validation(format!(
            "Invalid percent: {value}"
        )))
    }
}

/// ECDSA secp256k1 signature in Hyperliquid wire format (`{ r, s, v }` in exact key order).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    pub r: String,
    pub s: String,
    pub v: u8,
}

impl Signature {
    /// Trim leading zeros immediately after `"0x"` in `r` and `s` (required for multi-sig inner signatures).
    pub fn trimmed(&self) -> Self {
        Self {
            r: trim_hex_leading_zeros(&self.r),
            s: trim_hex_leading_zeros(&self.s),
            v: self.v,
        }
    }

    /// Parse a 65-byte `0x`-prefixed hex signature into `{ r, s, v }` with `v` normalized to `27 | 28`.
    pub fn from_hex(hex_sig: &str) -> Result<Self> {
        let bytes = decode_hex_fixed::<65>(hex_sig).map_err(|_| {
            HyperliquidError::wallet("Invalid signature hex: expected 65-byte 0x-prefixed string")
        })?;
        let v = match bytes[64] {
            0 | 27 => 27,
            1 | 28 => 28,
            other => {
                return Err(HyperliquidError::wallet(format!(
                    "Invalid signature recovery id v={other}"
                )));
            }
        };
        let mut r = [0u8; 32];
        let mut s = [0u8; 32];
        r.copy_from_slice(&bytes[..32]);
        s.copy_from_slice(&bytes[32..64]);
        Ok(Self {
            r: bytes32_to_hex0x(&r),
            s: bytes32_to_hex0x(&s),
            v,
        })
    }
}

/// Strip leading `'0'` chars after `"0x"` (matching TS `hex.replace(/^0x0+/, "0x")`).
#[inline]
pub fn trim_hex_leading_zeros(hex: &str) -> String {
    if let Some(rest) = hex.strip_prefix("0x") {
        let trimmed = rest.trim_start_matches('0');
        if trimmed.is_empty() {
            "0x".to_owned()
        } else {
            format!("0x{trimmed}")
        }
    } else {
        hex.to_owned()
    }
}

/// Order ID: either a numeric `u64` or a 34-char `Cloid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OidOrCloid {
    Oid(u64),
    Cloid(String),
}

impl From<u64> for OidOrCloid {
    fn from(v: u64) -> Self {
        Self::Oid(v)
    }
}

impl From<String> for OidOrCloid {
    fn from(v: String) -> Self {
        Self::Cloid(v)
    }
}

impl From<&str> for OidOrCloid {
    fn from(v: &str) -> Self {
        Self::Cloid(v.to_owned())
    }
}

impl fmt::Display for OidOrCloid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Oid(n) => write!(f, "{n}"),
            Self::Cloid(c) => f.write_str(c),
        }
    }
}
