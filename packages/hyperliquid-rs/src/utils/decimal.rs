//! Exact base-10 decimal machinery shared by the price/size formatters (`format.rs`) and the
//! `SymbolConverter` tick helpers (`symbol_converter.rs`): parsing into a normalized
//! `sign × 0.digits × 10^exp` form, toward-zero truncation and half-even rounding, and rendering —
//! all pure string manipulation, no floats and no arbitrary-precision library.

use crate::errors::{HyperliquidError, Result};
use std::borrow::Cow;

/// Default decimal.js upper exponent bound (`maxE`).
pub const MAX_EXP: i64 = 9_000_000_000_000_000;
/// Default decimal.js lower exponent bound (`minE`).
pub const MIN_EXP: i64 = -9_000_000_000_000_000;
/// Maximum fixed-point exponent magnitude allowed when expanding to plain decimal notation,
/// preventing unbounded string allocation / OOM from tiny scientific-notation inputs.
pub const MAX_FIXED_EXPONENT: i64 = 1_000;

/// Exponent saturation ceiling when parsing scientific notation (well beyond `MAX_EXP` and any
/// string length representable in memory).
const EXP_SAT_LIMIT: i128 = 1_000_000_000_000_000_000;

/// A finite decimal as `sign × 0.digits × 10^exp`, the same normalized form `decimal.js`
/// uses internally: `digits` carries no leading or trailing zeros, and empty means zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecimalParts {
    /// Sign of the value (`1` or `-1`); irrelevant when `digits` is empty.
    pub sign: i8,
    /// Significant ASCII digits with leading and trailing zeros stripped; empty for zero.
    pub digits: String,
    /// Base-10 exponent of the first significant digit: `value = sign × 0.digits × 10^exp`.
    pub exp: i64,
}

/// Remove trailing `'0'` bytes from a normalized digit string slice.
#[inline]
pub fn strip_trailing_zeros(digits: &str) -> &str {
    digits.trim_end_matches('0')
}

/// Remove trailing `'0'` bytes from a `String` in place.
#[inline]
pub(crate) fn strip_trailing_zeros_in_place(digits: &mut String) {
    let bytes = digits.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1] == b'0' {
        end -= 1;
    }
    if end != bytes.len() {
        digits.truncate(end);
    }
}

/// Strip underscore numeric separators that appear strictly between two ASCII digits,
/// matching JavaScript's `str.replace(/(\d)_(?=\d)/g, "$1")`.
fn strip_numeric_separators(s: &str) -> Cow<'_, str> {
    let bytes = s.as_bytes();
    if !bytes.contains(&b'_') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(bytes.len());
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'_'
            && i > 0
            && i + 1 < bytes.len()
            && bytes[i - 1].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
        {
            continue;
        }
        out.push(b as char);
    }
    Cow::Owned(out)
}

enum ScanResult {
    Valid(DecimalParts),
    Overflow,
    Invalid,
}

/// Scan a sign-stripped string as a plain decimal: `\d+(\.\d*)?` or `\.\d+`, with an
/// optional `[eE][+-]?\d+` exponent — the exact grammar `decimal.js` accepts for decimal input.
fn scan_decimal(s: &str, sign: i8) -> ScanResult {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    // Integer part.
    while i < len && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let int_end = i;

    // Fraction part.
    let mut dot: Option<usize> = None;
    let mut frac_digits = 0usize;
    if i < len && bytes[i] == b'.' {
        dot = Some(i);
        i += 1;
        let frac_start = i;
        while i < len && bytes[i].is_ascii_digit() {
            i += 1;
        }
        frac_digits = i - frac_start;
    }
    if int_end == 0 && frac_digits == 0 {
        return ScanResult::Invalid;
    }

    let mantissa_end = i;

    // Exponent part.
    let mut exponent: i128 = 0;
    if i < len && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        let mut exp_neg = false;
        if i < len && (bytes[i] == b'+' || bytes[i] == b'-') {
            exp_neg = bytes[i] == b'-';
            i += 1;
        }
        let digits_start = i;
        let mut mag: i128 = 0;
        while i < len && bytes[i].is_ascii_digit() {
            if mag < EXP_SAT_LIMIT {
                mag = mag * 10 + (bytes[i] - b'0') as i128;
                if mag > EXP_SAT_LIMIT {
                    mag = EXP_SAT_LIMIT;
                }
            }
            i += 1;
        }
        if i == digits_start {
            return ScanResult::Invalid; // "1e" / "1e+" / "1e-" are not valid
        }
        exponent = if exp_neg { -mag } else { mag };
    }
    if i != len {
        return ScanResult::Invalid; // trailing garbage
    }

    // Merge the mantissa into one digit string and normalize it.
    let point_pos = dot.unwrap_or(mantissa_end);
    let raw: Cow<'_, str> = match dot {
        None => Cow::Borrowed(&s[..mantissa_end]),
        Some(d) => {
            let mut merged = String::with_capacity(mantissa_end - 1);
            merged.push_str(&s[..d]);
            merged.push_str(&s[d + 1..mantissa_end]);
            Cow::Owned(merged)
        }
    };

    let raw_bytes = raw.as_bytes();
    let mut start = 0;
    let mut end = raw_bytes.len();
    while start < end && raw_bytes[start] == b'0' {
        start += 1;
    }
    while end > start && raw_bytes[end - 1] == b'0' {
        end -= 1;
    }
    if start == end {
        return ScanResult::Valid(DecimalParts {
            sign,
            digits: String::new(),
            exp: 0,
        });
    }

    let exp_i128 = (point_pos as i128) + exponent - (start as i128);
    if exp_i128 - 1 < MIN_EXP as i128 {
        return ScanResult::Valid(DecimalParts {
            sign,
            digits: String::new(),
            exp: 0,
        });
    }
    if exp_i128 - 1 > MAX_EXP as i128 {
        return ScanResult::Overflow;
    }

    let digits = if start == 0 && end == raw_bytes.len() {
        raw.into_owned()
    } else {
        raw[start..end].to_owned()
    };

    ScanResult::Valid(DecimalParts {
        sign,
        digits,
        exp: exp_i128 as i64,
    })
}

/// Parse a string into finite decimal parts.
///
/// Handles leading `+`/`-`, underscore numeric separators between digits, and scientific notation.
/// Rejects `NaN`, `Infinity`, exponent overflow (`> MAX_EXP`), and invalid strings with
/// `HyperliquidError::Format`.
pub fn to_decimal(value: &str, field: &str) -> Result<DecimalParts> {
    let mut sign: i8 = 1;
    let stripped = if let Some(rest) = value.strip_prefix('-') {
        sign = -1;
        rest
    } else if let Some(rest) = value.strip_prefix('+') {
        rest
    } else {
        value
    };

    let normalized = strip_numeric_separators(stripped);

    match scan_decimal(&normalized, sign) {
        ScanResult::Valid(parts) => Ok(parts),
        ScanResult::Overflow => Err(HyperliquidError::format(format!(
            "Invalid {field}: {value} is not finite"
        ))),
        ScanResult::Invalid => {
            if normalized == "Infinity" || normalized == "NaN" {
                Err(HyperliquidError::format(format!(
                    "Invalid {field}: {value} is not finite"
                )))
            } else {
                let quoted = serde_json::to_string(value).unwrap_or_else(|_| format!("{value:?}"));
                Err(HyperliquidError::format(format!(
                    "Invalid {field}: {quoted}"
                )))
            }
        }
    }
}

/// Convert a finite `f64` to its non-finite error label matching JS `String(number)`.
#[inline]
pub(crate) fn non_finite_label(value: f64) -> &'static str {
    if value.is_nan() {
        "NaN"
    } else if value.is_sign_negative() {
        "-Infinity"
    } else {
        "Infinity"
    }
}

impl DecimalParts {
    /// Construct a validated [`DecimalParts`], enforcing that `sign` is `1` or `-1` and
    /// `digits` contains only ASCII digits (`'0'..='9'`).
    pub fn new(sign: i8, digits: String, exp: i64) -> Result<Self> {
        if sign != 1 && sign != -1 {
            return Err(HyperliquidError::format(format!(
                "Invalid decimal sign: {sign}"
            )));
        }
        if !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(HyperliquidError::format(
                "Invalid decimal digits: expected ASCII digits only",
            ));
        }
        let mut out = Self { sign, digits, exp };
        strip_trailing_zeros_in_place(&mut out.digits);
        Ok(out)
    }

    /// Truncate toward zero to `dp` decimal places (`ROUND_DOWN`).
    pub fn to_decimal_places(&mut self, dp: i64) {
        let keep = self.exp.saturating_add(dp);
        if keep <= 0 {
            self.digits.clear();
        } else if (keep as u64) < (self.digits.len() as u64) {
            let mut end = keep as usize;
            while end > 0 && !self.digits.is_char_boundary(end) {
                end -= 1;
            }
            self.digits.truncate(end);
            strip_trailing_zeros_in_place(&mut self.digits);
        }
    }

    /// Round to `dp` decimal places, ties to even (`ROUND_HALF_EVEN`).
    pub fn to_decimal_places_half_even(&mut self, dp: i64) {
        let keep = self.exp.saturating_add(dp);
        if keep <= 0 {
            // Everything sits below the 10^-dp place; round up to one unit there only past half
            // a unit. An exact half ties to the implicit leading 0, which is even. `digits` is
            // normalized (no leading/trailing zeros), so lexicographic comparison against "5" is
            // the numeric comparison against half a unit.
            if keep == 0 && self.digits.as_str() > "5" {
                self.digits.clear();
                self.digits.push('1');
                self.exp = 1i64.saturating_sub(dp);
            } else {
                self.digits.clear();
            }
            return;
        }
        if (keep as u64) >= (self.digits.len() as u64) {
            return; // already an integer multiple of 10^-dp
        }

        let keep = keep as usize;
        self.round_prefix_half_even(keep);
    }

    /// Truncate toward zero to `sd` significant digits (`ROUND_DOWN`).
    pub fn to_significant_digits(&mut self, sd: usize) {
        if self.digits.len() > sd {
            let mut end = sd;
            while end > 0 && !self.digits.is_char_boundary(end) {
                end -= 1;
            }
            self.digits.truncate(end);
            strip_trailing_zeros_in_place(&mut self.digits);
        }
    }

    /// Round to `sd` significant digits, ties to even (`ROUND_HALF_EVEN`).
    ///
    /// Matches `decimal.js`'s `toSignificantDigits(sd, ROUND_HALF_EVEN)` and CPython's
    /// `Decimal.normalize()` under the default context (precision 28).
    pub fn to_significant_digits_half_even(&mut self, sd: usize) {
        if self.digits.len() <= sd {
            return;
        }
        if sd == 0 {
            if self.digits.as_str() > "5" {
                self.digits.clear();
                self.digits.push('1');
                self.exp = self.exp.saturating_add(1);
            } else {
                self.digits.clear();
            }
            return;
        }
        self.round_prefix_half_even(sd);
    }

    /// Shared half-even rounding helper for keeping the first `keep` (`1 <= keep < digits.len()`)
    /// significant digits.
    fn round_prefix_half_even(&mut self, keep: usize) {
        if !self.digits.is_char_boundary(keep) {
            return;
        }
        let rest = &self.digits[keep..];
        let prev_odd = (self.digits.as_bytes()[keep - 1] & 1) == 1;
        let round_up = rest > "5" || (rest == "5" && prev_odd);

        if round_up {
            // Increment kept digits: find rightmost non-'9' in digits[..keep].
            // Trailing '9's would become '0's and immediately be stripped, so truncating to `idx - 1`
            // and pushing `(target + 1) as char` (which becomes '1'..='9') leaves no trailing zeros
            // using 100% safe UTF-8 operations.
            let bytes = self.digits.as_bytes();
            let mut idx = keep;
            while idx > 0 && bytes[idx - 1] == b'9' {
                idx -= 1;
            }
            if idx == 0 {
                self.digits.clear();
                self.digits.push('1');
                self.exp = self.exp.saturating_add(1);
            } else {
                let target = bytes[idx - 1];
                if (b'0'..=b'8').contains(&target) {
                    // `target` is an ASCII byte so `idx - 1` is guaranteed to be a UTF-8 char boundary.
                    self.digits.truncate(idx - 1);
                    self.digits.push((target + 1) as char);
                } else if self.digits.is_char_boundary(idx) {
                    self.digits.truncate(idx);
                }
            }
        } else {
            self.digits.truncate(keep);
            strip_trailing_zeros_in_place(&mut self.digits);
        }
    }

    /// Whether the value has no fractional part (zero counts as an integer).
    #[inline]
    pub fn is_integer(&self) -> bool {
        self.digits.is_empty() || self.exp >= self.digits.len() as i64
    }

    /// Render in full decimal notation (no scientific notation), collapsing `-0` to `"0"`,
    /// rejecting exponents whose magnitude exceeds [`MAX_FIXED_EXPONENT`] with
    /// [`HyperliquidError::Format`].
    pub fn try_to_fixed(&self) -> Result<String> {
        if self.digits.is_empty() {
            return Ok("0".to_owned());
        }
        if self.exp > MAX_FIXED_EXPONENT || self.exp < -MAX_FIXED_EXPONENT {
            return Err(HyperliquidError::format(format!(
                "Decimal exponent {} exceeds maximum fixed-point bound (±{MAX_FIXED_EXPONENT})",
                self.exp
            )));
        }
        let has_minus = self.sign < 0;
        let sign_len = usize::from(has_minus);
        let dlen = self.digits.len();

        if self.exp <= 0 {
            let leading_zeros = (-self.exp) as usize;
            let mut out = String::with_capacity(sign_len + 2 + leading_zeros + dlen);
            if has_minus {
                out.push('-');
            }
            out.push_str("0.");
            for _ in 0..leading_zeros {
                out.push('0');
            }
            out.push_str(&self.digits);
            Ok(out)
        } else if (self.exp as usize) >= dlen {
            let trailing_zeros = (self.exp as usize) - dlen;
            let mut out = String::with_capacity(sign_len + dlen + trailing_zeros);
            if has_minus {
                out.push('-');
            }
            out.push_str(&self.digits);
            for _ in 0..trailing_zeros {
                out.push('0');
            }
            Ok(out)
        } else {
            let split = self.exp as usize;
            if !self.digits.is_char_boundary(split) {
                return Err(HyperliquidError::format(
                    "Invalid decimal digits: expected ASCII digits only",
                ));
            }
            let mut out = String::with_capacity(sign_len + dlen + 1);
            if has_minus {
                out.push('-');
            }
            out.push_str(&self.digits[..split]);
            out.push('.');
            out.push_str(&self.digits[split..]);
            Ok(out)
        }
    }

    /// Render in full decimal notation (no scientific notation), collapsing `-0` to `"0"`.
    ///
    /// # Panics
    /// Panics if `digits` is non-empty and `|exp| > MAX_FIXED_EXPONENT`; prefer
    /// [`Self::try_to_fixed`] for untrusted inputs.
    pub fn to_fixed(&self) -> String {
        self.try_to_fixed()
            .expect("DecimalParts::to_fixed exponent exceeds MAX_FIXED_EXPONENT")
    }
}
