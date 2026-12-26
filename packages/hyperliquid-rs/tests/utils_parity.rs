//! Comprehensive byte-for-byte parity tests for `hyperliquid::utils`, ported from
//! `packages/hyperliquid/tests/utils/` (`format.test.ts`, `symbolConverter.test.ts`,
//! `symbolConverterBulk.test.ts`, `symbolConverterReload.test.ts`, `symbolConverterTicks.test.ts`).

use async_trait::async_trait;
use hyperliquid::errors::{HyperliquidError, Result};
use hyperliquid::transport::base::{Endpoint, RequestTransport};
use hyperliquid::utils::decimal::{to_decimal, DecimalParts};
use hyperliquid::utils::format::{
    exact_decimal_parts, float_to_wire, float_to_wire_exact, format_price, format_price_f64,
    format_size, format_size_f64, MarketType,
};
use hyperliquid::utils::symbol_converter::{
    DexSelection, RoundPriceOptions, Side, SymbolConverter,
};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, watch, Notify};
use tokio_util::sync::CancellationToken;

// ============================================================
// Reference Helpers (Exact Path Oracles + Decimal Comparison)
// ============================================================

fn ref_format_price(price: &str, sz_decimals: u32, market: MarketType) -> Result<String> {
    let max_decimals = match market {
        MarketType::Perp => 6u32.saturating_sub(sz_decimals),
        MarketType::Spot => 8u32.saturating_sub(sz_decimals),
    };
    let mut result = to_decimal(price, "price")?;
    result.to_decimal_places(max_decimals as i64);
    if !result.is_integer() {
        result.to_significant_digits(5);
    }
    if result.digits.is_empty() {
        return Err(HyperliquidError::format(
            "Price is too small and was truncated to 0",
        ));
    }
    Ok(result.to_fixed())
}

fn ref_format_size(size: &str, sz_decimals: u32) -> Result<String> {
    let mut result = to_decimal(size, "size")?;
    result.to_decimal_places(sz_decimals as i64);
    if result.digits.is_empty() {
        return Err(HyperliquidError::format(
            "Size is too small and was truncated to 0",
        ));
    }
    Ok(result.to_fixed())
}

fn outcome_key(res: Result<String>) -> String {
    match res {
        Ok(s) => format!("ok:{s}"),
        Err(HyperliquidError::Format(msg)) => format!("FormatError:{msg}"),
        Err(other) => format!("OtherError:{other}"),
    }
}

fn assert_format_err<T: std::fmt::Debug>(res: Result<T>) -> String {
    match res {
        Err(HyperliquidError::Format(msg)) => msg,
        other => panic!("expected FormatError, got {other:?}"),
    }
}

/// Deterministic mulberry32 PRNG matching the TS test suite.
struct Mulberry32(u32);

impl Mulberry32 {
    fn new(seed: u32) -> Self {
        Self(seed)
    }

    fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let mut t = (self.0 ^ (self.0 >> 15)).wrapping_mul(1 | self.0);
        t = (t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t))) ^ t;
        ((t ^ (t >> 14)) as f64) / 4_294_967_296.0
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_f64() * (bound as f64)) as usize
    }
}

/// Exact comparison of two positive decimal strings without floating-point rounding.
fn cmp_pos_decimal(a: &str, b: &str) -> std::cmp::Ordering {
    let da = to_decimal(a, "price").unwrap();
    let db = to_decimal(b, "price").unwrap();
    assert!(da.sign > 0 && db.sign > 0);
    match (da.digits.is_empty(), db.digits.is_empty()) {
        (true, true) => std::cmp::Ordering::Equal,
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        (false, false) => da.exp.cmp(&db.exp).then_with(|| da.digits.cmp(&db.digits)),
    }
}

/// Exact `|a - b| <= tick` for positive decimal strings where `tick = 10^k`.
fn abs_diff_lte_tick(a: &str, b: &str, tick: &str) -> bool {
    let da = to_decimal(a, "price").unwrap();
    let db = to_decimal(b, "price").unwrap();
    let dt = to_decimal(tick, "price").unwrap();
    // Scale all three to integer units of `10^min_place`.
    let place = |d: &DecimalParts| d.exp - d.digits.len() as i64;
    let min_p = place(&da).min(place(&db)).min(place(&dt));
    let to_i128 = |d: &DecimalParts| -> i128 {
        if d.digits.is_empty() {
            return 0;
        }
        let mut v: i128 = d.digits.parse().unwrap();
        let shift = (place(d) - min_p) as u32;
        v *= 10i128.pow(shift);
        v
    };
    (to_i128(&da) - to_i128(&db)).abs() <= to_i128(&dt)
}

/// Exact divisibility check: whether `price` is an integer multiple of `tick = 10^k`.
fn is_multiple_of_power_of_ten_tick(price: &str, tick: &str) -> bool {
    let dp = to_decimal(price, "price").unwrap();
    let dt = to_decimal(tick, "price").unwrap();
    assert_eq!(dt.digits, "1");
    let tick_exp = dt.exp - 1;
    let lowest_digit_place = dp.exp - dp.digits.len() as i64;
    lowest_digit_place >= tick_exp
}

// ============================================================
// formatPrice & formatSize Tests
// ============================================================

const REFERENCE_PERPS: &[(&str, u32, &str, &str)] = &[
    ("PURR", 0, "0.0001", "1"),
    ("DYDX", 1, "0.00001", "0.1"),
    ("SOL", 2, "0.01", "0.01"),
    ("BNB", 3, "0.1", "0.001"),
    ("ETH", 4, "0.1", "0.0001"),
    ("BTC", 5, "1", "0.00001"),
];

const REFERENCE_SPOTS: &[(&str, u32, &str, &str)] = &[
    ("PURR/USDC", 0, "0.0001", "1"),
    ("HYPE/USDC", 2, "0.001", "0.01"),
    ("UETH/USDC", 4, "0.1", "0.0001"),
];

#[test]
fn format_price_rules_and_reference_values() {
    // Integer bypasses 5-sig-fig limit
    assert_eq!(format_price("1234567", 0, MarketType::Perp).unwrap(), "1234567");

    // Truncates to 5 sig figs
    assert_eq!(format_price("12345.6", 0, MarketType::Perp).unwrap(), "12345");
    assert_eq!(
        format_price("0.00123456", 0, MarketType::Perp).unwrap(),
        "0.001234"
    );

    // Perp: 6 - szDecimals
    assert_eq!(
        format_price("0.1234567", 0, MarketType::Perp).unwrap(),
        "0.12345"
    );
    assert_eq!(
        format_price("123.456", 5, MarketType::Perp).unwrap(),
        "123.4"
    );

    // Spot: 8 - szDecimals
    assert_eq!(
        format_price("0.000123456", 0, MarketType::Spot).unwrap(),
        "0.00012345"
    );
    assert_eq!(
        format_price("0.0001234", 3, MarketType::Spot).unwrap(),
        "0.00012"
    );

    // Normalization
    assert_eq!(format_price("1.1000", 0, MarketType::Perp).unwrap(), "1.1");
    assert_eq!(
        format_price("00.123", 0, MarketType::Perp).unwrap(),
        "0.123"
    );

    // Edge cases
    let err = assert_format_err(format_price("0.0000001", 0, MarketType::Perp));
    assert_eq!(err, "Price is too small and was truncated to 0");
    assert_eq!(
        format_price("-123.456", 0, MarketType::Perp).unwrap(),
        "-123.45"
    );

    // Invalid inputs
    for bad in ["abc", ".", "-.", "", "0x10", "0b101", "0o17", "0x1.8p1"] {
        assert_format_err(format_price(bad, 0, MarketType::Perp));
    }

    // Reference validation
    for &(_asset, sz_decimals, min_price, _) in REFERENCE_PERPS {
        assert_eq!(
            format_price(min_price, sz_decimals, MarketType::Perp).unwrap(),
            min_price
        );
    }
    for &(_asset, sz_decimals, min_price, _) in REFERENCE_SPOTS {
        assert_eq!(
            format_price(min_price, sz_decimals, MarketType::Spot).unwrap(),
            min_price
        );
    }
}

#[test]
fn format_size_rules_and_reference_values() {
    assert_eq!(format_size("123.456789", 2).unwrap(), "123.45");
    assert_eq!(format_size("1.0000", 4).unwrap(), "1");
    assert_eq!(format_size("00.123", 3).unwrap(), "0.123");

    let err = assert_format_err(format_size("0.0000001", 0));
    assert_eq!(err, "Size is too small and was truncated to 0");
    assert_eq!(format_size("-10.5", 1).unwrap(), "-10.5");

    for bad in ["invalid", ".", "-.", "", "0x10", "0b101", "0o17", "0x1.8p1"] {
        assert_format_err(format_size(bad, 0));
    }

    for &(_asset, sz_decimals, _, min_size) in REFERENCE_PERPS {
        assert_eq!(format_size(min_size, sz_decimals).unwrap(), min_size);
    }
    for &(_asset, sz_decimals, _, min_size) in REFERENCE_SPOTS {
        assert_eq!(format_size(min_size, sz_decimals).unwrap(), min_size);
    }
}

#[test]
fn adversarial_decimal_inputs_and_fast_path_parity() {
    let huge = format!("{}.{}", "9".repeat(40), "9".repeat(40));
    let adversarial: Vec<&str> = vec![
        // zeros and near-zeros
        "0",
        "-0",
        "0.0",
        "0e5",
        // scientific notation and extreme exponents
        "1e-7",
        "1E+7",
        "123.e5",
        "1e21",
        "1e+21",
        "1e-21",
        "1e9000000000000001",  // overflows MAX_EXP -> not finite
        "1e-9000000000000001", // underflows MIN_EXP -> zero
        // normalization
        "1.2300",
        "00.123",
        ".5",
        "5.",
        "+1.5",
        "-.5",
        // tiny and huge magnitudes, very long digit strings
        "0.000000001",
        "0.00000000000000000001",
        &huge,
        "999999999999999999999999.999999",
        // numeric separators
        "1_000.5",
        "1_0",
        "1__0",
        "_1",
        "1_",
        // non-finite
        "Infinity",
        "-Infinity",
        "NaN",
        "-NaN",
        // unparsable
        "abc",
        "",
        ".",
        "-.",
        "1e",
        "1e+",
        "1.2.3",
        "--1",
        " 1",
        "1 ",
        "1x",
        "infinity",
    ];

    for value in adversarial {
        for sz in 0..=8 {
            for market in [MarketType::Perp, MarketType::Spot] {
                assert_eq!(
                    outcome_key(format_price(value, sz, market)),
                    outcome_key(ref_format_price(value, sz, market)),
                    "format_price({value:?}, {sz}, {market:?})"
                );
            }
            assert_eq!(
                outcome_key(format_size(value, sz)),
                outcome_key(ref_format_size(value, sz)),
                "format_size({value:?}, {sz})"
            );
        }
    }

    // Specific expected error messages for extreme exponents and non-finite strings
    assert_eq!(
        assert_format_err(format_price("1e9000000000000001", 0, MarketType::Perp)),
        "Invalid price: 1e9000000000000001 is not finite"
    );
    assert_eq!(
        assert_format_err(format_price("1e-9000000000000001", 0, MarketType::Perp)),
        "Price is too small and was truncated to 0"
    );
    assert_eq!(
        assert_format_err(format_price("Infinity", 0, MarketType::Perp)),
        "Invalid price: Infinity is not finite"
    );
    assert_eq!(
        assert_format_err(format_price("infinity", 0, MarketType::Perp)),
        "Invalid price: \"infinity\""
    );
    assert_eq!(
        format_price("1_000.5", 0, MarketType::Perp).unwrap(),
        "1000.5"
    );
    assert_eq!(format_size("1_000.5", 1).unwrap(), "1000.5");

    // f64 convenience wrappers
    assert_eq!(
        format_price_f64(0.1, 0, MarketType::Perp).unwrap(),
        "0.1"
    );
    assert_eq!(
        format_price_f64(-123.456, 0, MarketType::Perp).unwrap(),
        "-123.45"
    );
    assert_eq!(
        format_price_f64(123_456_789.0, 0, MarketType::Perp).unwrap(),
        "123456789"
    );
    assert_format_err(format_price_f64(0.0, 0, MarketType::Perp));
    assert_format_err(format_price_f64(-0.0, 0, MarketType::Perp));
    assert_format_err(format_price_f64(5e-324, 0, MarketType::Perp));
    assert_eq!(
        assert_format_err(format_price_f64(f64::INFINITY, 0, MarketType::Perp)),
        "Invalid price: Infinity is not finite"
    );
    assert_eq!(
        assert_format_err(format_price_f64(f64::NEG_INFINITY, 0, MarketType::Perp)),
        "Invalid price: -Infinity is not finite"
    );
    assert_eq!(
        assert_format_err(format_price_f64(f64::NAN, 0, MarketType::Perp)),
        "Invalid price: NaN is not finite"
    );
    assert_eq!(format_size_f64(1.23456789, 5).unwrap(), "1.23456");
    assert_eq!(
        assert_format_err(format_size_f64(f64::INFINITY, 2)),
        "Invalid size: Infinity is not finite"
    );
}

#[test]
fn plain_decimal_fast_path_fuzzed_parity() {
    let mut rng = Mulberry32::new(0x5eed);
    let specials = [
        "", ".", "0.", ".5", "-1.5", "+2", "1e3", "1_000.5", "007", "00.1", "abc", "1.2.3",
    ];

    let random_digits = |rng: &mut Mulberry32, max: usize| -> String {
        let len = rng.next_usize(max + 1);
        let mut s = String::with_capacity(len);
        for _ in 0..len {
            if rng.next_f64() < 0.35 {
                s.push('0');
            } else {
                s.push((b'0' + rng.next_usize(10) as u8) as char);
            }
        }
        s
    };

    for _ in 0..15_000 {
        let input = if rng.next_f64() < 0.04 {
            specials[rng.next_usize(specials.len())].to_owned()
        } else {
            let int_part = if rng.next_f64() < 0.3 {
                "0".to_owned()
            } else {
                let first = (b'1' + rng.next_usize(9) as u8) as char;
                format!("{first}{}", random_digits(&mut rng, 9))
            };
            let frac = if rng.next_f64() < 0.25 {
                String::new()
            } else {
                let d = random_digits(&mut rng, 12);
                if d.is_empty() {
                    ".0".to_owned()
                } else {
                    format!(".{d}")
                }
            };
            format!("{int_part}{frac}")
        };

        let sz_decimals = rng.next_usize(11) as u32;
        for market in [MarketType::Perp, MarketType::Spot] {
            assert_eq!(
                outcome_key(format_price(&input, sz_decimals, market)),
                outcome_key(ref_format_price(&input, sz_decimals, market)),
                "format_price({input:?}, {sz_decimals}, {market:?})"
            );
        }
        assert_eq!(
            outcome_key(format_size(&input, sz_decimals)),
            outcome_key(ref_format_size(&input, sz_decimals)),
            "format_size({input:?}, {sz_decimals})"
        );
    }

    // Explicit significant-figure boundary cases from format.test.ts
    let cases = [
        ("12345.6789", 0, MarketType::Perp, "12345"),
        ("123456.7", 0, MarketType::Perp, "123450"),
        ("1234567.891", 1, MarketType::Perp, "1234500"),
        ("1234.05", 0, MarketType::Perp, "1234"),
        ("1.00001", 0, MarketType::Perp, "1"),
        ("0.000123456", 0, MarketType::Spot, "0.00012345"),
        ("0.00000001", 0, MarketType::Spot, "0.00000001"),
        ("0.1000", 2, MarketType::Perp, "0.1"),
        ("99999.99999", 0, MarketType::Perp, "99999"),
    ];
    for (price, sz, market, expected) in cases {
        let actual = format_price(price, sz, market).unwrap();
        assert_eq!(actual, expected, "{price} {sz} {market:?}");
        assert_eq!(actual, ref_format_price(price, sz, market).unwrap());
    }
    assert_format_err(format_price("0.000000001", 0, MarketType::Spot));
    assert_format_err(format_price("0", 0, MarketType::Perp));
    assert_format_err(format_price("0.0", 3, MarketType::Spot));
}

// ============================================================
// Half-Even Internals Tests
// ============================================================

#[test]
fn half_even_rounding_internals() {
    let parts = |digits: &str, exp: i64| DecimalParts {
        sign: 1,
        digits: digits.to_owned(),
        exp,
    };

    // 0.6 at 0 dp -> 1
    let mut a = parts("6", 0);
    a.to_decimal_places_half_even(0);
    assert_eq!(a, parts("1", 1));

    // 0.5 at 0 dp -> 0 (ties to implicit leading even 0)
    let mut b = parts("5", 0);
    b.to_decimal_places_half_even(0);
    assert_eq!(b, parts("", 0));

    // 0.009 at 1 dp -> 0
    let mut c = parts("9", -2);
    c.to_decimal_places_half_even(1);
    assert_eq!(c, parts("", -2));

    // 0.99 at 1 dp -> 1 (carry reaches front)
    let mut d = parts("99", 0);
    d.to_decimal_places_half_even(1);
    assert_eq!(d, parts("1", 1));

    // 9.99 to 2 sig figs -> 10
    let mut e = parts("999", 1);
    e.to_significant_digits_half_even(2);
    assert_eq!(e, parts("1", 2));

    // 5e-9 exceeds half a unit at 8th decimal -> rounds to 1e-8 -> trips 1e-12 guard
    assert_format_err(float_to_wire(0.000000005));
}

// ============================================================
// float_to_wire Tests (Python SDK & CPython Byte Parity)
// ============================================================

#[test]
fn float_to_wire_documented_fixtures_and_guards() {
    assert_eq!(float_to_wire(1e-8).unwrap(), "0.00000001");
    assert_eq!(float_to_wire(1e20).unwrap(), "100000000000000000000");
    assert_eq!(float_to_wire(1.2300000000000002).unwrap(), "1.23");
    assert_eq!(float_to_wire(0.30000000000000004).unwrap(), "0.3");
    assert_eq!(float_to_wire(-0.0).unwrap(), "0");
    assert_eq!(float_to_wire(2.5).unwrap(), "2.5");
    assert_eq!(float_to_wire(0.0).unwrap(), "0");
    assert_eq!(float_to_wire(100.0).unwrap(), "100");
    assert_eq!(float_to_wire(1e21).unwrap(), "1000000000000000000000");
    assert_eq!(float_to_wire(1.2e-7).unwrap(), "0.00000012");

    // Precision-loss guard
    assert_format_err(float_to_wire(0.000012345678));
    assert_format_err(float_to_wire(-0.000012345678));
    assert_format_err(float_to_wire(0.001953125));
    assert_eq!(float_to_wire(0.0000123499999).unwrap(), "0.00001235");

    // Negatives and -0 collapse
    assert_eq!(float_to_wire(-2.5).unwrap(), "-2.5");
    assert_eq!(float_to_wire(-0.00001235).unwrap(), "-0.00001235");
    assert_eq!(float_to_wire(-1e-13).unwrap(), "0");
    assert_eq!(float_to_wire(-5e-324).unwrap(), "0");
    assert_eq!(float_to_wire(-1e-310).unwrap(), "0");

    // Non-finite
    assert_eq!(
        assert_format_err(float_to_wire(f64::NAN)),
        "floatToWire: NaN is not finite"
    );
    assert_eq!(
        assert_format_err(float_to_wire(f64::INFINITY)),
        "floatToWire: Infinity is not finite"
    );
    assert_eq!(
        assert_format_err(float_to_wire(f64::NEG_INFINITY)),
        "floatToWire: -Infinity is not finite"
    );
}

#[test]
fn float_to_wire_exact_binary_ties_boundaries_and_context28() {
    // Integers at and above 2^53 render the exact stored binary value
    assert_eq!(float_to_wire(1e18 + 128.0).unwrap(), "1000000000000000128");
    assert_eq!(float_to_wire(1e18 + 256.0).unwrap(), "1000000000000000256");
    assert_eq!(float_to_wire((1u64 << 53) as f64).unwrap(), "9007199254740992");
    assert_eq!(
        float_to_wire(9.007199254740993e15).unwrap(),
        "9007199254740992"
    );
    assert_eq!(
        float_to_wire(((1u64 << 53) + 2) as f64).unwrap(),
        "9007199254740994"
    );
    assert_eq!(float_to_wire(1e20).unwrap(), "100000000000000000000");

    // Fractional tails & subnormals
    assert_eq!(float_to_wire(0.1).unwrap(), "0.1");
    assert_eq!(float_to_wire(0.30000000000000004).unwrap(), "0.3");
    assert_eq!(float_to_wire(5e-324).unwrap(), "0");
    assert_eq!(float_to_wire(1e-310).unwrap(), "0");
    assert_eq!(float_to_wire(1e15 + 0.5).unwrap(), "1000000000000000.5");

    // Exercise exact path directly on subnormals
    assert_eq!(float_to_wire_exact(5e-324).unwrap(), "0");
    assert_eq!(float_to_wire_exact(1e-310).unwrap(), "0");
    assert_eq!(float_to_wire_exact(-5e-324).unwrap(), "0");
    let min_sub = exact_decimal_parts(f64::from_bits(1));
    assert_eq!(min_sub.exp, -323);
    assert!(min_sub.digits.starts_with("494065645841246544"));

    // 8-decimal ties round half-even even when the 1e-12 guard passes
    assert_eq!(
        float_to_wire(-233095212199.9004).unwrap(),
        "-233095212199.90039062"
    );
    assert_eq!(
        float_to_wire(233095212199.9004).unwrap(),
        "233095212199.90039062"
    );

    // False-positive predicate hits (9th decimal == '5' without exact tie)
    assert_eq!(
        float_to_wire(-165447253.98998708).unwrap(),
        "-165447253.98998708"
    );
    assert_eq!(
        float_to_wire(-181072224.81630743).unwrap(),
        "-181072224.81630743"
    );
    assert_eq!(
        float_to_wire(-195078029.20415998).unwrap(),
        "-195078029.20415998"
    );

    // Exact binary ties m/512 trip the guard
    assert_format_err(float_to_wire(0.001953125));
    assert_format_err(float_to_wire(0.005859375));
    assert_format_err(float_to_wire(-0.005859375));
    assert_format_err(float_to_wire(7.998046875));

    // |x| >= 1e21 takes the exact path
    assert_eq!(float_to_wire(1e21).unwrap(), "1000000000000000000000");
    assert_eq!(float_to_wire(-1e21).unwrap(), "-1000000000000000000000");
    assert_eq!(float_to_wire(1e25).unwrap(), "10000000000000000905969664");
    assert_eq!(float_to_wire(1.5e25).unwrap(), "15000000000000000285212672");

    // Context-28 normalize parity (CPython Decimal precision 28)
    assert_eq!(
        float_to_wire(1e29).unwrap(),
        "99999999999999991433150857220"
    );
    assert_eq!(
        float_to_wire(-1e29).unwrap(),
        "-99999999999999991433150857220"
    );
    assert_eq!(
        float_to_wire(1.2345678901234568e28).unwrap(),
        "12345678901234568227576610820"
    );
    assert_eq!(
        float_to_wire(1.5e29).unwrap(),
        "149999999999999995945819308000"
    );
    assert_eq!(
        float_to_wire(1e28).unwrap(),
        "9999999999999999583119736832"
    );
    assert_eq!(
        float_to_wire(1e300).unwrap(),
        format!("1000000000000000052504760255{}", "0".repeat(273))
    );
    assert_eq!(
        float_to_wire(1.2345678901234567e20).unwrap(),
        "123456789012345667584"
    );
    assert_eq!(
        float_to_wire(9.999999999999999e20).unwrap(),
        "999999999999999868928"
    );

    // Carry-crossing-decimal-point paths (both passing and failing the 1e-12 guard)
    for x in [
        0.999999999,
        -0.999999999,
        9.999999999,
        -9.999999999,
        19.999999999,
        -19.999999999,
        1.239999999,
        -1.239999999,
        0.000000009,
        -0.000000009,
        99.9999999999999,
        -99.9999999999999,
        9.9999999999999,
        -9.9999999999999,
        0.9999999999999,
        -0.9999999999999,
        1.2399999999999,
        -1.2399999999999,
    ] {
        assert_eq!(
            outcome_key(float_to_wire(x)),
            outcome_key(float_to_wire_exact(x)),
            "fast vs exact mismatch for {x}"
        );
    }

    // Differential fuzz: fast path vs exact IEEE-754 path across 2,000 random doubles
    let mut rng = Mulberry32::new(0x9e37_79b9);
    for _ in 0..2_000 {
        let sign = if rng.next_f64() < 0.5 { -1.0 } else { 1.0 };
        let exp10 = (rng.next_usize(44) as i32) - 18; // 1e-18 .. 1e25
        let mant = 1.0 + rng.next_f64() * 9.0;
        let x = sign * mant * 10f64.powi(exp10);
        if x.is_finite() {
            assert_eq!(
                outcome_key(float_to_wire(x)),
                outcome_key(float_to_wire_exact(x)),
                "fast vs exact mismatch for {x:?}"
            );
        }
    }
}

#[test]
fn float_to_wire_128_cpython_differential_sweep() {
    const SWEEP: &[(&str, Option<&str>)] = &[
        ("0.0000000001316593533614650503639329892958151173310010761952071334235370159149169921875", None),
        ("-0.0000000001875706985127180869019616233042582580103907474722291226498782634735107421875", None),
        ("0.0000000001483300162944942660297019853255754036347457969213792239315807819366455078125", None),
        ("-0.00000000010059152070898562492294405472330180197071403114250642829574644565582275390625", None),
        ("0.000000001899222202366218241200459710695501447386135396300232969224452972412109375", None),
        ("-0.00000000197475923388265096010436505592940126252443633347866125404834747314453125", None),
        ("0.0000000017271295674145222547930192080159646217385471800298546440899372100830078125", None),
        ("-0.000000001988219126826152282668559790929259378788884760069777257740497589111328125", None),
        ("0.000000016592701806221158539667696082790804279483154459740035235881805419921875", None),
        ("-0.0000000170840953104197972288943465322963444208426153636537492275238037109375", None),
        ("0.0000000110364782391116029992177418272113198494110974934301339089870452880859375", None),
        ("-0.000000019730325164273380886075819258020092039629389546462334692478179931640625", None),
        ("0.000000142879538680426765753813506641678454656130270450375974178314208984375", None),
        ("-0.00000012780657550320029849279398169448196398434447473846375942230224609375", None),
        ("0.000000104724792949855328499651524638835997649266573716886341571807861328125", None),
        ("-0.00000012651561719831077461168836358063050084865608369000256061553955078125", None),
        ("0.000001056532534305006220063109963203107355411702883429825305938720703125", None),
        ("-0.00000146139150066301226049410126595073933231105911545455455780029296875", None),
        ("0.00000105777910281904026653342076880193189936107955873012542724609375", None),
        ("-0.00000196056039608083641217627264563549971398970228619873523712158203125", None),
        ("0.000015188644377049060233222411986364619451705948449671268463134765625", None),
        ("-0.00001645369164180010665594899865737943400745280086994171142578125", None),
        ("0.00001475336959585547616231708534240141261761891655623912811279296875", None),
        ("-0.000010113823791034520888326535270618222739358316175639629364013671875", None),
        ("0.00017022853558883071557229771375574500780203379690647125244140625", None),
        ("-0.00011935845783445984242231163729996978872804902493953704833984375", None),
        ("0.00018172190138138831602861167358042848718469031155109405517578125", None),
        ("-0.0001313718232791870918312049365539451173390261828899383544921875", None),
        ("0.0019739720749203117609871238613550303853116929531097412109375", None),
        ("-0.001982095387764275240538580646898481063544750213623046875", None),
        ("0.00167452255776152024967229348106911857030354440212249755859375", None),
        ("-0.001514905428979545880252555178913098643533885478973388671875", None),
        ("0.0173963513481430707974251248515429324470460414886474609375", None),
        ("-0.019087583574000747954624301883086445741355419158935546875", None),
        ("0.0198929344280622914797884703830277430824935436248779296875", None),
        ("-0.012838006899692118445432953421914135105907917022705078125", None),
        ("0.11115689571015537062681488578164135105907917022705078125", None),
        ("-0.13342159683816134929656982421875", None),
        ("0.1703950445633381771681769123460981063544750213623046875", None),
        ("-0.1575676254695281552908880939867231063544750213623046875", None),
        ("1.10667339642532169818878173828125", None),
        ("-1.40129390056245028972625732421875", None),
        ("1.11863822699524462223052978515625", None),
        ("-1.482237559743225574493408203125", None),
        ("17.760085142217576503753662109375", None),
        ("-18.9742293325252830982208251953125", None),
        ("19.2114420165307819843292236328125", None),
        ("-19.933798103593289852142333984375", None),
        ("148.982488247565925121307373046875", None),
        ("-182.6577869243919849395751953125", None),
        ("161.91288712434470653533935546875", None),
        ("-136.715781618840992450714111328125", None),
        ("1080.04143764264881610870361328125", None),
        ("-1286.118702031672000885009765625", None),
        ("1756.57815090380609035491943359375", None),
        ("-1480.76864518225193023681640625", None),
        ("19381.5150647424161434173583984375", None),
        ("-14175.4400101490318775177001953125", None),
        ("10811.6526366211473941802978515625", None),
        ("-15915.3280965983867645263671875", None),
        ("141570.5894120037555694580078125", None),
        ("-162204.829417169094085693359375", None),
        ("157557.03556351363658905029296875", None),
        ("-172850.875556468963623046875", None),
        ("1215126.95099227130413055419921875", None),
        ("-1726125.34812651574611663818359375", None),
        ("1537121.1101301014423370361328125", None),
        ("-1697345.848195254802703857421875", None),
        ("13032433.204352855682373046875", None),
        ("-17191515.3670124709606170654296875", Some("-17191515.36701247")),
        ("17027356.72704875469207763671875", None),
        ("-19379197.2030885517597198486328125", Some("-19379197.20308855")),
        ("152197771.030478179454803466796875", Some("152197771.03047818")),
        ("-140660248.487256467342376708984375", Some("-140660248.48725647")),
        ("193393282.755278050899505615234375", Some("193393282.75527805")),
        ("-116344194.114208221435546875", Some("-116344194.11420822")),
        ("1666650386.294350147247314453125", Some("1666650386.29435015")),
        ("-1666986237.04724025726318359375", Some("-1666986237.04724026")),
        ("1493664172.9436814785003662109375", Some("1493664172.94368148")),
        ("-1700814306.968822956085205078125", Some("-1700814306.96882296")),
        ("15325444352.34740447998046875", Some("15325444352.34740448")),
        ("-12987663520.0344028472900390625", Some("-12987663520.03440285")),
        ("14493614423.55438995361328125", Some("14493614423.55438995")),
        ("-13709207698.70281219482421875", Some("-13709207698.70281219")),
        ("169850614760.071044921875", Some("169850614760.07104492")),
        ("-195095286611.46759033203125", Some("-195095286611.46759033")),
        ("124776545306.6676788330078125", Some("124776545306.66767883")),
        ("-134808652661.74078369140625", Some("-134808652661.74078369")),
        ("1217482692329.213134765625", Some("1217482692329.21313477")),
        ("-1578477586619.555908203125", Some("-1578477586619.5559082")),
        ("1594463046872.98828125", Some("1594463046872.98828125")),
        ("-1630479121813.550537109375", Some("-1630479121813.55053711")),
        ("12447608774527.908203125", Some("12447608774527.90820312")),
        ("-14025472423527.390625", Some("-14025472423527.390625")),
        ("14543159638997.16796875", Some("14543159638997.16796875")),
        ("-10316358190029.859375", Some("-10316358190029.859375")),
        ("100703949364833.53125", Some("100703949364833.53125")),
        ("-180813902895897.625", Some("-180813902895897.625")),
        ("159761231695301.84375", Some("159761231695301.84375")),
        ("-137189941783435.640625", Some("-137189941783435.640625")),
        ("1075424122158438", Some("1075424122158438")),
        ("-1368847407633438.75", Some("-1368847407633438.75")),
        ("1157866045134142", Some("1157866045134142")),
        ("-1729339734185487", Some("-1729339734185487")),
        ("11452880271244794", Some("11452880271244794")),
        ("-18218423156067728", Some("-18218423156067728")),
        ("11195076028816402", Some("11195076028816402")),
        ("-19979806391056628", Some("-19979806391056628")),
        ("178097132802940896", Some("178097132802940896")),
        ("-149774493020959200", Some("-149774493020959200")),
        ("180065482109785088", Some("180065482109785088")),
        ("-149754079175181696", Some("-149754079175181696")),
        ("1107190269744023680", Some("1107190269744023680")),
        ("-1148916763020679296", Some("-1148916763020679296")),
        ("1664623966207727872", Some("1664623966207727872")),
        ("-1346076814457774080", Some("-1346076814457774080")),
        ("16947866983246057472", Some("16947866983246057472")),
        ("-10671493050176651264", Some("-10671493050176651264")),
        ("19101282793562857472", Some("19101282793562857472")),
        ("-15957461332436649984", Some("-15957461332436649984")),
        ("158144057309255008256", Some("158144057309255008256")),
        ("-105812547984533012480", Some("-105812547984533012480")),
        ("177273143455386173440", Some("177273143455386173440")),
        ("-162670398387126632448", Some("-162670398387126632448")),
        ("1907962518977001291776", Some("1907962518977001291776")),
        ("-1047431282931938754560", Some("-1047431282931938754560")),
        ("1834879047470167359488", Some("1834879047470167359488")),
        ("-1745378419989720072192", Some("-1745378419989720072192")),
    ];

    for &(input, expected) in SWEEP {
        let x: f64 = input.parse().unwrap();
        match expected {
            None => {
                assert_format_err(float_to_wire(x));
                assert_format_err(float_to_wire_exact(x));
            }
            Some(exp) => {
                assert_eq!(float_to_wire(x).unwrap(), exp, "float_to_wire({input})");
                assert_eq!(
                    float_to_wire_exact(x).unwrap(),
                    exp,
                    "float_to_wire_exact({input})"
                );
            }
        }
    }
}

// ============================================================
// SymbolConverter Test Fixtures & Stub Transports
// ============================================================

fn meta_json(names: &[(&str, u32)]) -> Value {
    let universe: Vec<Value> = names
        .iter()
        .map(|(name, sz)| {
            json!({
                "name": name,
                "szDecimals": sz,
                "maxLeverage": 20,
                "marginTableId": 1
            })
        })
        .collect();
    json!({
        "universe": universe,
        "marginTables": [],
        "collateralToken": 0
    })
}

fn outcome_meta_fixture() -> Value {
    json!({
        "outcomes": [
            {
                "outcome": 220,
                "name": "Recurring",
                "description": "class:priceBinary|underlying:BTC|expiry:20260608-0600|targetPrice:61720|period:1d",
                "sideSpecs": [{ "name": "Yes" }, { "name": "No" }],
                "quoteToken": "USDC"
            },
            {
                "outcome": 222,
                "name": "Recurring Named Outcome",
                "description": "index:0",
                "sideSpecs": [{ "name": "Yes" }, { "name": "No" }],
                "quoteToken": "USDC"
            },
            {
                "outcome": 223,
                "name": "Recurring Named Outcome",
                "description": "index:1",
                "sideSpecs": [{ "name": "Yes" }, { "name": "No" }],
                "quoteToken": "USDC"
            },
            {
                "outcome": 224,
                "name": "Recurring Named Outcome",
                "description": "index:2",
                "sideSpecs": [{ "name": "Yes" }, { "name": "No" }],
                "quoteToken": "USDC"
            },
            {
                "outcome": 170,
                "name": "NBA Finals Game 3",
                "description": "metadata=category:sports|subCategory:basketball",
                "sideSpecs": [{ "name": "San Antonio" }, { "name": "New York" }],
                "quoteToken": "USDC"
            },
            {
                "outcome": 173,
                "name": "Argentina",
                "description": "",
                "sideSpecs": [{ "name": "Yes" }, { "name": "No" }],
                "quoteToken": "USDC"
            },
            {
                "outcome": 101,
                "name": "Below 4.3%",
                "description": "",
                "sideSpecs": [{ "name": "Yes" }, { "name": "No" }],
                "quoteToken": "USDC"
            },
            {
                "outcome": 100,
                "name": "Fallback",
                "description": "",
                "sideSpecs": [{ "name": "Yes" }, { "name": "No" }],
                "quoteToken": "USDC"
            },
            {
                "outcome": 171,
                "name": "Fallback",
                "description": "",
                "sideSpecs": [{ "name": "Yes" }, { "name": "No" }],
                "quoteToken": "USDC"
            },
            {
                "outcome": 221,
                "name": "Recurring Fallback",
                "description": "",
                "sideSpecs": [{ "name": "Yes" }, { "name": "No" }],
                "quoteToken": "USDC"
            }
        ],
        "questions": [
            {
                "question": 33,
                "name": "Recurring",
                "description": "class:priceBucket|underlying:BTC|expiry:20260608-0600|priceThresholds:60485,62954|period:1d",
                "fallbackOutcome": 221,
                "namedOutcomes": [222, 223, 224],
                "settledNamedOutcomes": []
            },
            {
                "question": 32,
                "name": "2026 World Cup Champion",
                "description": "",
                "fallbackOutcome": 171,
                "namedOutcomes": [173],
                "settledNamedOutcomes": []
            },
            {
                "question": 19,
                "name": "May CPI year-over-year",
                "description": "",
                "fallbackOutcome": 100,
                "namedOutcomes": [101],
                "settledNamedOutcomes": []
            }
        ]
    })
}

fn spot_meta_fixture() -> Value {
    json!({
        "tokens": [
            { "name": "USDC", "szDecimals": 8, "index": 0 },
            { "name": "PURR", "szDecimals": 0, "index": 1 },
            { "name": "HYPE", "szDecimals": 2, "index": 2 },
            { "name": "UETH", "szDecimals": 4, "index": 3 }
        ],
        "universe": [
            { "tokens": [1, 0], "name": "PURR/USDC", "index": 0, "isCanonical": true },
            { "tokens": [2, 0], "name": "@107", "index": 107, "isCanonical": false },
            { "tokens": [3, 0], "name": "@108", "index": 108, "isCanonical": false }
        ]
    })
}

fn tick_outcome_meta_fixture() -> Value {
    json!({
        "outcomes": [
            {
                "outcome": 10911,
                "name": "Recurring",
                "description": "class:priceBinary|underlying:BTC|expiry:20260727-0300|targetPrice:64570|period:1d",
                "sideSpecs": [{ "name": "Yes" }, { "name": "No" }],
                "quoteToken": "USDC"
            },
            {
                "outcome": 170,
                "name": "NBA Finals Game 3",
                "description": "metadata=category:sports",
                "sideSpecs": [{ "name": "San Antonio" }, { "name": "New York" }],
                "quoteToken": "USDC"
            }
        ],
        "questions": []
    })
}

// ============================================================
// SymbolConverter: Offline `from_raw_metadata` & Outcome Slugs
// ============================================================

#[test]
fn symbol_converter_from_raw_metadata_perps_spot_hip3_hip4() {
    let perp = meta_json(&[("BTC", 5), ("ETH", 4)]);
    let spot = spot_meta_fixture();
    let outcome = outcome_meta_fixture();
    let registry = json!([null, { "name": "test" }, { "name": "unit" }]);
    let all_metas = json!([
        perp.clone(),
        meta_json(&[("test:ABC", 0)]),
        meta_json(&[("unit:ES", 2), ("unit:NQ", 2)])
    ]);

    let conv = SymbolConverter::from_raw_metadata(
        &perp,
        &spot,
        Some(&outcome),
        Some((&all_metas, &registry)),
    )
    .unwrap();

    // Perps
    assert_eq!(conv.get_asset_id("BTC"), Some(0));
    assert_eq!(conv.get_sz_decimals("BTC"), Some(5));
    assert_eq!(conv.get_asset_id("ETH"), Some(1));
    assert_eq!(conv.get_sz_decimals("ETH"), Some(4));
    assert_eq!(conv.get_asset_id("NONEXISTENT"), None);
    assert_eq!(conv.get_sz_decimals("NONEXISTENT"), None);

    // Spot
    assert_eq!(conv.get_asset_id("PURR/USDC"), Some(10000));
    assert_eq!(conv.get_sz_decimals("PURR/USDC"), Some(0));
    assert_eq!(conv.get_spot_pair_id("PURR/USDC").as_deref(), Some("PURR/USDC"));
    assert_eq!(
        conv.get_symbol_by_spot_pair_id("PURR/USDC").as_deref(),
        Some("PURR/USDC")
    );
    assert_eq!(conv.get_asset_id("HYPE/USDC"), Some(10107));
    assert_eq!(conv.get_sz_decimals("HYPE/USDC"), Some(2));
    assert_eq!(conv.get_spot_pair_id("HYPE/USDC").as_deref(), Some("@107"));
    assert_eq!(
        conv.get_symbol_by_spot_pair_id("@107").as_deref(),
        Some("HYPE/USDC")
    );
    assert_eq!(conv.get_spot_pair_id("BTC"), None);
    assert_eq!(conv.get_symbol_by_spot_pair_id("@999999"), None);

    // HIP-3 builder dexs
    assert_eq!(conv.get_asset_id("test:ABC"), Some(110000));
    assert_eq!(conv.get_sz_decimals("test:ABC"), Some(0));
    assert_eq!(conv.get_asset_id("unit:ES"), Some(120000));
    assert_eq!(conv.get_asset_id("unit:NQ"), Some(120001));
    assert_eq!(conv.get_sz_decimals("unit:ES"), Some(2));

    // HIP-4 outcome markets: recurring binary
    assert_eq!(
        conv.get_asset_id("btc-above-61720-yes-jun-08-0600"),
        Some(100_002_200)
    );
    assert_eq!(
        conv.get_asset_id("btc-above-61720-no-jun-08-0600"),
        Some(100_002_201)
    );
    // recurring bucket
    assert_eq!(
        conv.get_asset_id("btc-price-range-jun-08-0600-below-60485-yes"),
        Some(100_002_220)
    );
    assert_eq!(
        conv.get_asset_id("btc-price-range-jun-08-0600-60485-to-62954-yes"),
        Some(100_002_230)
    );
    assert_eq!(
        conv.get_asset_id("btc-price-range-jun-08-0600-above-62954-yes"),
        Some(100_002_240)
    );
    // sports
    assert_eq!(
        conv.get_asset_id("nba-finals-game-3-san-antonio"),
        Some(100_001_700)
    );
    assert_eq!(
        conv.get_asset_id("nba-finals-game-3-new-york"),
        Some(100_001_701)
    );
    // categorical
    assert_eq!(
        conv.get_asset_id("2026-world-cup-champion-argentina-yes"),
        Some(100_001_730)
    );
    assert_eq!(
        conv.get_asset_id("2026-world-cup-champion-argentina-no"),
        Some(100_001_731)
    );
    assert_eq!(
        conv.get_asset_id("may-cpi-year-over-year-below-43-yes"),
        Some(100_001_010)
    );
    // fallback outcomes skipped
    assert_eq!(conv.get_asset_id("fallback"), None);
    assert_eq!(conv.get_asset_id("recurring-fallback"), None);
    // outcome szDecimals == 0
    assert_eq!(conv.get_sz_decimals("nba-finals-game-3-san-antonio"), Some(0));
    assert_eq!(
        conv.get_sz_decimals("2026-world-cup-champion-argentina-yes"),
        Some(0)
    );

    // Tolerates reversed (registry, all_metas) tuple order and rejects invalid bulk arrays
    let conv_rev = SymbolConverter::from_raw_metadata(
        &json!({ "universe": [] }),
        &spot,
        None,
        Some((&registry, &all_metas)),
    )
    .unwrap();
    assert_eq!(conv_rev.get_asset_id("BTC"), Some(0));
    assert_eq!(conv_rev.get_asset_id("test:ABC"), Some(110000));
    assert_eq!(conv_rev.get_asset_id("unit:NQ"), Some(120001));
    assert!(SymbolConverter::from_raw_metadata(
        &perp,
        &spot,
        None,
        Some((&json!([meta_json(&[("bad:X", 1)])]), &json!([null])))
    )
    .is_err());
}

#[tokio::test]
async fn from_raw_metadata_reload_without_transport_returns_error() {
    let conv = SymbolConverter::from_raw_metadata(
        &meta_json(&[("BTC", 5)]),
        &spot_meta_fixture(),
        None,
        None,
    )
    .unwrap();
    assert!(conv.reload().await.is_err());
}

#[tokio::test]
async fn selected_dex_starts_when_registry_resolves_and_publishes_atomically() {
    struct GatedSelectedState {
        gated: bool,
        registry_rx: Option<oneshot::Receiver<Value>>,
        registry_entered_tx: Option<oneshot::Sender<()>>,
        outcome_rx: Option<oneshot::Receiver<Value>>,
        selected_calls: Vec<String>,
        selected_notify: Arc<Notify>,
    }

    struct GatedSelectedTransport {
        state: Arc<Mutex<GatedSelectedState>>,
    }

    #[async_trait]
    impl RequestTransport for GatedSelectedTransport {
        fn is_testnet(&self) -> bool {
            false
        }

        async fn request(
            &self,
            _endpoint: Endpoint,
            payload: &Value,
            _cancel: Option<CancellationToken>,
        ) -> Result<Value> {
            let req_type = payload["type"].as_str().unwrap().to_owned();
            let dex = payload
                .get("dex")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);

            let (rx_opt, resp) = {
                let mut st = self.state.lock();
                if st.gated && req_type == "perpDexs" {
                    if let Some(entered) = st.registry_entered_tx.take() {
                        let _ = entered.send(());
                    }
                    (st.registry_rx.take(), None)
                } else if st.gated && req_type == "outcomeMeta" {
                    (st.outcome_rx.take(), None)
                } else if let ("meta", Some(dex_name)) = (req_type.as_str(), dex) {
                    st.selected_calls.push(dex_name);
                    st.selected_notify.notify_waiters();
                    let sym = if st.gated { "test:DEF" } else { "test:ABC" };
                    (None, Some(meta_json(&[(sym, 0)])))
                } else {
                    let v = match req_type.as_str() {
                        "meta" => meta_json(&[("BTC", 5)]),
                        "spotMeta" => spot_meta_fixture(),
                        "perpDexs" => json!([null, { "name": "test" }]),
                        "outcomeMeta" => json!({ "outcomes": [], "questions": [] }),
                        _ => Value::Null,
                    };
                    (None, Some(v))
                }
            };

            if let Some(rx) = rx_opt {
                return Ok(rx.await.unwrap());
            }
            Ok(resp.unwrap())
        }
    }

    let selected_notify = Arc::new(Notify::new());
    let state = Arc::new(Mutex::new(GatedSelectedState {
        gated: false,
        registry_rx: None,
        registry_entered_tx: None,
        outcome_rx: None,
        selected_calls: Vec::new(),
        selected_notify: Arc::clone(&selected_notify),
    }));
    let transport = Arc::new(GatedSelectedTransport {
        state: Arc::clone(&state),
    });

    let conv = Arc::new(
        SymbolConverter::create(
            transport,
            DexSelection::Named(vec!["test".to_owned(), "missing".to_owned()]),
        )
        .await
        .unwrap(),
    );
    assert_eq!(conv.get_asset_id("test:ABC"), Some(110_000));

    let (reg_tx, reg_rx) = oneshot::channel();
    let (reg_entered_tx, reg_entered_rx) = oneshot::channel();
    let (out_tx, out_rx) = oneshot::channel();
    {
        let mut st = state.lock();
        st.selected_calls.clear();
        st.gated = true;
        st.registry_rx = Some(reg_rx);
        st.registry_entered_tx = Some(reg_entered_tx);
        st.outcome_rx = Some(out_rx);
    }

    let c = Arc::clone(&conv);
    let reload_task = tokio::spawn(async move { c.reload().await });
    // Wait deterministically until reload() has entered perpDexs and blocked on reg_rx.
    reg_entered_rx.await.unwrap();

    // Selected DEX fetch must not start before registry resolves
    assert!(state.lock().selected_calls.is_empty());

    // Resolve registry with sparse index 2 while outcomeMeta is still blocked
    let selected_notified = selected_notify.notified();
    reg_tx
        .send(json!([null, null, { "name": "test" }]))
        .unwrap();
    if state.lock().selected_calls.is_empty() {
        selected_notified.await;
    }
    assert_eq!(state.lock().selected_calls, vec!["test"]);

    // Mid-reload, readers still observe the previous complete snapshot
    assert_eq!(conv.get_asset_id("test:ABC"), Some(110_000));
    assert_eq!(conv.get_asset_id("test:DEF"), None);

    // Unblock outcomeMeta; atomic replacement publishes sparse index 2 -> 120000
    out_tx.send(json!({ "outcomes": [], "questions": [] })).unwrap();
    reload_task.await.unwrap().unwrap();

    assert_eq!(conv.get_asset_id("test:ABC"), None);
    assert_eq!(conv.get_asset_id("test:DEF"), Some(120_000));
    assert_eq!(conv.get_asset_id("BTC"), Some(0));
}

#[tokio::test]
async fn captured_mainnet_and_testnet_bulk_snapshots() {
    let snapshots = vec![
        (
            json!([null, { "name": "xyz" }, { "name": "flx" }]),
            vec![
                meta_json(&[("BTC", 5), ("ETH", 4)]),
                meta_json(&[("xyz:XYZ100", 4), ("xyz:TSLA", 3)]),
                meta_json(&[("flx:TSLA", 2), ("flx:NVDA", 2)]),
            ],
        ),
        (
            json!([null, { "name": "test" }, { "name": "unit" }]),
            vec![
                meta_json(&[("SOL", 2), ("APT", 2)]),
                meta_json(&[("test:ABC", 0)]),
                meta_json(&[("unit:ES", 2), ("unit:NQ", 2)]),
            ],
        ),
    ];

    for (registry, metas) in snapshots {
        let (transport, state) = make_bulk_backend(registry, metas.clone());
        let conv = SymbolConverter::create(transport, DexSelection::All)
            .await
            .unwrap();
        assert_eq!(state.lock().calls.len(), 4);
        for (dex_idx, meta) in metas.iter().enumerate() {
            for (asset_idx, asset) in meta["universe"].as_array().unwrap().iter().enumerate() {
                let name = asset["name"].as_str().unwrap();
                let expected = if dex_idx == 0 {
                    asset_idx as u64
                } else {
                    100_000 + (dex_idx as u64) * 10_000 + (asset_idx as u64)
                };
                assert_eq!(conv.get_asset_id(name), Some(expected), "{name}");
            }
        }
    }
}

// ============================================================
// SymbolConverter: Bulk Loading, Validation & Sparse Indices
// ============================================================

struct BulkBackendState {
    registry: Value,
    all_metas: Value,
    default_metas: Vec<Value>,
    failure: Option<String>,
    gate: Option<oneshot::Receiver<Value>>,
    gate_entered: Option<oneshot::Sender<()>>,
    calls: Vec<(String, Option<String>)>,
}

struct BulkBackendTransport {
    state: Arc<Mutex<BulkBackendState>>,
}

#[async_trait]
impl RequestTransport for BulkBackendTransport {
    fn is_testnet(&self) -> bool {
        false
    }

    async fn request(
        &self,
        _endpoint: Endpoint,
        payload: &Value,
        _cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        let req_type = payload
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let dex = payload
            .get("dex")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);

        let (resp, gate, err_msg) = {
            let mut st = self.state.lock();
            st.calls.push((req_type.clone(), dex.clone()));
            if req_type == "allPerpMetas" {
                if let Some(msg) = st.failure.clone() {
                    (None, None, Some(msg))
                } else if let Some(rx) = st.gate.take() {
                    if let Some(entered) = st.gate_entered.take() {
                        let _ = entered.send(());
                    }
                    (None, Some(rx), None)
                } else {
                    (Some(st.all_metas.clone()), None, None)
                }
            } else {
                let v = match req_type.as_str() {
                    "meta" => {
                        if let Some(ref dex_name) = dex {
                            let prefix = format!("{dex_name}:");
                            st.default_metas
                                .iter()
                                .find(|m| {
                                    m.get("universe")
                                        .and_then(Value::as_array)
                                        .and_then(|u| u.first())
                                        .and_then(|a| a.get("name"))
                                        .and_then(Value::as_str)
                                        .is_some_and(|n| n.starts_with(&prefix))
                                })
                                .cloned()
                                .unwrap_or(Value::Null)
                        } else {
                            st.default_metas[0].clone()
                        }
                    }
                    "perpDexs" => st.registry.clone(),
                    "spotMeta" => json!({
                        "tokens": [
                            { "index": 0, "name": "USDC", "szDecimals": 8 },
                            { "index": 1, "name": "FOO", "szDecimals": 2 }
                        ],
                        "universe": [{ "index": 3, "name": "@3", "tokens": [1, 0] }]
                    }),
                    "outcomeMeta" => json!({
                        "outcomes": [{
                            "outcome": 3,
                            "name": "Election",
                            "description": "",
                            "sideSpecs": [{ "name": "Yes" }, { "name": "No" }],
                            "quoteToken": "USDC"
                        }],
                        "questions": []
                    }),
                    _ => Value::Null,
                };
                (Some(v), None, None)
            }
        };

        if let Some(msg) = err_msg {
            return Err(HyperliquidError::transport(msg));
        }
        if let Some(rx) = gate {
            return Ok(rx.await.unwrap());
        }
        Ok(resp.unwrap())
    }
}

fn make_bulk_backend(
    registry: Value,
    all_metas: Vec<Value>,
) -> (Arc<BulkBackendTransport>, Arc<Mutex<BulkBackendState>>) {
    let state = Arc::new(Mutex::new(BulkBackendState {
        registry,
        all_metas: Value::Array(all_metas.clone()),
        default_metas: all_metas,
        failure: None,
        gate: None,
        gate_entered: None,
        calls: Vec::new(),
    }));
    let transport = Arc::new(BulkBackendTransport {
        state: Arc::clone(&state),
    });
    (transport, state)
}

#[tokio::test]
async fn bulk_loading_sparse_registry_indices_and_scale() {
    let registry = json!([null, { "name": "foo" }, null, { "name": "" }, { "name": "bar" }]);
    let metas = vec![
        meta_json(&[("BTC", 3)]),
        meta_json(&[("foo:A", 3)]),
        meta_json(&[]),
        meta_json(&[]),
        meta_json(&[("bar:A", 3), ("bar:B", 3)]),
    ];
    let (transport, state) = make_bulk_backend(registry, metas);

    let conv = SymbolConverter::create(transport, DexSelection::All)
        .await
        .unwrap();

    let mut types: Vec<String> = state.lock().calls.iter().map(|(t, _)| t.clone()).collect();
    types.sort();
    assert_eq!(types, vec!["allPerpMetas", "outcomeMeta", "perpDexs", "spotMeta"]);
    assert_eq!(conv.get_asset_id("BTC"), Some(0));
    assert_eq!(conv.get_asset_id("foo:A"), Some(110_000));
    assert_eq!(conv.get_asset_id("bar:A"), Some(140_000));
    assert_eq!(conv.get_asset_id("bar:B"), Some(140_001));
    assert_eq!(conv.get_asset_id("FOO/USDC"), Some(10_003));
    assert_eq!(conv.get_spot_pair_id("FOO/USDC").as_deref(), Some("@3"));
    assert_eq!(conv.get_asset_id("election-yes"), Some(100_000_030));
    assert_eq!(conv.get_asset_id("election-no"), Some(100_000_031));
    assert_eq!(conv.get_sz_decimals("foo:A"), Some(3));
    assert_eq!(
        conv.get_tick_size("foo:A", "100").unwrap().as_deref(),
        Some("0.01")
    );

    // 10 and 267 builder venues still require only 4 parallel requests
    for count in [10usize, 267usize] {
        let mut dexs = vec![Value::Null];
        let mut all = vec![meta_json(&[("BTC", 5)])];
        for i in 0..count {
            let name = format!("dex{i}");
            let sym = format!("{name}:A");
            dexs.push(json!({ "name": name }));
            all.push(meta_json(&[(&sym, 3)]));
        }
        let (t, st) = make_bulk_backend(Value::Array(dexs), all);
        let c = SymbolConverter::create(t, DexSelection::All).await.unwrap();
        assert_eq!(st.lock().calls.len(), 4);
        assert_eq!(
            c.get_asset_id(&format!("dex{}:A", count - 1)),
            Some(100_000 + (count as u64) * 10_000)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn bulk_reloads_dedup_atomic_publish_and_validation_failures() {
    let registry = json!([null, { "name": "foo" }, null, { "name": "" }, { "name": "bar" }]);
    let metas = vec![
        meta_json(&[("BTC", 3)]),
        meta_json(&[("foo:A", 3)]),
        meta_json(&[]),
        meta_json(&[]),
        meta_json(&[("bar:A", 3), ("bar:B", 3)]),
    ];
    let (transport, state) = make_bulk_backend(registry, metas.clone());
    let conv = Arc::new(
        SymbolConverter::create(transport, DexSelection::All)
            .await
            .unwrap(),
    );

    // Gate the next allPerpMetas fetch
    let (tx, rx) = oneshot::channel();
    let (entered_tx, entered_rx) = oneshot::channel();
    {
        let mut st = state.lock();
        st.gate = Some(rx);
        st.gate_entered = Some(entered_tx);
    }

    let c1 = Arc::clone(&conv);
    let c2 = Arc::clone(&conv);
    let t1 = tokio::spawn(async move { c1.reload().await });
    entered_rx.await.unwrap();
    let t2 = tokio::spawn(async move { c2.reload().await });
    // Under start_paused=true, a 1ms virtual sleep drains t2 until it joins t1's in-flight reload.
    tokio::time::sleep(Duration::from_millis(1)).await;

    // Readers still observe the previous snapshot mid-reload
    assert_eq!(conv.get_asset_id("BTC"), Some(0));
    assert_eq!(conv.get_asset_id("foo:A"), Some(110_000));

    let mut replacement = vec![meta_json(&[("ETH", 4)]), meta_json(&[("foo:X", 3)])];
    replacement.extend(metas[2..].iter().cloned());
    tx.send(Value::Array(replacement)).unwrap();

    t1.await.unwrap().unwrap();
    t2.await.unwrap().unwrap();

    let all_perp_calls = state
        .lock()
        .calls
        .iter()
        .filter(|(t, _)| t == "allPerpMetas")
        .count();
    assert_eq!(all_perp_calls, 2);
    assert_eq!(conv.get_asset_id("BTC"), None);
    assert_eq!(conv.get_asset_id("ETH"), Some(0));
    assert_eq!(conv.get_asset_id("foo:A"), None);
    assert_eq!(conv.get_asset_id("foo:X"), Some(110_000));

    // Reset to baseline
    state.lock().all_metas = Value::Array(metas.clone());
    conv.reload().await.unwrap();

    // All mismatched/corrupted bulk shapes reject without mutating snapshot or falling back to `meta`
    let wrong_shapes: Vec<Value> = vec![
        Value::Null,
        json!("not-an-array"),
        Value::Array(metas[..4].to_vec()),
        Value::Array(metas.iter().map(|m| json!([m, []])).collect()),
        {
            let mut v = metas.clone();
            v[0] = meta_json(&[("foo:wrong", 3)]);
            Value::Array(v)
        },
        {
            let mut v = metas.clone();
            v[1] = meta_json(&[("bar:wrong", 3)]);
            Value::Array(v)
        },
    ];
    for wrong in wrong_shapes {
        state.lock().all_metas = wrong;
        let err = conv.reload().await.unwrap_err();
        assert!(
            err.to_string().contains("SymbolConverter:"),
            "unexpected error: {err}"
        );
        assert_eq!(conv.get_asset_id("BTC"), Some(0));
        assert_eq!(conv.get_asset_id("foo:A"), Some(110_000));
    }

    // Transport failure also preserves previous snapshot without falling back to `meta`
    state.lock().failure = Some("bulk unavailable".to_owned());
    let err = conv.reload().await.unwrap_err();
    assert!(err.to_string().contains("bulk unavailable"));
    assert_eq!(conv.get_asset_id("bar:B"), Some(140_001));
    assert!(
        !state.lock().calls.iter().any(|(t, _)| t == "meta"),
        "bulk mode must not fall back to per-DEX meta"
    );

    // Recovery after failure
    state.lock().failure = None;
    state.lock().all_metas = Value::Array(metas);
    conv.reload().await.unwrap();
    assert_eq!(conv.get_asset_id("bar:B"), Some(140_001));
}

#[tokio::test]
async fn selected_and_no_dex_modes_retain_narrow_requests() {
    let registry = json!([null, { "name": "foo" }, null, { "name": "" }, { "name": "bar" }]);
    let metas = vec![
        meta_json(&[("BTC", 3)]),
        meta_json(&[("foo:A", 3)]),
        meta_json(&[]),
        meta_json(&[]),
        meta_json(&[("bar:A", 3), ("bar:B", 3)]),
    ];

    let modes = [
        (DexSelection::None, false),
        (DexSelection::Named(vec![]), false),
        (DexSelection::Named(vec!["foo".to_owned()]), true),
        (DexSelection::Named(vec!["missing".to_owned()]), false),
    ];

    for (selection, expects_foo) in modes {
        let (transport, state) = make_bulk_backend(registry.clone(), metas.clone());
        let conv = SymbolConverter::create(transport, selection).await.unwrap();
        let calls = state.lock().calls.clone();
        assert!(!calls.iter().any(|(t, _)| t == "allPerpMetas"));
        let dex_calls: Vec<String> = calls.into_iter().filter_map(|(_, d)| d).collect();
        assert_eq!(
            dex_calls,
            if expects_foo {
                vec!["foo".to_owned()]
            } else {
                vec![]
            }
        );
        assert_eq!(
            conv.get_asset_id("foo:A"),
            if expects_foo { Some(110_000) } else { None }
        );
        assert_eq!(conv.get_asset_id("bar:A"), None);
    }
}

// ============================================================
// SymbolConverter: Reload Consistency & Concurrency Dedup
// ============================================================

struct CountingTransport {
    counts: Mutex<HashMap<String, usize>>,
    fail_next_meta: Mutex<bool>,
    gate: Mutex<Option<watch::Receiver<bool>>>,
    meta_entered: Mutex<Option<oneshot::Sender<()>>>,
}

#[async_trait]
impl RequestTransport for CountingTransport {
    fn is_testnet(&self) -> bool {
        false
    }

    async fn request(
        &self,
        _endpoint: Endpoint,
        payload: &Value,
        _cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        let req_type = payload["type"].as_str().unwrap().to_owned();
        let (should_fail, gate_rx) = {
            let mut counts = self.counts.lock();
            *counts.entry(req_type.clone()).or_insert(0) += 1;
            let fail = if req_type == "meta" {
                let mut f = self.fail_next_meta.lock();
                if *f {
                    *f = false;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            let g = if req_type == "meta" {
                if let Some(entered) = self.meta_entered.lock().take() {
                    let _ = entered.send(());
                }
                self.gate.lock().clone()
            } else {
                None
            };
            (fail, g)
        };

        if let Some(mut rx) = gate_rx {
            let _ = rx.wait_for(|&v| v).await;
        }
        if should_fail {
            return Err(HyperliquidError::transport("simulated transport failure"));
        }
        let resp = match req_type.as_str() {
            "meta" => meta_json(&[("BTC", 5)]),
            "spotMeta" => spot_meta_fixture(),
            "outcomeMeta" => json!({ "outcomes": [], "questions": [] }),
            _ => Value::Null,
        };
        Ok(resp)
    }
}

#[tokio::test(start_paused = true)]
async fn reload_dedup_sequential_and_error_recovery() {
    let transport = Arc::new(CountingTransport {
        counts: Mutex::new(HashMap::new()),
        fail_next_meta: Mutex::new(false),
        gate: Mutex::new(None),
        meta_entered: Mutex::new(None),
    });

    // Uninitialized new() is empty until reload()
    let fresh = SymbolConverter::new(transport.clone(), DexSelection::None);
    assert_eq!(fresh.get_asset_id("BTC"), None);
    fresh.reload().await.unwrap();
    assert_eq!(fresh.get_asset_id("BTC"), Some(0));

    // Concurrent reload() calls share a single in-flight round
    let conv = Arc::new(fresh);
    let (gate_tx, gate_rx) = watch::channel(false);
    let (entered_tx, entered_rx) = oneshot::channel();
    *transport.gate.lock() = Some(gate_rx);
    *transport.meta_entered.lock() = Some(entered_tx);

    let c1 = Arc::clone(&conv);
    let c2 = Arc::clone(&conv);
    let c3 = Arc::clone(&conv);
    let h1 = tokio::spawn(async move { c1.reload().await });
    // Wait deterministically until h1 has started the in-flight reload and blocked on gate_rx.
    entered_rx.await.unwrap();
    let h2 = tokio::spawn(async move { c2.reload().await });
    let h3 = tokio::spawn(async move { c3.reload().await });
    // Under start_paused=true, a 1ms virtual sleep drains h2 and h3 until they join h1's watch.
    tokio::time::sleep(Duration::from_millis(1)).await;

    *transport.gate.lock() = None;
    let _ = gate_tx.send(true);
    h1.await.unwrap().unwrap();
    h2.await.unwrap().unwrap();
    h3.await.unwrap().unwrap();

    assert_eq!(transport.counts.lock().get("meta").copied(), Some(2));
    assert_eq!(transport.counts.lock().get("spotMeta").copied(), Some(2));
    assert_eq!(transport.counts.lock().get("outcomeMeta").copied(), Some(2));

    // Sequential reload issues a fresh fetch round
    conv.reload().await.unwrap();
    assert_eq!(transport.counts.lock().get("meta").copied(), Some(3));

    // Rejected reload clears the in-flight slot and preserves snapshot so retry succeeds
    *transport.fail_next_meta.lock() = true;
    let err = conv.reload().await.unwrap_err();
    assert!(err.to_string().contains("simulated transport failure"));
    assert_eq!(conv.get_asset_id("BTC"), Some(0));

    conv.reload().await.unwrap();
    assert_eq!(conv.get_asset_id("BTC"), Some(0));
    assert_eq!(transport.counts.lock().get("meta").copied(), Some(5));
}

struct PartialDexFailTransport {
    selected_calls: Mutex<Vec<String>>,
}

#[async_trait]
impl RequestTransport for PartialDexFailTransport {
    fn is_testnet(&self) -> bool {
        false
    }

    async fn request(
        &self,
        _endpoint: Endpoint,
        payload: &Value,
        _cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        let req_type = payload["type"].as_str().unwrap();
        if req_type == "meta" {
            if let Some(dex) = payload.get("dex").and_then(Value::as_str) {
                self.selected_calls.lock().push(dex.to_owned());
                if dex == "broken" {
                    return Err(HyperliquidError::transport("unavailable DEX"));
                }
                return Ok(meta_json(&[("test:ABC", 0)]));
            }
            return Ok(meta_json(&[("BTC", 5)]));
        }
        Ok(match req_type {
            "spotMeta" => spot_meta_fixture(),
            "perpDexs" => json!([null, { "name": "test" }, { "name": "broken" }]),
            "outcomeMeta" => json!({ "outcomes": [], "questions": [] }),
            _ => Value::Null,
        })
    }
}

#[tokio::test]
async fn partial_selected_dex_failure_does_not_discard_other_metadata() {
    let transport = Arc::new(PartialDexFailTransport {
        selected_calls: Mutex::new(Vec::new()),
    });
    let conv = SymbolConverter::create(
        transport.clone(),
        DexSelection::Named(vec![
            "test".to_owned(),
            "broken".to_owned(),
            "missing".to_owned(),
        ]),
    )
    .await
    .unwrap();

    let mut selected = transport.selected_calls.lock().clone();
    selected.sort();
    assert_eq!(selected, vec!["broken", "test"]);
    assert_eq!(conv.get_asset_id("test:ABC"), Some(110_000));
    assert_eq!(conv.get_asset_id("BTC"), Some(0));
    assert_eq!(conv.get_asset_id("PURR/USDC"), Some(10_000));
}

// ============================================================
// SymbolConverter: Tick Size & Side-Aware Price Rounding
// ============================================================

fn build_tick_converter() -> SymbolConverter {
    let perp = meta_json(&[
        ("P0", 0),
        ("P1", 1),
        ("P2", 2),
        ("P3", 3),
        ("P4", 4),
        ("P5", 5),
    ]);
    let spot = spot_meta_fixture();
    let outcome = tick_outcome_meta_fixture();
    let registry = json!([null, { "name": "test" }]);
    let all_metas = json!([perp.clone(), meta_json(&[("test:ABC", 0)])]);
    SymbolConverter::from_raw_metadata(&perp, &spot, Some(&outcome), Some((&all_metas, &registry)))
        .unwrap()
}

const OUTCOME_BINARY: &str = "btc-above-64570-yes-jul-27-0300";
const OUTCOME_CATEGORICAL: &str = "nba-finals-game-3-san-antonio";

#[test]
fn symbol_converter_get_tick_size_expectations() {
    let conv = build_tick_converter();

    const EXPECTATIONS: &[(&str, &str, &str)] = &[
        // Perp szDecimals=0 (max 6 decimals)
        ("P0", "0.0001", "0.000001"),
        ("P0", "0.001", "0.000001"),
        ("P0", "0.5", "0.00001"),
        ("P0", "1.2345", "0.0001"),
        ("P0", "12.345", "0.001"),
        ("P0", "123.45", "0.01"),
        ("P0", "1234.5", "0.1"),
        ("P0", "12345", "1"),
        ("P0", "99999", "1"),
        ("P0", "100000", "1"),
        ("P0", "123456", "1"),
        // Perp szDecimals=1..5
        ("P1", "0.0001", "0.00001"),
        ("P1", "1.2345", "0.0001"),
        ("P1", "12345", "1"),
        ("P2", "0.0001", "0.0001"),
        ("P2", "0.01", "0.0001"),
        ("P2", "1.2345", "0.0001"),
        ("P2", "123.45", "0.01"),
        ("P3", "0.0001", "0.001"),
        ("P3", "0.1", "0.001"),
        ("P3", "123.45", "0.01"),
        ("P4", "0.0001", "0.01"),
        ("P4", "0.1", "0.01"),
        ("P4", "1234.5", "0.1"),
        ("P4", "12345", "1"),
        ("P5", "0.5", "0.1"),
        ("P5", "1.2", "0.1"),
        ("P5", "97123", "1"),
        ("P5", "123456", "1"),
        // Spot
        ("PURR/USDC", "0.0001", "0.00000001"),
        ("PURR/USDC", "0.00000001", "0.00000001"),
        ("PURR/USDC", "1.2345", "0.0001"),
        ("PURR/USDC", "123456", "1"),
        ("HYPE/USDC", "0.0001", "0.000001"),
        ("HYPE/USDC", "1.2345", "0.0001"),
        ("UETH/USDC", "0.0001", "0.0001"),
        ("UETH/USDC", "0.1", "0.0001"),
        ("UETH/USDC", "12345", "1"),
        // Builder dex (perp formula)
        ("test:ABC", "0.0001", "0.000001"),
        ("test:ABC", "123.45", "0.01"),
    ];

    for &(coin, price, tick) in EXPECTATIONS {
        assert_eq!(
            conv.get_tick_size(coin, price).unwrap().as_deref(),
            Some(tick),
            "{coin} @ {price}"
        );
    }

    // f64 inputs
    assert_eq!(
        conv.get_tick_size_f64("P5", 97123.0).unwrap().as_deref(),
        Some("1")
    );
    assert_eq!(
        conv.get_tick_size_f64("P0", 1.2345).unwrap().as_deref(),
        Some("0.0001")
    );

    // Unknown coin returns Ok(None) (and spot pair ID is not a coin name)
    assert_eq!(conv.get_tick_size("NONEXISTENT", "1").unwrap(), None);
    assert_eq!(conv.get_tick_size("NONE/EXISTENT", "1").unwrap(), None);
    assert_eq!(conv.get_tick_size("@107", "1").unwrap(), None);
    assert_eq!(conv.get_sz_decimals("@107"), None);

    // Invalid prices return FormatError
    for bad in ["abc", "", "Infinity", "0", "-5"] {
        assert_format_err(conv.get_tick_size("P0", bad));
    }
    assert_format_err(conv.get_tick_size_f64("P0", f64::NAN));
}

#[test]
fn symbol_converter_round_price_maker_aggressive_and_oracle_sweep() {
    let conv = build_tick_converter();
    let maker = RoundPriceOptions { aggressive: false };
    let taker = RoundPriceOptions { aggressive: true };

    // Maker-safe default: buy down, sell up
    assert_eq!(
        conv.round_price("P0", Side::Buy, "1.23456789", maker)
            .unwrap()
            .as_deref(),
        Some("1.2345")
    );
    assert_eq!(
        conv.round_price("P0", Side::Sell, "1.23456789", maker)
            .unwrap()
            .as_deref(),
        Some("1.2346")
    );
    assert_eq!(
        conv.round_price("P5", Side::Buy, "97123.456789", maker)
            .unwrap()
            .as_deref(),
        Some("97123")
    );
    assert_eq!(
        conv.round_price("P5", Side::Sell, "97123.456789", maker)
            .unwrap()
            .as_deref(),
        Some("97124")
    );
    assert_eq!(
        conv.round_price("PURR/USDC", Side::Buy, "0.0000123456789", maker)
            .unwrap()
            .as_deref(),
        Some("0.00001234")
    );
    assert_eq!(
        conv.round_price("PURR/USDC", Side::Sell, "0.0000123456789", maker)
            .unwrap()
            .as_deref(),
        Some("0.00001235")
    );
    assert_eq!(
        conv.round_price("test:ABC", Side::Buy, "123.456", maker)
            .unwrap()
            .as_deref(),
        Some("123.45")
    );
    assert_eq!(
        conv.round_price("test:ABC", Side::Sell, "123.456", maker)
            .unwrap()
            .as_deref(),
        Some("123.46")
    );

    // Aggressive flips direction
    assert_eq!(
        conv.round_price("P0", Side::Buy, "1.23456789", taker)
            .unwrap()
            .as_deref(),
        Some("1.2346")
    );
    assert_eq!(
        conv.round_price("P0", Side::Sell, "1.23456789", taker)
            .unwrap()
            .as_deref(),
        Some("1.2345")
    );
    assert_eq!(
        conv.round_price("P5", Side::Buy, "97123.456789", taker)
            .unwrap()
            .as_deref(),
        Some("97124")
    );
    assert_eq!(
        conv.round_price("P5", Side::Sell, "97123.456789", taker)
            .unwrap()
            .as_deref(),
        Some("97123")
    );

    // On-tick price never moves
    let modes = [
        (Side::Buy, maker, false),
        (Side::Buy, taker, true),
        (Side::Sell, maker, true),
        (Side::Sell, taker, false),
    ];
    for &(side, opts, _) in &modes {
        for &(coin, px) in &[
            ("P0", "1.2345"),
            ("P5", "97123"),
            ("PURR/USDC", "0.00001234"),
            ("P0", "123456"),
        ] {
            assert_eq!(
                conv.round_price(coin, side, px, opts).unwrap().as_deref(),
                Some(px)
            );
        }
    }

    // Decade boundary crossing
    assert_eq!(
        conv.round_price("P0", Side::Sell, "99999.9", maker)
            .unwrap()
            .as_deref(),
        Some("100000")
    );
    assert_eq!(
        conv.round_price("P0", Side::Buy, "0.9999999", maker)
            .unwrap()
            .as_deref(),
        Some("0.99999")
    );
    assert_eq!(
        conv.round_price("P0", Side::Sell, "0.9999999", maker)
            .unwrap()
            .as_deref(),
        Some("1")
    );

    // Rounding down to zero throws; opposite direction lands on smallest tick
    assert_eq!(
        assert_format_err(conv.round_price("P0", Side::Buy, "0.0000001", maker)),
        "Price is too small and was rounded to 0"
    );
    assert_format_err(conv.round_price("P0", Side::Sell, "0.0000001", taker));
    assert_eq!(
        conv.round_price("P0", Side::Sell, "0.0000001", maker)
            .unwrap()
            .as_deref(),
        Some("0.000001")
    );
    assert_eq!(
        conv.round_price("P0", Side::Buy, "0.0000001", taker)
            .unwrap()
            .as_deref(),
        Some("0.000001")
    );

    // Unknown coin lookup wins over price validation
    assert_eq!(
        conv.round_price("NONEXISTENT", Side::Buy, "abc", maker)
            .unwrap(),
        None
    );
    assert_eq!(conv.round_price("@107", Side::Sell, "1", maker).unwrap(), None);

    // Invalid prices
    for bad in ["abc", "", "0", "-5"] {
        assert_format_err(conv.round_price("P0", Side::Buy, bad, maker));
    }

    // f64 convenience wrapper
    assert_eq!(
        conv.round_price_f64("P0", Side::Buy, 1.23456789, maker)
            .unwrap()
            .as_deref(),
        Some("1.2345")
    );
    assert_eq!(
        conv.round_price_f64("P5", Side::Sell, 97123.456789, maker)
            .unwrap()
            .as_deref(),
        Some("97124")
    );

    // Oracle sweep against format_price
    let sweep_coins = [
        ("P0", 0, MarketType::Perp),
        ("P1", 1, MarketType::Perp),
        ("P2", 2, MarketType::Perp),
        ("P3", 3, MarketType::Perp),
        ("P4", 4, MarketType::Perp),
        ("P5", 5, MarketType::Perp),
        ("PURR/USDC", 0, MarketType::Spot),
        ("HYPE/USDC", 2, MarketType::Spot),
        ("UETH/USDC", 4, MarketType::Spot),
        ("test:ABC", 0, MarketType::Perp),
    ];
    let sweep_prices = [
        "1.23456789",
        "0.0000123456789",
        "97123.456789",
        "99999.9",
        "0.9999999",
        "123.456",
    ];
    for &(coin, sz, market) in &sweep_coins {
        for &price in &sweep_prices {
            let tick = conv.get_tick_size(coin, price).unwrap().unwrap();
            for &(side, opts, moves_up) in &modes {
                match conv.round_price(coin, side, price, opts) {
                    Err(HyperliquidError::Format(_)) => {
                        assert!(!moves_up, "only downward rounding may collapse to 0");
                        assert_eq!(cmp_pos_decimal(price, &tick), std::cmp::Ordering::Less);
                    }
                    Ok(Some(res)) => {
                        assert_eq!(format_price(&res, sz, market).unwrap(), res);
                        let cmp = cmp_pos_decimal(&res, price);
                        if moves_up {
                            assert!(cmp != std::cmp::Ordering::Less);
                        } else {
                            assert!(cmp != std::cmp::Ordering::Greater);
                        }
                        assert!(abs_diff_lte_tick(&res, price, &tick));
                    }
                    other => panic!("unexpected result: {other:?}"),
                }
            }
        }
    }
}

#[test]
fn symbol_converter_outcome_market_ticks_and_rounding() {
    let conv = build_tick_converter();
    let maker = RoundPriceOptions { aggressive: false };
    let taker = RoundPriceOptions { aggressive: true };

    // Spot-like magnitude tick rule
    assert_eq!(
        conv.get_tick_size(OUTCOME_BINARY, "0.68")
            .unwrap()
            .as_deref(),
        Some("0.00001")
    );
    assert_eq!(
        conv.get_tick_size(OUTCOME_BINARY, "0.05")
            .unwrap()
            .as_deref(),
        Some("0.000001")
    );
    assert_eq!(
        conv.get_tick_size(OUTCOME_BINARY, "0.56667")
            .unwrap()
            .as_deref(),
        Some("0.00001")
    );
    assert_eq!(
        conv.get_tick_size(OUTCOME_BINARY, "0.99999")
            .unwrap()
            .as_deref(),
        Some("0.00001")
    );
    assert_eq!(
        conv.get_tick_size(OUTCOME_BINARY, "0.001")
            .unwrap()
            .as_deref(),
        Some("0.0000001")
    );
    assert_eq!(
        conv.get_tick_size(OUTCOME_BINARY, "0.00001")
            .unwrap()
            .as_deref(),
        Some("0.00000001")
    );
    assert_eq!(
        conv.get_tick_size(OUTCOME_CATEGORICAL, "0.56667")
            .unwrap()
            .as_deref(),
        Some("0.00001")
    );
    assert_eq!(
        conv.get_tick_size(OUTCOME_CATEGORICAL, "0.05")
            .unwrap()
            .as_deref(),
        Some("0.000001")
    );

    // On-grid probability prices do not move
    let modes = [
        (Side::Buy, maker, false),
        (Side::Buy, taker, true),
        (Side::Sell, maker, true),
        (Side::Sell, taker, false),
    ];
    for &(side, opts, _) in &modes {
        for &px in &["0.56667", "0.00001", "0.99999", "0.05", "0.050001"] {
            assert_eq!(
                conv.round_price(OUTCOME_BINARY, side, px, opts)
                    .unwrap()
                    .as_deref(),
                Some(px)
            );
        }
    }

    // Buy rounds down, sell rounds up; aggressive flips
    assert_eq!(
        conv.round_price(OUTCOME_BINARY, Side::Buy, "0.566665", maker)
            .unwrap()
            .as_deref(),
        Some("0.56666")
    );
    assert_eq!(
        conv.round_price(OUTCOME_BINARY, Side::Sell, "0.566665", maker)
            .unwrap()
            .as_deref(),
        Some("0.56667")
    );
    assert_eq!(
        conv.round_price(OUTCOME_BINARY, Side::Buy, "0.566665", taker)
            .unwrap()
            .as_deref(),
        Some("0.56667")
    );
    assert_eq!(
        conv.round_price(OUTCOME_BINARY, Side::Sell, "0.566665", taker)
            .unwrap()
            .as_deref(),
        Some("0.56666")
    );
    assert_eq!(
        conv.round_price(OUTCOME_BINARY, Side::Buy, "0.0500005", maker)
            .unwrap()
            .as_deref(),
        Some("0.05")
    );
    assert_eq!(
        conv.round_price(OUTCOME_BINARY, Side::Sell, "0.0500005", maker)
            .unwrap()
            .as_deref(),
        Some("0.050001")
    );
    assert_eq!(
        conv.round_price(OUTCOME_BINARY, Side::Buy, "0.0500005", taker)
            .unwrap()
            .as_deref(),
        Some("0.050001")
    );
    assert_eq!(
        conv.round_price(OUTCOME_BINARY, Side::Sell, "0.0500005", taker)
            .unwrap()
            .as_deref(),
        Some("0.05")
    );

    // Whole-integer lot size (szDecimals = 0)
    assert_eq!(conv.get_sz_decimals(OUTCOME_BINARY), Some(0));
    assert_eq!(conv.get_sz_decimals(OUTCOME_CATEGORICAL), Some(0));
    assert_eq!(
        format_size("10.5", conv.get_sz_decimals(OUTCOME_BINARY).unwrap()).unwrap(),
        "10"
    );

    // Boundaries & 8-decimal ceiling
    assert_eq!(
        conv.round_price(OUTCOME_BINARY, Side::Buy, "0.00000456789", maker)
            .unwrap()
            .as_deref(),
        Some("0.00000456")
    );
    assert_eq!(
        conv.round_price(OUTCOME_BINARY, Side::Sell, "0.00000456789", maker)
            .unwrap()
            .as_deref(),
        Some("0.00000457")
    );
    assert_eq!(
        conv.round_price(OUTCOME_BINARY, Side::Buy, "0.000000015", maker)
            .unwrap()
            .as_deref(),
        Some("0.00000001")
    );
    assert_eq!(
        conv.round_price(OUTCOME_BINARY, Side::Sell, "0.000000015", maker)
            .unwrap()
            .as_deref(),
        Some("0.00000002")
    );
    assert_format_err(conv.round_price(OUTCOME_BINARY, Side::Buy, "0.000000009", maker));
    assert_eq!(
        conv.round_price(OUTCOME_BINARY, Side::Sell, "0.000000009", maker)
            .unwrap()
            .as_deref(),
        Some("0.00000001")
    );
    assert_eq!(
        conv.round_price(OUTCOME_BINARY, Side::Buy, "0.999999", maker)
            .unwrap()
            .as_deref(),
        Some("0.99999")
    );

    // Spot-like grid sweep for outcomes
    for &price in &[
        "1.23456789",
        "0.0000123456789",
        "97123.456789",
        "99999.9",
        "0.9999999",
        "123.456",
    ] {
        let tick = conv.get_tick_size(OUTCOME_BINARY, price).unwrap().unwrap();
        for &(side, opts, moves_up) in &modes {
            match conv.round_price(OUTCOME_BINARY, side, price, opts) {
                Err(HyperliquidError::Format(_)) => {
                    assert!(!moves_up);
                    assert_eq!(cmp_pos_decimal(price, &tick), std::cmp::Ordering::Less);
                }
                Ok(Some(res)) => {
                    let result_tick = conv.get_tick_size(OUTCOME_BINARY, &res).unwrap().unwrap();
                    assert!(is_multiple_of_power_of_ten_tick(&res, &result_tick));
                    let cmp = cmp_pos_decimal(&res, price);
                    if moves_up {
                        assert!(cmp != std::cmp::Ordering::Less);
                    } else {
                        assert!(cmp != std::cmp::Ordering::Greater);
                    }
                    assert!(abs_diff_lte_tick(&res, price, &tick));
                }
                other => panic!("unexpected outcome result: {other:?}"),
            }
        }
    }
}

#[test]
fn float_to_wire_clinger_fast_path_matches_exact_across_boundaries() {
    let cases: &[f64] = &[
        0.0,
        -0.0,
        1e-13,
        -1e-13,
        9.99999999999999e-13,
        -9.99999999999999e-13,
        1e-12,
        -1e-12,
        2e-12,
        -2e-12,
        1e-8,
        -1e-8,
        0.30000000000000004,
        -0.30000000000000004,
        1.0000000000000002,
        -1.0000000000000002,
        1.0 / 512.0,
        -1.0 / 512.0,
        0.000000005,
        -0.000000005,
        0.000000015,
        -0.000000015,
        9_999_999.99999999,
        -9_999_999.99999999,
        9_999_999.999999998,
        -9_999_999.999999998,
        1e7 + 0.125,
        -(1e7 + 0.125),
        f64::MIN_POSITIVE,
        -f64::MIN_POSITIVE,
    ];
    for &x in cases {
        assert_eq!(
            outcome_key(float_to_wire(x)),
            outcome_key(float_to_wire_exact(x)),
            "mismatch for {x:?}"
        );
    }

    // Sweep 10,000 deterministic wire-clean and near-boundary values in (-1e7, 1e7).
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    for i in 0..10_000u64 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let mag = 10f64.powi(((i % 15) as i32) - 8);
        let sign = if (state & 1) == 0 { 1.0 } else { -1.0 };
        let frac = ((state >> 11) as f64) / ((1u64 << 53) as f64);
        let x = sign * (1.0 + frac * 8.999) * mag;
        assert_eq!(
            outcome_key(float_to_wire(x)),
            outcome_key(float_to_wire_exact(x)),
            "fuzz mismatch for {x:?}"
        );
        // Also test values snapped to 8 decimals (guaranteed to hit the Clinger path).
        let snapped = (x * 1e8).round() / 1e8;
        assert_eq!(
            outcome_key(float_to_wire(snapped)),
            outcome_key(float_to_wire_exact(snapped)),
            "snapped mismatch for {snapped:?}"
        );
    }
}
