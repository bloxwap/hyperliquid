//! Decimal formatting, price/size formatting, `float_to_wire` & `SymbolConverter`.

pub mod decimal;
pub mod format;
pub mod symbol_converter;
#[doc(hidden)]
pub mod time;

pub use decimal::{
    strip_trailing_zeros, to_decimal, DecimalParts, MAX_EXP, MAX_FIXED_EXPONENT, MIN_EXP,
};
pub use format::{
    exact_decimal_parts, float_to_wire, float_to_wire_exact, format_price, format_price_f64,
    format_size, format_size_f64, MarketType,
};
pub use symbol_converter::{DexSelection, RoundPriceOptions, Side, SymbolConverter};
