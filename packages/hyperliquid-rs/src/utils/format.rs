//! Price and size formatting per Hyperliquid tick and lot size rules, plus `float_to_wire`
//! mirroring both `@bloxwap/hyperliquid` and the Python SDK's `float_to_wire`.

use crate::errors::{HyperliquidError, Result};
use crate::utils::decimal::{
    non_finite_label, strip_trailing_zeros_in_place, to_decimal, DecimalParts, MAX_FIXED_EXPONENT,
};
use std::fmt::Write as _;

/// Market type governing the maximum decimal places for prices:
/// - `Perp`: `6 - sz_decimals`
/// - `Spot`: `8 - sz_decimals`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MarketType {
    #[default]
    Perp,
    Spot,
}

/// Base `10^9` for exact IEEE-754 decimal expansion without external bigint dependencies.
const BIG_BASE: u64 = 1_000_000_000;
const FIVE_POW_13: u64 = 1_220_703_125; // 5^13
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0; // 2^53 - 1

/// Multiply a little-endian base-`10^9` unsigned integer in place by `factor` (must satisfy
/// `factor <= 1_220_703_125` so `(BIG_BASE - 1) * factor + carry < u64::MAX`).
#[inline]
fn mul_small(limbs: &mut Vec<u32>, factor: u64) {
    let mut carry: u64 = 0;
    for limb in limbs.iter_mut() {
        let prod = (*limb as u64) * factor + carry;
        *limb = (prod % BIG_BASE) as u32;
        carry = prod / BIG_BASE;
    }
    while carry > 0 {
        limbs.push((carry % BIG_BASE) as u32);
        carry /= BIG_BASE;
    }
}

/// Convert a non-empty little-endian base-`10^9` integer (with non-zero top limb) to ASCII digits.
fn limbs_to_decimal(limbs: &[u32]) -> String {
    if limbs.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(limbs.len() * 9);
    let last = limbs.len() - 1;
    let _ = write!(out, "{}", limbs[last]);
    for &limb in limbs[..last].iter().rev() {
        let _ = write!(out, "{limb:09}");
    }
    out
}

/// Decompose a finite IEEE-754 double into its EXACT decimal expansion as [`DecimalParts`].
///
/// Mirrors CPython's `f"{x:.8f}"` input semantics: expands `mantissa × 2^e` exactly using
/// base-`10^9` big-integer arithmetic (`mantissa << e` for `e >= 0`, `mantissa × 5^(-e) × 10^e`
/// for `e < 0`). Zero (including `-0.0`) returns `{ sign: 1, digits: "", exp: 0 }`.
pub fn exact_decimal_parts(x: f64) -> DecimalParts {
    if !x.is_finite() || x == 0.0 {
        return DecimalParts {
            sign: 1,
            digits: String::new(),
            exp: 0,
        };
    }

    let sign: i8 = if x < 0.0 { -1 } else { 1 };
    let bits = x.abs().to_bits();
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let frac_bits = bits & 0x000f_ffff_ffff_ffff;

    let (mut mantissa, mut e) = if exp_bits == 0 {
        // Subnormal: no implicit leading bit, exponent fixed at -1074.
        (frac_bits, -1074i32)
    } else {
        // Normal: implicit leading bit at 2^52; exponent = exp_bits - 1023 - 52.
        ((1u64 << 52) | frac_bits, exp_bits - 1075)
    };

    // Strip trailing binary zeros to minimize the exponent magnitude while preserving exact value.
    let tz = mantissa.trailing_zeros();
    mantissa >>= tz;
    e += tz as i32;

    let mut limbs = Vec::with_capacity(4);
    let mut m = mantissa;
    while m > 0 {
        limbs.push((m % BIG_BASE) as u32);
        m /= BIG_BASE;
    }

    if e >= 0 {
        let mut rem = e as u32;
        while rem >= 29 {
            mul_small(&mut limbs, 1u64 << 29);
            rem -= 29;
        }
        if rem > 0 {
            mul_small(&mut limbs, 1u64 << rem);
        }
        let mut digits = limbs_to_decimal(&limbs);
        let exp = digits.len() as i64;
        strip_trailing_zeros_in_place(&mut digits);
        DecimalParts { sign, digits, exp }
    } else {
        // x = mantissa / 2^(-e) = mantissa × 5^(-e) × 10^e.
        let mut rem = (-e) as u32;
        while rem >= 13 {
            mul_small(&mut limbs, FIVE_POW_13);
            rem -= 13;
        }
        if rem > 0 {
            mul_small(&mut limbs, 5u64.pow(rem));
        }
        let mut digits = limbs_to_decimal(&limbs);
        let exp = digits.len() as i64 + e as i64;
        strip_trailing_zeros_in_place(&mut digits);
        DecimalParts { sign, digits, exp }
    }
}

/// Index of the decimal point in a plain non-negative decimal string — `"97123"`, `"0.05"`,
/// `"7.250"` — or `str.len()` when it has none; `None` for any other shape (sign, exponent,
/// separators, a leading zero on a multi-digit integer part, a bare or trailing point).
#[inline]
fn plain_decimal_point(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let len = bytes.len();
    if len == 0 || len > MAX_FIXED_EXPONENT as usize {
        return None;
    }
    let mut dot = len;
    for (i, &c) in bytes.iter().enumerate() {
        if c == b'.' {
            if dot != len || i == 0 || i == len - 1 {
                return None;
            }
            dot = i;
        } else if !c.is_ascii_digit() {
            return None;
        }
    }
    // A leading "0" is only plain as the whole integer part ("0" or "0.x"), never as padding ("007").
    if bytes[0] == b'0' && dot > 1 {
        return None;
    }
    Some(dot)
}

/// End index of `bytes` truncated to `decimals` fraction digits, with trailing fraction zeros
/// dropped; at most `dot + 1` when no significant fraction digit survives (the value is an integer).
#[inline]
fn truncated_end(bytes: &[u8], dot: usize, decimals: usize) -> usize {
    let mut end = bytes
        .len()
        .min(dot.saturating_add(1).saturating_add(decimals));
    while end > dot + 1 && bytes[end - 1] == b'0' {
        end -= 1;
    }
    end
}

/// Format price according to Hyperliquid tick rules:
/// - Truncates (`ROUND_DOWN`) to at most `6 - sz_decimals` (perp) or `8 - sz_decimals` (spot)
///   decimal places
/// - If not an integer after decimal truncation, truncates (`ROUND_DOWN`) to 5 significant figures
/// - Integer prices are exempt from the 5 significant figure cap
/// - Returns `Err(HyperliquidError::Format)` if invalid, non-finite, or truncated to `0`.
pub fn format_price(price: &str, sz_decimals: u32, market: MarketType) -> Result<String> {
    let max_decimals: usize = match market {
        MarketType::Perp => 6u32.saturating_sub(sz_decimals) as usize,
        MarketType::Spot => 8u32.saturating_sub(sz_decimals) as usize,
    };

    // Fast path for plain non-negative decimals: identical to the exact path below, done via
    // direct string slicing with zero intermediate decimal parsing.
    if let Some(dot) = plain_decimal_point(price) {
        let bytes = price.as_bytes();
        let end = truncated_end(bytes, dot, max_decimals);
        let zero_integer = dot == 1 && bytes[0] == b'0';
        if end <= dot + 1 {
            // An integer after truncation (or before it: `end == dot` when there is no point),
            // exempt from the significant-figure cap.
            if zero_integer {
                return Err(HyperliquidError::format(
                    "Price is too small and was truncated to 0",
                ));
            }
            return Ok(price[..dot].to_owned());
        }
        if dot >= 5 && !zero_integer {
            // The integer part alone carries 5+ significant figures: keep 5, zero the rest, drop the fraction.
            if dot == 5 {
                return Ok(price[..5].to_owned());
            }
            let mut out = String::with_capacity(dot);
            out.push_str(&price[..5]);
            for _ in 0..(dot - 5) {
                out.push('0');
            }
            return Ok(out);
        }
        // Keep 5 significant figures, counted from the first non-zero digit ("0.000123456" keeps "12345").
        let mut first = 0usize;
        if zero_integer {
            first = dot + 1;
            while bytes[first] == b'0' {
                first += 1;
            }
        }
        let mut cut = end.min(first + 5 + usize::from(first <= dot)); // +1 steps over the point
        while bytes[cut - 1] == b'0' {
            cut -= 1;
        }
        if bytes[cut - 1] == b'.' {
            cut -= 1;
        }
        return Ok(price[..cut].to_owned());
    }

    let mut result = to_decimal(price, "price")?;
    result.to_decimal_places(max_decimals as i64);

    // Integers are exempt from the 5-sig-fig cap.
    if !result.is_integer() {
        result.to_significant_digits(5);
    }

    if result.digits.is_empty() {
        return Err(HyperliquidError::format(
            "Price is too small and was truncated to 0",
        ));
    }

    result.try_to_fixed()
}

/// Convenience wrapper for [`format_price`] accepting an `f64`.
pub fn format_price_f64(price: f64, sz_decimals: u32, market: MarketType) -> Result<String> {
    if !price.is_finite() {
        return Err(HyperliquidError::format(format!(
            "Invalid price: {} is not finite",
            non_finite_label(price)
        )));
    }
    if price == 0.0 {
        return format_price("0", sz_decimals, market);
    }
    let s = price.to_string();
    format_price(&s, sz_decimals, market)
}

/// Format size according to Hyperliquid lot-size rules:
/// - Truncates (`ROUND_DOWN`) to `sz_decimals` decimal places
/// - Returns `Err(HyperliquidError::Format)` if invalid, non-finite, or truncated to `0`.
pub fn format_size(size: &str, sz_decimals: u32) -> Result<String> {
    if let Some(dot) = plain_decimal_point(size) {
        let bytes = size.as_bytes();
        let end = truncated_end(bytes, dot, sz_decimals as usize);
        if end > dot + 1 {
            return Ok(size[..end].to_owned());
        }
        if dot == 1 && bytes[0] == b'0' {
            return Err(HyperliquidError::format(
                "Size is too small and was truncated to 0",
            ));
        }
        return Ok(size[..dot].to_owned());
    }

    let mut result = to_decimal(size, "size")?;
    result.to_decimal_places(sz_decimals as i64);

    if result.digits.is_empty() {
        return Err(HyperliquidError::format(
            "Size is too small and was truncated to 0",
        ));
    }

    result.try_to_fixed()
}

/// Convenience wrapper for [`format_size`] accepting an `f64`.
pub fn format_size_f64(size: f64, sz_decimals: u32) -> Result<String> {
    if !size.is_finite() {
        return Err(HyperliquidError::format(format!(
            "Invalid size: {} is not finite",
            non_finite_label(size)
        )));
    }
    if size == 0.0 {
        return format_size("0", sz_decimals);
    }
    let s = size.to_string();
    format_size(&s, sz_decimals)
}

/// Formats a non-zero signed 8-decimal scaled integer (`abs <= 1e15`) directly into a stack
/// ASCII buffer, stripping trailing fractional zeros and any bare decimal point.
#[inline]
fn format_scaled_8(ri: i64) -> String {
    let neg = ri < 0;
    let abs = ri.unsigned_abs();
    let whole = abs / 100_000_000;
    let mut frac = (abs % 100_000_000) as u32;

    // Max output: '-' (1) + 8 integer digits + '.' (1) + 8 fractional digits = 18 bytes.
    let mut buf = [0u8; 24];
    let mut pos = 0usize;

    if neg {
        buf[pos] = b'-';
        pos += 1;
    }

    // Write integer digits in reverse into a small stack scratch, then copy forward.
    if whole == 0 {
        buf[pos] = b'0';
        pos += 1;
    } else {
        let mut tmp = [0u8; 16];
        let mut t = 0usize;
        let mut w = whole;
        while w > 0 {
            tmp[t] = b'0' + (w % 10) as u8;
            w /= 10;
            t += 1;
        }
        while t > 0 {
            t -= 1;
            buf[pos] = tmp[t];
            pos += 1;
        }
    }

    if frac != 0 {
        buf[pos] = b'.';
        pos += 1;
        let mut frac_buf = [b'0'; 8];
        let mut end = 8usize;
        for idx in (0..8).rev() {
            let d = (frac % 10) as u8;
            frac /= 10;
            frac_buf[idx] = b'0' + d;
        }
        while end > 0 && frac_buf[end - 1] == b'0' {
            end -= 1;
        }
        buf[pos..pos + end].copy_from_slice(&frac_buf[..end]);
        pos += end;
    }

    // SAFETY: `buf[..pos]` contains exclusively ASCII '-', '.', and '0'..='9'.
    std::str::from_utf8(&buf[..pos])
        .expect("ASCII digits")
        .to_owned()
}

/// Convert a float to its wire string, byte-for-byte mirroring `@bloxwap/hyperliquid`'s
/// `floatToWire` and the Python SDK's `float_to_wire`:
/// - Rejects non-finite values with `HyperliquidError::Format`
/// - Rounds to 8 decimal places, half-even (matching Python's `f"{x:.8f}"`)
/// - Rejects if `|parsed - x| >= 1e-12` (`"floatToWire causes rounding"`)
/// - Normalizes under CPython's default 28-digit decimal context (half-even to 28 sig figs)
/// - Strips trailing zeros and bare decimal point; collapses `-0.0` / negative underflow to `"0"`
/// - Never emits scientific notation.
pub fn float_to_wire(x: f64) -> Result<String> {
    if !x.is_finite() {
        return Err(HyperliquidError::format(format!(
            "floatToWire: {} is not finite",
            non_finite_label(x)
        )));
    }

    // Fast path 1: safe integers (|x| <= 2^53 - 1 < 1e16) are exact with zero fraction and <= 16 sig figs.
    let ax = x.abs();
    if ax <= MAX_SAFE_INTEGER && x.fract() == 0.0 {
        if x == 0.0 {
            return Ok("0".to_owned());
        }
        return Ok((x as i64).to_string());
    }

    // Fast path 2 (Clinger integer-scaled path): for |x| < 1e7, 1e8 is exact in f64 and
    // |x * 1e8| < 1e15 < 2^50 (so 0.5 ULP <= 0.0625). When |scaled - round(scaled)| < 0.25,
    // |exact(x * 10^8) - r| < 0.3125 < 0.5, proving `r` is the unique exact 8-decimal rounding
    // with zero tie ambiguity. By Clinger's theorem (both `r` and `1e8` are exact in f64),
    // `r / 1e8` is bit-for-bit identical to `wire.parse::<f64>()`, avoiding both dtoa and strtod.
    if ax < 1e7 {
        const SCALE_F64: f64 = 1e8;
        let scaled = x * SCALE_F64;
        let r = scaled.round();
        if (scaled - r).abs() < 0.25 {
            if ((r / SCALE_F64) - x).abs() >= 1e-12 {
                return Err(HyperliquidError::format(format!(
                    "floatToWire causes rounding: {x}"
                )));
            }
            if r == 0.0 {
                return Ok("0".to_owned());
            }
            return Ok(format_scaled_8(r as i64));
        }
    }

    // Fast path 3: for |x| < 1e21, exact-mode fixed-point formatting to 9 decimals detects every
    // potential 8-decimal tie (digit 9 == '5') with zero false negatives. Non-ties resolve in a
    // single slice/carry pass without big-integer expansion and stay within 28 significant digits.
    if ax < 1e21 {
        let round9 = format!("{x:.9}");
        let bytes = round9.as_bytes();
        let len = bytes.len();
        let last_digit = bytes[len - 1];
        if last_digit != b'5' {
            let wire = if last_digit < b'5' {
                // Digit 9 of 0-4: truncate and strip trailing zeros + bare decimal point.
                let mut end = len - 1;
                while bytes[end - 1] == b'0' {
                    end -= 1;
                }
                if bytes[end - 1] == b'.' {
                    end -= 1;
                }
                let sliced = &round9[..end];
                if sliced == "-0" {
                    "0".to_owned()
                } else {
                    sliced.to_owned()
                }
            } else {
                // Digit 9 of 6-9: round digit 8 up, carrying left through any run of 9s
                // (hopping the decimal point).
                let mut i: isize = (len - 2) as isize;
                while i >= 0 && bytes[i as usize] == b'9' {
                    if i > 0 && bytes[(i - 1) as usize] == b'.' {
                        i -= 2;
                    } else {
                        i -= 1;
                    }
                }
                let dot: isize = (len - 10) as isize; // index of '.' in a 9-decimal render
                if i > dot {
                    // Carry stopped inside the fraction: incremented digit is '1'..'9'.
                    let idx = i as usize;
                    let mut out = String::with_capacity(idx + 1);
                    out.push_str(&round9[..idx]);
                    out.push((bytes[idx] + 1) as char);
                    out
                } else {
                    // Carry crossed the decimal point: result is an integer with `dot - i - 1` trailing zeros.
                    let int_zeros = (dot - i - 1) as usize;
                    if i >= 0 && bytes[i as usize] != b'-' {
                        let idx = i as usize;
                        let mut out = String::with_capacity(idx + 1 + int_zeros);
                        out.push_str(&round9[..idx]);
                        out.push((bytes[idx] + 1) as char);
                        for _ in 0..int_zeros {
                            out.push('0');
                        }
                        out
                    } else {
                        let prefix_len = (i + 1) as usize;
                        let mut out = String::with_capacity(prefix_len + 1 + int_zeros);
                        out.push_str(&round9[..prefix_len]);
                        out.push('1');
                        for _ in 0..int_zeros {
                            out.push('0');
                        }
                        out
                    }
                }
            };

            let parsed: f64 = wire.parse().unwrap_or(f64::NAN);
            if (parsed - x).abs() >= 1e-12 {
                return Err(HyperliquidError::format(format!(
                    "floatToWire causes rounding: {x}"
                )));
            }
            return Ok(wire);
        }
    }

    float_to_wire_exact(x)
}

/// Exact IEEE-754 bit-decomposition path for [`float_to_wire`], used for `|x| >= 1e21` and
/// potential 8-decimal ties (and directly testable for subnormals).
pub fn float_to_wire_exact(x: f64) -> Result<String> {
    if !x.is_finite() {
        return Err(HyperliquidError::format(format!(
            "floatToWire: {} is not finite",
            non_finite_label(x)
        )));
    }
    let mut rounded = exact_decimal_parts(x);
    rounded.to_decimal_places_half_even(8);
    let wire = rounded.try_to_fixed()?;

    let parsed: f64 = wire.parse().unwrap_or(f64::NAN);
    if (parsed - x).abs() >= 1e-12 {
        return Err(HyperliquidError::format(format!(
            "floatToWire causes rounding: {x}"
        )));
    }

    rounded.to_significant_digits_half_even(28);
    rounded.try_to_fixed()
}
