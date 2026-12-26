//! Shared request/response types for the Hyperliquid Info API (all 91 methods).
//!
//! Mirrors `packages/hyperliquid/src/api/info/` with exact camelCase/wire serde mappings
//! and forward-compatible response deserialization (no `deny_unknown_fields`).

use crate::errors::{HyperliquidError, Result};
use crate::types::OidOrCloid;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::ops::Deref;
use std::str::FromStr;
use tokio_util::sync::CancellationToken;

// ============================================================
// Request & Pagination Options
// ============================================================

/// Per-request options for Info API methods.
#[derive(Debug, Clone, Default)]
pub struct InfoRequestOptions {
    /// Optional cancellation token to abort the request.
    pub cancel: Option<CancellationToken>,
    /// Opt-in escape hatch for trusted callers: skips client-side validation and
    /// address/hex normalization, posting parameters verbatim.
    pub skip_validation: bool,
}

impl InfoRequestOptions {
    /// Default options (validate parameters, no cancellation token).
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create options with a cancellation token and default validation enabled.
    #[inline]
    pub fn with_cancel(cancel: CancellationToken) -> Self {
        Self {
            cancel: Some(cancel),
            skip_validation: false,
        }
    }

    /// Create options that skip client-side parameter validation/normalization.
    #[inline]
    pub fn skip_validation() -> Self {
        Self {
            cancel: None,
            skip_validation: true,
        }
    }
}

/// Default maximum pages for paginated `*all` / `*pages` Info API helpers.
pub const DEFAULT_MAX_PAGES: usize = 100;

/// Options for paginated `*all` and `*pages` Info API methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaginationOptions {
    /// Maximum number of pages to fetch before stopping (must be `>= 1`, default `100`).
    pub max_pages: usize,
}

impl Default for PaginationOptions {
    fn default() -> Self {
        Self {
            max_pages: DEFAULT_MAX_PAGES,
        }
    }
}

impl PaginationOptions {
    /// Create pagination options with a custom `max_pages` bound.
    #[inline]
    pub const fn new(max_pages: usize) -> Self {
        Self { max_pages }
    }

    /// Validate that `max_pages >= 1`.
    #[inline]
    pub fn validate(&self) -> Result<()> {
        if self.max_pages < 1 {
            return Err(HyperliquidError::validation(format!(
                "PaginationOptions.max_pages must be >= 1, got {}",
                self.max_pages
            )));
        }
        Ok(())
    }
}

// ============================================================
// Shared Core Types (`_base/_schemas.ts`)
// ============================================================

/// Perpetual asset context.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PerpAssetCtx {
    pub prev_day_px: String,
    pub day_ntl_vlm: String,
    pub mark_px: String,
    pub mid_px: Option<String>,
    pub funding: String,
    pub open_interest: String,
    pub premium: Option<String>,
    pub oracle_px: String,
    pub impact_pxs: Option<[String; 2]>,
    pub day_base_vlm: String,
}

/// Spot asset context.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotAssetCtx {
    pub prev_day_px: String,
    pub day_ntl_vlm: String,
    pub mark_px: String,
    pub mid_px: Option<String>,
    pub circulating_supply: String,
    pub coin: String,
    pub total_supply: String,
    pub day_base_vlm: String,
}

/// Open order with additional display information.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FrontendOpenOrder {
    pub coin: String,
    /// Order side (`"B"` = Bid/Buy, `"A"` = Ask/Sell).
    pub side: String,
    pub limit_px: String,
    pub sz: String,
    pub oid: u64,
    pub timestamp: u64,
    pub orig_sz: String,
    pub trigger_condition: String,
    pub is_trigger: bool,
    pub trigger_px: String,
    pub children: Vec<FrontendOpenOrder>,
    pub is_position_tpsl: bool,
    pub reduce_only: bool,
    pub order_type: String,
    pub tif: Option<String>,
    pub cloid: Option<String>,
}

/// Open order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OpenOrder {
    pub coin: String,
    /// Order side (`"B"` = Bid/Buy, `"A"` = Ask/Sell).
    pub side: String,
    pub limit_px: String,
    pub sz: String,
    pub oid: u64,
    pub timestamp: u64,
    pub orig_sz: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reduce_only: Option<bool>,
}

/// Trigger configuration that activates a TWAP order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TwapTrigger {
    pub px: String,
    pub above: bool,
}

/// TWAP order state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TwapState {
    pub coin: String,
    pub executed_ntl: String,
    pub executed_sz: String,
    pub minutes: u64,
    pub randomize: bool,
    pub reduce_only: bool,
    /// Order side (`"B"` = Bid/Buy, `"A"` = Ask/Sell).
    pub side: String,
    pub sz: String,
    pub timestamp: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<TwapTrigger>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_px: Option<String>,
    pub user: String,
}

/// Child vault data for a parent vault relationship.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VaultParentData {
    pub child_addresses: Vec<String>,
}

/// Vault relationship type.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum VaultRelationship {
    #[default]
    Normal,
    Child,
    #[serde(rename_all = "camelCase")]
    Parent {
        data: VaultParentData,
    },
}

/// Base user fill fields shared across fill endpoints and TWAP slice fills.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserFill {
    pub coin: String,
    pub px: String,
    pub sz: String,
    /// Order side (`"B"` = Bid/Buy, `"A"` = Ask/Sell).
    pub side: String,
    pub time: u64,
    pub start_position: String,
    pub dir: String,
    pub closed_pnl: String,
    pub hash: String,
    pub oid: u64,
    pub crossed: bool,
    pub fee: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub builder_fee: Option<String>,
    pub tid: u64,
    pub fee_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fee_trial_escrow: Option<String>,
    pub twap_id: Option<u64>,
}

/// Liquidation details optionally attached to a user fill.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserFillLiquidation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub liquidated_user: Option<String>,
    pub mark_px: String,
    /// `"market"` or `"backstop"`.
    pub method: String,
}

/// Item returned by `userFills` and `userFillsByTime`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserFillResponseItem {
    #[serde(flatten)]
    pub fill: UserFill,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liquidation: Option<UserFillLiquidation>,
}

impl Deref for UserFillResponseItem {
    type Target = UserFill;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.fill
    }
}

/// Order processing status (all 32 Hyperliquid variants).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OrderProcessingStatus {
    Open,
    Filled,
    Canceled,
    Triggered,
    Rejected,
    MarginCanceled,
    VaultWithdrawalCanceled,
    OpenInterestCapCanceled,
    SelfTradeCanceled,
    ReduceOnlyCanceled,
    SiblingFilledCanceled,
    DelistedCanceled,
    LiquidatedCanceled,
    OutcomeSettledCanceled,
    ScheduledCancel,
    InternalCancel,
    TickRejected,
    MinTradeNtlRejected,
    PerpMarginRejected,
    ReduceOnlyRejected,
    BadAloPxRejected,
    IocCancelRejected,
    BadTriggerPxRejected,
    MarketOrderNoLiquidityRejected,
    PositionIncreaseAtOpenInterestCapRejected,
    PositionFlipAtOpenInterestCapRejected,
    TooAggressiveAtOpenInterestCapRejected,
    OpenInterestIncreaseRejected,
    InsufficientSpotBalanceRejected,
    OracleRejected,
    PerpMaxPositionRejected,
    TooManyOpenOrdersRejected,
}

// ============================================================
// Candle & Orderbook Types
// ============================================================

/// Supported candlestick intervals (`1m` through `1M`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CandleInterval {
    #[serde(rename = "1m")]
    M1,
    #[serde(rename = "3m")]
    M3,
    #[serde(rename = "5m")]
    M5,
    #[serde(rename = "15m")]
    M15,
    #[serde(rename = "30m")]
    M30,
    #[serde(rename = "1h")]
    H1,
    #[serde(rename = "2h")]
    H2,
    #[serde(rename = "4h")]
    H4,
    #[serde(rename = "8h")]
    H8,
    #[serde(rename = "12h")]
    H12,
    #[serde(rename = "1d")]
    D1,
    #[serde(rename = "3d")]
    D3,
    #[serde(rename = "1w")]
    W1,
    #[serde(rename = "1M")]
    Month1,
}

impl CandleInterval {
    /// Wire string representation of this interval.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::M1 => "1m",
            Self::M3 => "3m",
            Self::M5 => "5m",
            Self::M15 => "15m",
            Self::M30 => "30m",
            Self::H1 => "1h",
            Self::H2 => "2h",
            Self::H4 => "4h",
            Self::H8 => "8h",
            Self::H12 => "12h",
            Self::D1 => "1d",
            Self::D3 => "3d",
            Self::W1 => "1w",
            Self::Month1 => "1M",
        }
    }
}

impl fmt::Display for CandleInterval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CandleInterval {
    type Err = HyperliquidError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "1m" => Ok(Self::M1),
            "3m" => Ok(Self::M3),
            "5m" => Ok(Self::M5),
            "15m" => Ok(Self::M15),
            "30m" => Ok(Self::M30),
            "1h" => Ok(Self::H1),
            "2h" => Ok(Self::H2),
            "4h" => Ok(Self::H4),
            "8h" => Ok(Self::H8),
            "12h" => Ok(Self::H12),
            "1d" => Ok(Self::D1),
            "3d" => Ok(Self::D3),
            "1w" => Ok(Self::W1),
            "1M" => Ok(Self::Month1),
            other => Err(HyperliquidError::validation(format!(
                "Invalid candle interval: {other}"
            ))),
        }
    }
}

/// Candlestick OHLCV bar returned by `candleSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candle {
    /// Opening timestamp (ms since epoch).
    #[serde(rename = "t")]
    pub open_time: u64,
    /// Closing timestamp (ms since epoch).
    #[serde(rename = "T")]
    pub close_time: u64,
    /// Asset symbol.
    #[serde(rename = "s")]
    pub coin: String,
    /// Time interval.
    #[serde(rename = "i")]
    pub interval: CandleInterval,
    /// Opening price.
    #[serde(rename = "o")]
    pub open: String,
    /// Closing price.
    #[serde(rename = "c")]
    pub close: String,
    /// Highest price.
    #[serde(rename = "h")]
    pub high: String,
    /// Lowest price.
    #[serde(rename = "l")]
    pub low: String,
    /// Total volume.
    #[serde(rename = "v")]
    pub volume: String,
    /// Number of trades.
    #[serde(rename = "n")]
    pub num_trades: u64,
}

/// Single price level in an L2 order book snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct L2Level {
    pub px: String,
    pub sz: String,
    pub n: u64,
}

fn deserialize_l2_levels<'de, D>(
    deserializer: D,
) -> std::result::Result<[Vec<L2Level>; 2], D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct SideVec(Vec<L2Level>);
    impl<'de> Deserialize<'de> for SideVec {
        fn deserialize<D: serde::Deserializer<'de>>(
            d: D,
        ) -> std::result::Result<Self, D::Error> {
            struct SideVisitor;
            impl<'de> serde::de::Visitor<'de> for SideVisitor {
                type Value = SideVec;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("a sequence of L2 levels")
                }
                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> std::result::Result<Self::Value, A::Error> {
                    let Some(first) = seq.next_element::<L2Level>()? else {
                        return Ok(SideVec(Vec::new()));
                    };
                    let cap = seq.size_hint().unwrap_or(20).min(1024);
                    let mut out = Vec::with_capacity(cap.max(1));
                    out.push(first);
                    while let Some(level) = seq.next_element::<L2Level>()? {
                        out.push(level);
                    }
                    Ok(SideVec(out))
                }
            }
            d.deserialize_seq(SideVisitor)
        }
    }
    let [bids, asks]: [SideVec; 2] = Deserialize::deserialize(deserializer)?;
    Ok([bids.0, asks.0])
}

/// Response for `l2Book` (server returns `null` if the coin does not exist).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct L2BookResponse {
    pub coin: String,
    pub time: u64,
    /// `[bids, asks]`.
    #[serde(deserialize_with = "deserialize_l2_levels")]
    pub levels: [Vec<L2Level>; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spread: Option<String>,
}

// ============================================================
// Clearinghouse, Positions & Metadata Types
// ============================================================

/// Account margin summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarginSummary {
    pub account_value: String,
    pub total_ntl_pos: String,
    pub total_raw_usd: String,
    pub total_margin_used: String,
}

/// Leverage configuration for a position or active asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Leverage {
    #[serde(rename_all = "camelCase")]
    Isolated { value: u32, raw_usd: String },
    #[serde(rename_all = "camelCase")]
    Cross { value: u32 },
}

impl<'de> Deserialize<'de> for Leverage {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Kind {
            Isolated,
            Cross,
        }
        enum Field {
            Type,
            Value,
            RawUsd,
            Ignore,
        }
        impl<'de> Deserialize<'de> for Field {
            #[inline]
            fn deserialize<D: serde::Deserializer<'de>>(
                d: D,
            ) -> std::result::Result<Self, D::Error> {
                struct FieldVisitor;
                impl<'de> serde::de::Visitor<'de> for FieldVisitor {
                    type Value = Field;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("a Leverage field")
                    }
                    #[inline]
                    fn visit_str<E: serde::de::Error>(
                        self,
                        v: &str,
                    ) -> std::result::Result<Self::Value, E> {
                        Ok(match v {
                            "type" => Field::Type,
                            "value" => Field::Value,
                            "rawUsd" => Field::RawUsd,
                            _ => Field::Ignore,
                        })
                    }
                }
                d.deserialize_identifier(FieldVisitor)
            }
        }
        impl<'de> Deserialize<'de> for Kind {
            #[inline]
            fn deserialize<D: serde::Deserializer<'de>>(
                d: D,
            ) -> std::result::Result<Self, D::Error> {
                struct KindVisitor;
                impl<'de> serde::de::Visitor<'de> for KindVisitor {
                    type Value = Kind;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("`isolated` or `cross`")
                    }
                    #[inline]
                    fn visit_str<E: serde::de::Error>(
                        self,
                        v: &str,
                    ) -> std::result::Result<Self::Value, E> {
                        match v {
                            "isolated" => Ok(Kind::Isolated),
                            "cross" => Ok(Kind::Cross),
                            other => Err(E::unknown_variant(other, &["isolated", "cross"])),
                        }
                    }
                }
                d.deserialize_str(KindVisitor)
            }
        }
        enum RawUsdValue {
            Str(String),
            Other,
        }
        impl<'de> Deserialize<'de> for RawUsdValue {
            fn deserialize<D: serde::Deserializer<'de>>(
                d: D,
            ) -> std::result::Result<Self, D::Error> {
                struct RawUsdVisitor;
                impl<'de> serde::de::Visitor<'de> for RawUsdVisitor {
                    type Value = RawUsdValue;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("any JSON value")
                    }
                    #[inline]
                    fn visit_string<E>(self, v: String) -> std::result::Result<Self::Value, E> {
                        Ok(RawUsdValue::Str(v))
                    }
                    #[inline]
                    fn visit_str<E>(self, v: &str) -> std::result::Result<Self::Value, E> {
                        Ok(RawUsdValue::Str(v.to_owned()))
                    }
                    #[inline]
                    fn visit_bool<E>(self, _: bool) -> std::result::Result<Self::Value, E> {
                        Ok(RawUsdValue::Other)
                    }
                    #[inline]
                    fn visit_i64<E>(self, _: i64) -> std::result::Result<Self::Value, E> {
                        Ok(RawUsdValue::Other)
                    }
                    #[inline]
                    fn visit_u64<E>(self, _: u64) -> std::result::Result<Self::Value, E> {
                        Ok(RawUsdValue::Other)
                    }
                    #[inline]
                    fn visit_i128<E>(self, _: i128) -> std::result::Result<Self::Value, E> {
                        Ok(RawUsdValue::Other)
                    }
                    #[inline]
                    fn visit_u128<E>(self, _: u128) -> std::result::Result<Self::Value, E> {
                        Ok(RawUsdValue::Other)
                    }
                    #[inline]
                    fn visit_f64<E>(self, _: f64) -> std::result::Result<Self::Value, E> {
                        Ok(RawUsdValue::Other)
                    }
                    #[inline]
                    fn visit_bytes<E>(self, _: &[u8]) -> std::result::Result<Self::Value, E> {
                        Ok(RawUsdValue::Other)
                    }
                    #[inline]
                    fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
                        Ok(RawUsdValue::Other)
                    }
                    #[inline]
                    fn visit_none<E>(self) -> std::result::Result<Self::Value, E> {
                        Ok(RawUsdValue::Other)
                    }
                    #[inline]
                    fn visit_some<D: serde::Deserializer<'de>>(
                        self,
                        d: D,
                    ) -> std::result::Result<Self::Value, D::Error> {
                        d.deserialize_any(self)
                    }
                    #[inline]
                    fn visit_newtype_struct<D: serde::Deserializer<'de>>(
                        self,
                        d: D,
                    ) -> std::result::Result<Self::Value, D::Error> {
                        d.deserialize_any(self)
                    }
                    #[inline]
                    fn visit_seq<A: serde::de::SeqAccess<'de>>(
                        self,
                        mut seq: A,
                    ) -> std::result::Result<Self::Value, A::Error> {
                        while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                        Ok(RawUsdValue::Other)
                    }
                    #[inline]
                    fn visit_map<A: serde::de::MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> std::result::Result<Self::Value, A::Error> {
                        while map
                            .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                            .is_some()
                        {}
                        Ok(RawUsdValue::Other)
                    }
                }
                d.deserialize_any(RawUsdVisitor)
            }
        }
        enum RawUsdState {
            Absent,
            Valid(String),
            InvalidType,
            Duplicate,
        }
        struct LeverageVisitor;
        impl<'de> serde::de::Visitor<'de> for LeverageVisitor {
            type Value = Leverage;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a Leverage object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut kind: Option<Kind> = None;
                let mut value: Option<u32> = None;
                let mut raw_usd = RawUsdState::Absent;
                while let Some(field) = map.next_key::<Field>()? {
                    match field {
                        Field::Type => {
                            if kind.is_some() {
                                return Err(serde::de::Error::duplicate_field("type"));
                            }
                            kind = Some(map.next_value::<Kind>()?);
                        }
                        Field::Value => {
                            if value.is_some() {
                                return Err(serde::de::Error::duplicate_field("value"));
                            }
                            value = Some(map.next_value::<u32>()?);
                        }
                        Field::RawUsd => match kind {
                            Some(Kind::Cross) => {
                                let _ = map.next_value::<serde::de::IgnoredAny>()?;
                            }
                            Some(Kind::Isolated) => match raw_usd {
                                RawUsdState::Absent => {
                                    raw_usd = RawUsdState::Valid(map.next_value::<String>()?);
                                }
                                RawUsdState::InvalidType => {
                                    let _ = map.next_value::<serde::de::IgnoredAny>()?;
                                }
                                RawUsdState::Valid(_) | RawUsdState::Duplicate => {
                                    return Err(serde::de::Error::duplicate_field("rawUsd"));
                                }
                            },
                            None => match raw_usd {
                                RawUsdState::Absent => {
                                    raw_usd = match map.next_value::<RawUsdValue>()? {
                                        RawUsdValue::Str(s) => RawUsdState::Valid(s),
                                        RawUsdValue::Other => RawUsdState::InvalidType,
                                    };
                                }
                                RawUsdState::InvalidType => {
                                    let _ = map.next_value::<serde::de::IgnoredAny>()?;
                                }
                                RawUsdState::Valid(_) | RawUsdState::Duplicate => {
                                    let _ = map.next_value::<serde::de::IgnoredAny>()?;
                                    raw_usd = RawUsdState::Duplicate;
                                }
                            },
                        },
                        Field::Ignore => {
                            let _ = map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                let kind = kind.ok_or_else(|| serde::de::Error::missing_field("type"))?;
                let value = value.ok_or_else(|| serde::de::Error::missing_field("value"))?;
                match kind {
                    Kind::Isolated => match raw_usd {
                        RawUsdState::Valid(raw_usd) => Ok(Leverage::Isolated { value, raw_usd }),
                        RawUsdState::Absent => Err(serde::de::Error::missing_field("rawUsd")),
                        RawUsdState::InvalidType => Err(serde::de::Error::custom(
                            "invalid type for field `rawUsd`, expected a string",
                        )),
                        RawUsdState::Duplicate => Err(serde::de::Error::duplicate_field("rawUsd")),
                    },
                    Kind::Cross => Ok(Leverage::Cross { value }),
                }
            }
        }
        deserializer.deserialize_map(LeverageVisitor)
    }
}

impl Default for Leverage {
    fn default() -> Self {
        Self::Cross { value: 1 }
    }
}

/// Cumulative funding breakdown for an open position.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CumFunding {
    pub all_time: String,
    pub since_open: String,
    pub since_change: String,
}

/// Perpetual position details.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Position {
    pub coin: String,
    pub szi: String,
    pub leverage: Leverage,
    pub entry_px: String,
    pub position_value: String,
    pub unrealized_pnl: String,
    pub return_on_equity: String,
    pub liquidation_px: Option<String>,
    pub margin_used: String,
    pub max_leverage: u32,
    pub cum_funding: CumFunding,
}

/// Asset position wrapper inside `ClearinghouseStateResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AssetPosition {
    #[serde(rename = "type")]
    pub position_type: String,
    pub position: Position,
}

/// Response for `clearinghouseState`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClearinghouseStateResponse {
    pub margin_summary: MarginSummary,
    pub cross_margin_summary: MarginSummary,
    pub cross_maintenance_margin_used: String,
    pub withdrawable: String,
    pub asset_positions: Vec<AssetPosition>,
    pub time: u64,
}

/// Response for `activeAssetData`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ActiveAssetDataResponse {
    pub user: String,
    pub coin: String,
    pub leverage: Leverage,
    pub max_trade_szs: [String; 2],
    pub available_to_trade: [String; 2],
    pub mark_px: String,
}

/// Margin tier entry inside a margin table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarginTier {
    pub lower_bound: String,
    pub max_leverage: u32,
}

/// Response for `marginTable`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarginTableResponse {
    pub description: String,
    pub margin_tiers: Vec<MarginTier>,
}

/// Perpetual asset metadata item inside `MetaResponse.universe`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PerpUniverseItem {
    pub sz_decimals: u32,
    pub name: String,
    pub max_leverage: u32,
    pub margin_table_id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub only_isolated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_delisted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margin_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub growth_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployer_fee_scale: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_fee_scale_change_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_growth_mode_change_time: Option<String>,
}

/// Response for `meta`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MetaResponse {
    pub universe: Vec<PerpUniverseItem>,
    pub margin_tables: Vec<(u32, MarginTableResponse)>,
    pub collateral_token: u32,
}

// ============================================================
// Spot Types
// ============================================================

/// Spot trading pair universe entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotUniverseItem {
    /// `[baseToken, quoteToken]`.
    pub tokens: [u32; 2],
    pub name: String,
    pub index: u32,
    pub is_canonical: bool,
}

/// EVM contract linkage for a spot token (note: `evm_extra_wei_decimals` is snake_case on wire).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EvmContract {
    pub address: String,
    pub evm_extra_wei_decimals: i32,
}

/// Spot token metadata entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotTokenInfo {
    pub name: String,
    pub sz_decimals: u32,
    pub wei_decimals: u32,
    pub index: u32,
    pub token_id: String,
    pub is_canonical: bool,
    pub evm_contract: Option<EvmContract>,
    pub full_name: Option<String>,
    pub deployer_trading_fee_share: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployer_label: Option<String>,
}

/// Response for `spotMeta`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotMetaResponse {
    pub universe: Vec<SpotUniverseItem>,
    pub tokens: Vec<SpotTokenInfo>,
}

/// Balance entry inside `SpotClearinghouseStateResponse` (supports both standard spot tokens and outcome tokens).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotBalance {
    pub coin: String,
    /// Present for standard spot tokens; omitted for outcome token balances (`+N`, `oN`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<u32>,
    pub total: String,
    pub hold: String,
    pub entry_ntl: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spot_hold: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ltv: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub borrowed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supplied: Option<String>,
}

/// EVM escrow balance entry inside `SpotClearinghouseStateResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotEvmEscrow {
    pub coin: String,
    pub token: u32,
    pub total: String,
}

/// Response for `spotClearinghouseState`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotClearinghouseStateResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portfolio_margin_enabled: Option<bool>,
    pub balances: Vec<SpotBalance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evm_escrows: Option<Vec<SpotEvmEscrow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portfolio_margin_ratio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_to_portfolio_borrow_ratio: Option<Vec<(u32, String)>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_to_portfolio_supply_ratio: Option<Vec<(u32, String)>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_to_available_after_maintenance: Option<Vec<(u32, String)>>,
}

/// Spot token specification inside `SpotDeployStateResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotDeployTokenSpec {
    pub name: String,
    pub sz_decimals: u32,
    pub wei_decimals: u32,
}

/// Individual token deployment state inside `SpotDeployStateResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotDeployTokenState {
    pub token: u32,
    pub spec: SpotDeployTokenSpec,
    pub full_name: Option<String>,
    pub deployer_trading_fee_share: String,
    pub spots: Vec<u32>,
    pub max_supply: Option<String>,
    pub hyperliquidity_genesis_balance: String,
    pub total_genesis_balance_wei: String,
    pub user_genesis_balances: Vec<(String, String)>,
    pub existing_token_genesis_balances: Vec<(u32, String)>,
    pub blacklist_users: Vec<String>,
}

/// Response for `spotDeployState`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotDeployStateResponse {
    pub states: Vec<SpotDeployTokenState>,
    pub gas_auction: PerpDeployAuctionStatusResponse,
}

/// Genesis distribution details inside `TokenDetailsResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TokenGenesis {
    pub user_balances: Vec<(String, String)>,
    pub existing_token_balances: Vec<(u32, String)>,
    pub blacklist_users: Vec<String>,
}

/// Response for `tokenDetails`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TokenDetailsResponse {
    pub name: String,
    pub max_supply: String,
    pub total_supply: String,
    pub circulating_supply: String,
    pub sz_decimals: u32,
    pub wei_decimals: u32,
    pub mid_px: String,
    pub mark_px: String,
    pub prev_day_px: String,
    pub genesis: Option<TokenGenesis>,
    pub deployer: Option<String>,
    pub deploy_gas: Option<String>,
    pub deploy_time: Option<String>,
    pub seeded_usdc: String,
    pub non_circulating_user_balances: Vec<(String, String)>,
    pub future_emissions: String,
}

// ============================================================
// Borrow / Lend Types
// ============================================================

/// Response for `borrowLendReserveState`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BorrowLendReserveStateResponse {
    pub borrow_yearly_rate: String,
    pub supply_yearly_rate: String,
    pub balance: String,
    pub utilization: String,
    pub oracle_px: String,
    pub ltv: String,
    pub total_supplied: String,
    pub total_borrowed: String,
}

/// Basis and current value for a borrow/lend leg.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BorrowLendAmount {
    pub basis: String,
    pub value: String,
}

/// Per-token borrow and supply state inside `BorrowLendUserStateResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BorrowLendTokenState {
    pub borrow: BorrowLendAmount,
    pub supply: BorrowLendAmount,
}

/// Response for `borrowLendUserState`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BorrowLendUserStateResponse {
    pub token_to_state: Vec<(u32, BorrowLendTokenState)>,
    /// `"healthy" | "atRisk" | "marketLiquidatable" | "backstopLiquidatable"`.
    pub health: String,
    pub health_factor: Option<String>,
}

/// Item returned by `userBorrowLendInterest`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserBorrowLendInterestItem {
    pub time: u64,
    pub token: String,
    pub borrow: String,
    pub supply: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n_samples: Option<u64>,
}

// ============================================================
// Outcomes & Prediction Markets Types
// ============================================================

/// Deployer entry inside `OutcomeMetaResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OutcomeDeployer {
    pub deployer: String,
    pub venue: String,
    pub sub_deployers: Vec<(String, Vec<String>)>,
}

/// Side specification inside `OutcomeSpec`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OutcomeSideSpec {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<u32>,
}

/// Outcome specification inside `OutcomeMetaResponse` and `SettledOutcomeResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OutcomeSpec {
    pub outcome: u64,
    pub name: String,
    pub description: String,
    pub side_specs: Vec<OutcomeSideSpec>,
    pub quote_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub venue: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployer_fee_scale: Option<String>,
}

/// Question entry inside `OutcomeMetaResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OutcomeQuestion {
    pub question: u64,
    pub name: String,
    pub description: String,
    pub fallback_outcome: u64,
    pub named_outcomes: Vec<u64>,
    pub settled_named_outcomes: Vec<u64>,
}

/// Response for `outcomeMeta`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OutcomeMetaResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployers: Option<Vec<OutcomeDeployer>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fee_scale: Option<String>,
    pub outcomes: Vec<OutcomeSpec>,
    pub questions: Vec<OutcomeQuestion>,
}

/// Response for `outcomeDeployerLimits`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OutcomeDeployerLimitsResponse {
    pub n_daily_outcomes_remaining: u64,
    pub n_active_outcomes_remaining: u64,
}

/// Role inside `OutcomeTemplate` and `ValidatorL1Vote` template registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutcomeTemplateRole {
    #[serde(rename_all = "camelCase")]
    StandaloneOutcome { side_names: [String; 2] },
    #[serde(rename_all = "camelCase")]
    QuestionOutcome { parent: String },
    Question,
}

/// Item returned by `outcomeTemplates`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeTemplate {
    pub id: String,
    pub role: OutcomeTemplateRole,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub keywords: Vec<[String; 2]>,
}

/// Question identifier on a settled outcome (`{ active: id } | { settled: id }`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SettledOutcomeQuestionId {
    Active(u64),
    Settled(u64),
}

/// Question metadata optionally attached to a `SettledOutcomeResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettledOutcomeQuestion {
    pub question: SettledOutcomeQuestionId,
    pub name: String,
    pub description: String,
}

/// Response for `settledOutcome` (server returns `null` if not settled/found).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SettledOutcomeResponse {
    pub spec: OutcomeSpec,
    pub settle_fraction: String,
    pub details: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<SettledOutcomeQuestion>,
}

// ============================================================
// Staking, Delegators & Validators Types
// ============================================================

/// Item returned by `delegations`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Delegation {
    pub validator: String,
    pub amount: String,
    pub locked_until_timestamp: u64,
}

/// Delegate / undelegate delta inside `DelegatorHistoryDelta`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DelegatorHistoryDelegate {
    pub validator: String,
    pub amount: String,
    pub is_undelegate: bool,
}

/// Staking deposit delta inside `DelegatorHistoryDelta`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DelegatorHistoryCDeposit {
    pub amount: String,
}

/// Staking withdrawal delta inside `DelegatorHistoryDelta`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DelegatorHistoryWithdrawal {
    pub amount: String,
    /// `"initiated"` or `"finalized"`.
    pub phase: String,
}

/// Externally tagged delta inside `DelegatorHistoryItem`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DelegatorHistoryDelta {
    Delegate(DelegatorHistoryDelegate),
    #[serde(rename = "cDeposit")]
    CDeposit(DelegatorHistoryCDeposit),
    Withdrawal(DelegatorHistoryWithdrawal),
}

/// Item returned by `delegatorHistory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegatorHistoryItem {
    pub time: u64,
    pub hash: String,
    pub delta: DelegatorHistoryDelta,
}

/// Item returned by `delegatorRewards`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DelegatorReward {
    pub time: u64,
    /// `"delegation"` or `"commission"`.
    pub source: String,
    pub total_amount: String,
}

/// Response for `delegatorSummary`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DelegatorSummary {
    pub delegated: String,
    pub undelegated: String,
    pub total_pending_withdrawal: String,
    pub n_pending_withdrawals: u64,
}

/// Performance statistics over a period inside `ValidatorSummary`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ValidatorStats {
    pub uptime_fraction: String,
    pub predicted_apr: String,
    pub n_samples: u64,
}

/// Item returned by `validatorSummaries`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ValidatorSummary {
    pub validator: String,
    pub signer: String,
    pub name: String,
    pub description: String,
    pub n_recent_blocks: u64,
    pub stake: u64,
    pub is_jailed: bool,
    pub unjailable_after: Option<u64>,
    pub is_active: bool,
    pub commission: String,
    /// Pairs of `(period, stats)` (typically `"day"`, `"week"`, `"month"`).
    pub stats: Vec<(String, ValidatorStats)>,
}

/// Outcome settlement entry inside `ValidatorL1VoteOutcomeAction::SettleQuestion2`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ValidatorOutcomeSettlement {
    pub outcome: u64,
    pub settle_fraction: String,
    pub details: String,
    pub name_and_description: [String; 2],
    pub side_names: [String; 2],
}

/// Outcome governance action inside `ValidatorL1VoteAction::O`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ValidatorL1VoteOutcomeAction {
    #[serde(rename_all = "camelCase")]
    RegisterTokensAndStandaloneOutcome {
        quote_token: u32,
        name_and_description: [String; 2],
    },
    #[serde(rename_all = "camelCase")]
    RegisterTokensAndQuestion {
        quote_token: u32,
        question_name_and_description: [String; 2],
        fallback_name_and_description: [String; 2],
        named_outcomes: Vec<[String; 2]>,
    },
    #[serde(rename_all = "camelCase")]
    RegisterTemplate {
        id: String,
        role: OutcomeTemplateRole,
        name_and_description: [String; 2],
        keyword_to_hint: Vec<[String; 2]>,
    },
    #[serde(rename_all = "camelCase")]
    SettleOutcome {
        outcome: u64,
        settle_fraction: String,
        details: String,
    },
    #[serde(rename_all = "camelCase")]
    SettleQuestion {
        question: u64,
        settle_fractions_and_details: Vec<(u64, [String; 2])>,
    },
    #[serde(rename_all = "camelCase")]
    SettleQuestion2 {
        question: u64,
        outcome_settlements: Vec<ValidatorOutcomeSettlement>,
        name_and_description: [String; 2],
    },
}

/// EVM rebalance action inside `ValidatorL1VoteAction::E`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ValidatorL1VoteEvmAction {
    pub token: u32,
    pub technical_staker: String,
    pub treasury_staker: String,
    pub treasury_evm_address: String,
    pub evm_rebalance_contract: String,
}

/// Governance action payload inside `ValidatorL1Vote`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ValidatorL1VoteAction {
    D(String),
    C(Vec<String>),
    O(ValidatorL1VoteOutcomeAction),
    E(ValidatorL1VoteEvmAction),
}

/// Item returned by `validatorL1Votes`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatorL1Vote {
    pub expire_time: u64,
    pub action: ValidatorL1VoteAction,
    #[serde(default)]
    pub votes: Vec<String>,
    #[serde(default)]
    pub quorum_reached: bool,
}

// ============================================================
// Non-Funding Ledger Updates (all 24 delta variants)
// ============================================================

/// Liquidated position entry inside `UserNonFundingLedgerDelta::Liquidation`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LiquidatedPosition {
    pub coin: String,
    pub szi: String,
}

/// All 24 non-funding ledger update delta variants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum UserNonFundingLedgerDelta {
    #[serde(rename_all = "camelCase")]
    AccountClassTransfer {
        usdc: String,
        to_perp: bool,
    },
    #[serde(rename_all = "camelCase")]
    Deposit {
        usdc: String,
    },
    #[serde(rename_all = "camelCase")]
    InternalTransfer {
        usdc: String,
        user: String,
        destination: String,
        fee: String,
    },
    #[serde(rename_all = "camelCase")]
    Liquidation {
        liquidated_ntl_pos: String,
        account_value: String,
        /// `"Cross"` or `"Isolated"`.
        leverage_type: String,
        liquidated_positions: Vec<LiquidatedPosition>,
    },
    #[serde(rename_all = "camelCase")]
    RewardsClaim {
        amount: String,
        token: String,
    },
    #[serde(rename_all = "camelCase")]
    SpotTransfer {
        token: String,
        amount: String,
        usdc_value: String,
        user: String,
        destination: String,
        fee: String,
        native_token_fee: String,
        nonce: Option<u64>,
        fee_token: String,
    },
    #[serde(rename_all = "camelCase")]
    SubAccountTransfer {
        usdc: String,
        user: String,
        destination: String,
    },
    #[serde(rename_all = "camelCase")]
    VaultCreate {
        vault: String,
        usdc: String,
        fee: String,
    },
    #[serde(rename_all = "camelCase")]
    VaultDeposit {
        vault: String,
        usdc: String,
    },
    #[serde(rename_all = "camelCase")]
    VaultDistribution {
        vault: String,
        usdc: String,
    },
    #[serde(rename_all = "camelCase")]
    VaultWithdraw {
        vault: String,
        user: String,
        requested_usd: String,
        commission: String,
        closing_cost: String,
        basis: String,
        net_withdrawn_usd: String,
    },
    #[serde(rename_all = "camelCase")]
    Withdraw {
        usdc: String,
        nonce: u64,
        fee: String,
    },
    #[serde(rename_all = "camelCase")]
    Send {
        user: String,
        destination: String,
        source_dex: String,
        destination_dex: String,
        token: String,
        amount: String,
        usdc_value: String,
        fee: String,
        native_token_fee: String,
        nonce: u64,
        fee_token: String,
    },
    #[serde(rename_all = "camelCase")]
    DeployGasAuction {
        token: String,
        amount: String,
    },
    #[serde(rename = "cStakingTransfer", rename_all = "camelCase")]
    CStakingTransfer {
        token: String,
        amount: String,
        is_deposit: bool,
    },
    #[serde(rename_all = "camelCase")]
    BorrowLend {
        token: String,
        /// `"supply" | "withdraw" | "repay" | "borrow"`.
        operation: String,
        amount: String,
        interest_amount: String,
    },
    #[serde(rename_all = "camelCase")]
    SpotGenesis {
        token: String,
        amount: String,
    },
    #[serde(rename_all = "camelCase")]
    ActivateDexAbstraction {
        dex: String,
        token: String,
        amount: String,
    },
    #[serde(rename_all = "camelCase")]
    VaultLeaderCommission {
        user: String,
        usdc: String,
    },
    #[serde(rename_all = "camelCase")]
    Hip3LiquidatorDeposit {
        dex: String,
        amount: String,
        token: String,
    },
    #[serde(rename_all = "camelCase")]
    Hip3LiquidatorWithdraw {
        dex: String,
        amount: String,
        token: String,
    },
    #[serde(rename_all = "camelCase")]
    AccountActivationGas {
        token: String,
        amount: String,
    },
    #[serde(rename_all = "camelCase")]
    GossipPriorityGasAuction {
        token: String,
        amount: String,
    },
    #[serde(rename_all = "camelCase")]
    ReserveRequestWeight {
        weight: u64,
        usdc: String,
    },
}

/// Item returned by `userNonFundingLedgerUpdates`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserNonFundingLedgerUpdate {
    pub time: u64,
    pub hash: String,
    pub delta: UserNonFundingLedgerDelta,
}

// ============================================================
// Portfolio, Referral, Fees, Vaults & Account Types
// ============================================================

/// Portfolio history metrics for a single period (`day`, `week`, `month`, `allTime`, `perp*`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PortfolioPeriod {
    pub account_value_history: Vec<(u64, String)>,
    pub pnl_history: Vec<(u64, String)>,
    pub vlm: String,
}

/// Response for `portfolio` (array of `(period, data)` pairs).
pub type PortfolioResponse = Vec<(String, PortfolioPeriod)>;

/// Referrer info inside `ReferralResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReferredBy {
    pub referrer: String,
    pub code: String,
}

/// Per-token referral state for a referred user.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReferralUserTokenState {
    pub cum_vlm: String,
    pub cum_rewarded_fees_since_referred: String,
    pub cum_fees_rewarded_to_referrer: String,
}

/// Referred user state inside `ReferrerReadyData`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReferralStateItem {
    pub cum_vlm: String,
    pub cum_rewarded_fees_since_referred: String,
    pub cum_fees_rewarded_to_referrer: String,
    pub time_joined: u64,
    pub user: String,
    pub token_to_state: Vec<(u32, ReferralUserTokenState)>,
}

/// Data payload for `ReferrerState::Ready`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReferrerReadyData {
    pub code: String,
    pub n_referrals: u64,
    pub referral_states: Vec<ReferralStateItem>,
}

/// Data payload for `ReferrerState::NeedToTrade`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReferrerNeedToTradeData {
    pub required: String,
}

/// Referrer state machine inside `ReferralResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "camelCase")]
pub enum ReferrerState {
    #[serde(rename_all = "camelCase")]
    Ready { data: ReferrerReadyData },
    #[default]
    NeedToCreateCode,
    #[serde(rename_all = "camelCase")]
    NeedToTrade { data: ReferrerNeedToTradeData },
}

/// Reward history entry inside `ReferralResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReferralRewardHistoryItem {
    pub earned: String,
    pub vlm: String,
    pub referral_vlm: String,
    pub time: u64,
}

/// Per-token aggregate referral state inside `ReferralResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReferralTokenState {
    pub cum_vlm: String,
    pub unclaimed_rewards: String,
    pub claimed_rewards: String,
    pub builder_rewards: String,
}

/// Response for `referral`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReferralResponse {
    pub referred_by: Option<ReferredBy>,
    pub cum_vlm: String,
    pub unclaimed_rewards: String,
    pub claimed_rewards: String,
    pub builder_rewards: String,
    pub referrer_state: ReferrerState,
    pub reward_history: Vec<ReferralRewardHistoryItem>,
    pub token_to_state: Vec<(u32, ReferralTokenState)>,
}

/// Daily user volume entry inside `UserFeesResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DailyUserVlm {
    pub date: String,
    pub user_cross: String,
    pub user_add: String,
    pub exchange: String,
}

/// VIP fee tier entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VipFeeTier {
    pub ntl_cutoff: String,
    pub cross: String,
    pub add: String,
    pub spot_cross: String,
    pub spot_add: String,
}

/// Market-maker fee tier entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MmFeeTier {
    pub maker_fraction_cutoff: String,
    pub add: String,
}

/// VIP and MM fee tiers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FeeTiers {
    pub vip: Vec<VipFeeTier>,
    pub mm: Vec<MmFeeTier>,
}

/// Staking discount tier entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StakingDiscountTier {
    pub bps_of_max_supply: String,
    pub discount: String,
}

/// Fee schedule inside `UserFeesResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FeeSchedule {
    pub cross: String,
    pub add: String,
    pub spot_cross: String,
    pub spot_add: String,
    pub tiers: FeeTiers,
    pub referral_discount: String,
    pub staking_discount_tiers: Vec<StakingDiscountTier>,
}

/// Staking link relationship inside `UserFeesResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum StakingLink {
    #[serde(rename_all = "camelCase")]
    Requested { staking_user: String },
    #[serde(rename_all = "camelCase")]
    TradingUser { staking_user: String },
    #[serde(rename_all = "camelCase")]
    StakingUser { trading_user: String },
}

/// Response for `userFees`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserFeesResponse {
    pub daily_user_vlm: Vec<DailyUserVlm>,
    pub fee_schedule: FeeSchedule,
    pub user_cross_rate: String,
    pub user_add_rate: String,
    pub user_spot_cross_rate: String,
    pub user_spot_add_rate: String,
    pub active_referral_discount: String,
    pub trial: Option<Value>,
    pub fee_trial_escrow: String,
    pub next_trial_available_timestamp: Option<u64>,
    pub staking_link: Option<StakingLink>,
    pub active_staking_discount: StakingDiscountTier,
}

/// Follower state inside `VaultDetailsResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VaultFollower {
    /// Address or `"Leader"`.
    pub user: String,
    pub vault_equity: String,
    pub pnl: String,
    pub all_time_pnl: String,
    pub days_following: u64,
    pub vault_entry_time: u64,
    pub lockup_until: u64,
}

/// Response for `vaultDetails` (server returns `null` if vault does not exist).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VaultDetailsResponse {
    pub name: String,
    pub vault_address: String,
    pub leader: String,
    pub description: String,
    pub portfolio: PortfolioResponse,
    pub apr: f64,
    pub follower_state: Option<VaultFollower>,
    pub leader_fraction: f64,
    pub leader_commission: f64,
    pub followers: Vec<VaultFollower>,
    pub max_distributable: f64,
    pub max_withdrawable: f64,
    pub is_closed: bool,
    pub relationship: VaultRelationship,
    pub allow_deposits: bool,
    pub always_close_on_withdraw: bool,
}

/// Item returned by `vaultSummaries`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VaultSummary {
    pub name: String,
    pub vault_address: String,
    pub leader: String,
    pub tvl: String,
    pub is_closed: bool,
    pub relationship: VaultRelationship,
    pub create_time_millis: u64,
}

/// Item returned by `leadingVaults`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LeadingVault {
    pub address: String,
    pub name: String,
}

/// Item returned by `userVaultEquities`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserVaultEquity {
    pub vault_address: String,
    pub equity: String,
    pub locked_until_timestamp: u64,
}

/// Response for `webData2`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WebData2Response {
    pub clearinghouse_state: ClearinghouseStateResponse,
    pub leading_vaults: Vec<LeadingVault>,
    pub total_vault_equity: String,
    pub open_orders: Vec<FrontendOpenOrder>,
    pub agent_address: Option<String>,
    pub agent_valid_until: Option<u64>,
    pub cum_ledger: String,
    pub meta: MetaResponse,
    pub asset_ctxs: Vec<PerpAssetCtx>,
    pub server_time: u64,
    pub is_vault: bool,
    pub user: String,
    pub twap_states: Vec<(u64, TwapState)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spot_state: Option<SpotClearinghouseStateResponse>,
    pub spot_asset_ctxs: Vec<SpotAssetCtx>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opt_out_of_spot_dusting: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub perps_at_open_interest_cap: Option<Vec<String>>,
}

// ============================================================
// Order Status, User Role, Perp DEX & Misc Response Types
// ============================================================

/// Historical order item (also used inside `OrderStatusResponse::Order`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoricalOrder {
    pub order: FrontendOpenOrder,
    pub status: OrderProcessingStatus,
    pub status_timestamp: u64,
}

/// Response for `orderStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum OrderStatusResponse {
    #[serde(rename_all = "camelCase")]
    Order { order: Box<HistoricalOrder> },
    UnknownOid,
}

/// Agent role data inside `UserRoleResponse::Agent`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserRoleAgentData {
    pub user: String,
}

/// Sub-account role data inside `UserRoleResponse::SubAccount`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserRoleSubAccountData {
    pub master: String,
}

/// Response for `userRole`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "camelCase")]
pub enum UserRoleResponse {
    Missing,
    User,
    Vault,
    #[serde(rename_all = "camelCase")]
    Agent {
        data: UserRoleAgentData,
    },
    #[serde(rename_all = "camelCase")]
    SubAccount {
        data: UserRoleSubAccountData,
    },
}

/// Response for `exchangeStatus`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExchangeStatusResponse {
    pub time: u64,
    pub special_statuses: Option<String>,
}

/// Item returned by `extraAgents`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtraAgent {
    pub address: String,
    pub name: String,
    pub valid_until: Option<u64>,
}

/// Item returned by `fundingHistory`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FundingHistoryItem {
    pub coin: String,
    pub funding_rate: String,
    pub premium: String,
    pub time: u64,
}

/// Response for `legalCheck`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LegalCheckResponse {
    pub accepted_terms: bool,
    pub user_allowed: bool,
    /// `"n" | "a" | "o" | "u"`.
    pub restrictions: String,
}

/// Isolated asset reference inside `LiquidatablePositionIndex`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LiquidatableIsolatedAsset {
    pub asset: u32,
}

/// Position index inside `LiquidatablePosition`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LiquidatablePositionIndex {
    Isolated { isolated: LiquidatableIsolatedAsset },
    Other(Value),
}

impl Default for LiquidatablePositionIndex {
    fn default() -> Self {
        Self::Other(Value::Null)
    }
}

/// Item returned by `liquidatable`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LiquidatablePosition {
    pub user: String,
    pub position_index: LiquidatablePositionIndex,
    pub margin_available: [f64; 2],
}

/// Response for `perpAnnotation` (server returns `null` when absent).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PerpAnnotation {
    pub category: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords: Option<Vec<String>>,
}

/// Concise annotation payload inside `perpConciseAnnotations`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PerpConciseAnnotation {
    pub category: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords: Option<Vec<String>>,
}

/// Response for `perpDeployAuctionStatus` and `spotPairDeployAuctionStatus`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PerpDeployAuctionStatusResponse {
    pub current_gas: Option<String>,
    pub duration_seconds: u64,
    pub end_gas: Option<String>,
    pub start_gas: String,
    pub start_time_seconds: u64,
}

/// Response for `perpDexLimits` (server returns `null` for default dex / unknown dex).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PerpDexLimitsResponse {
    pub total_oi_cap: String,
    pub oi_sz_cap_per_perp: String,
    pub max_transfer_ntl: String,
    pub coin_to_oi_cap: Vec<(String, String)>,
}

/// Sub-deployer permission entry inside `PerpDex.sub_deployers`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PerpDexSubDeployerFunction {
    Named(String),
    Hip3Star {
        #[serde(rename = "hip3Star")]
        hip3_star: String,
    },
    Other(Value),
}

/// HIP-3 builder-deployed perpetual DEX descriptor inside `perpDexs`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PerpDex {
    pub name: String,
    pub full_name: String,
    pub deployer: String,
    pub oracle_updater: Option<String>,
    pub fee_recipient: Option<String>,
    pub asset_to_streaming_oi_cap: Vec<(String, String)>,
    pub sub_deployers: Vec<(PerpDexSubDeployerFunction, Vec<String>)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployer_fee_scale: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_deployer_fee_scale_change_time: Option<String>,
    pub asset_to_funding_multiplier: Vec<(String, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_to_funding_clamp: Option<Vec<(String, String)>>,
    pub asset_to_funding_interest_rate: Vec<(String, String)>,
    /// Per-asset funding premium formula (`"s"` = impact spread, `"m"` = impact mid).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_to_funding_premium_formula: Option<Vec<(String, String)>>,
    /// Per-asset external perp price bound (`None` = default bound).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_to_external_perp_px_bound: Option<Vec<(String, Option<String>)>>,
}

/// Response for `perpDexStatus`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PerpDexStatusResponse {
    pub total_net_deposit: String,
}

/// Venue funding prediction entry inside `PredictedFundingsResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PredictedFundingData {
    pub funding_rate: String,
    pub next_funding_time: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub funding_interval_hours: Option<u32>,
}

/// Response for `predictedFundings`.
pub type PredictedFundingsResponse = Vec<(String, Vec<(String, Option<PredictedFundingData>)>)>;

/// Response for `preTransferCheck`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PreTransferCheckResponse {
    pub fee: String,
    pub is_sanctioned: bool,
    pub user_exists: bool,
    pub user_has_sent_tx: bool,
}

/// Item returned by `recentTrades`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecentTrade {
    pub coin: String,
    /// `"B"` or `"A"`.
    pub side: String,
    pub px: String,
    pub sz: String,
    pub time: u64,
    pub hash: String,
    pub tid: u64,
    /// `[buyer, seller]`.
    pub users: [String; 2],
}

/// Sub-account entry returned by `subAccounts`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubAccount {
    pub name: String,
    pub sub_account_user: String,
    pub master: String,
    pub clearinghouse_state: ClearinghouseStateResponse,
    pub spot_state: SpotClearinghouseStateResponse,
}

/// Account abstraction mode returned by `userAbstraction` and `subAccounts2`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UserAbstraction {
    UnifiedAccount,
    PortfolioMargin,
    Disabled,
    Default,
    DexAbstraction,
}

/// Alias matching the TS `UserAbstractionResponse` name.
pub type UserAbstractionResponse = UserAbstraction;

/// Sub-account v2 entry returned by `subAccounts2` / `subAccountsV2`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubAccountV2 {
    pub name: String,
    pub sub_account_user: String,
    pub master: String,
    pub dex_to_clearinghouse_state: Vec<(String, ClearinghouseStateResponse)>,
    pub spot_state: SpotClearinghouseStateResponse,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abstraction: Option<UserAbstraction>,
}

/// Status inside `TwapHistoryItem`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum TwapHistoryStatus {
    Finished,
    Activated,
    Terminated,
    WaitingForTrigger,
    Stopped,
    #[serde(rename_all = "camelCase")]
    Error { description: String },
}

/// Item returned by `twapHistory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TwapHistoryItem {
    pub time: u64,
    pub state: TwapState,
    pub status: TwapHistoryStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub twap_id: Option<u64>,
}

/// Response for `usdcRouting`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsdcRoutingResponse {
    /// `"bridge"` or `"cctp"`.
    pub deposit_route: String,
    /// `"bridge"` or `"cctp"`.
    pub withdrawal_route: String,
}

/// Funding delta inside `UserFundingItem`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserFundingDelta {
    #[serde(rename = "type")]
    pub delta_type: String,
    pub coin: String,
    pub usdc: String,
    pub szi: String,
    pub funding_rate: String,
    pub n_samples: Option<u64>,
}

/// Item returned by `userFunding`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserFundingItem {
    pub time: u64,
    pub hash: String,
    pub delta: UserFundingDelta,
}

/// Response for `userRateLimit`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserRateLimitResponse {
    pub cum_vlm: String,
    pub n_requests_used: u64,
    pub n_requests_cap: u64,
    pub n_requests_surplus: u64,
}

/// Per-dex star state inside `UserStarStateResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserStarDexState {
    pub is_reduce_only: bool,
    pub is_backstop_liquidator_deposit_allowed: bool,
}

/// Response for `userStarState` (server returns `null` for users restricted from trading HIP-3* assets).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserStarStateResponse {
    pub dex_to_state: Vec<(String, Option<UserStarDexState>)>,
}

/// Response for `userToMultiSigSigners` (server returns `null` when not a multi-sig).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserToMultiSigSignersResponse {
    pub authorized_users: Vec<String>,
    pub threshold: u64,
}

/// Item returned by `userTwapSliceFills` and `userTwapSliceFillsByTime`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserTwapSliceFill {
    pub fill: UserFill,
    pub twap_id: u64,
}

/// Response type alias for `allMids`.
pub type AllMidsResponse = HashMap<String, String>;

/// Response type alias for `gossipPriorityAuctionStatus`.
pub type GossipPriorityAuctionStatusResponse =
    (Vec<Option<String>>, Vec<PerpDeployAuctionStatusResponse>);

// ============================================================
// Request Parameter Structs
// ============================================================

/// Parameters for `activeAssetData`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveAssetDataParams {
    pub coin: String,
    pub user: String,
}

/// Parameters for `allMids`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllMidsParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex: Option<String>,
}

/// Parameters for `approvedBuilders`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovedBuildersParams {
    pub user: String,
}

/// Parameters for `borrowLendReserveState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BorrowLendReserveStateParams {
    pub token: u64,
}

/// Parameters for `borrowLendUserState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BorrowLendUserStateParams {
    pub user: String,
}

/// Parameters for `candleSnapshot` / `candleSnapshotAll` / `candleSnapshotPages`.
/// Note: on the wire, `InfoClient` wraps these inside `{ "type": "candleSnapshot", "req": { ... } }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandleSnapshotParams {
    pub coin: String,
    pub interval: CandleInterval,
    pub start_time: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_time: Option<u64>,
}

/// Parameters for `clearinghouseState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearinghouseStateParams {
    pub user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex: Option<String>,
}

/// Parameters for `delegations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegationsParams {
    pub user: String,
}

/// Parameters for `delegatorHistory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegatorHistoryParams {
    pub user: String,
}

/// Parameters for `delegatorRewards`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegatorRewardsParams {
    pub user: String,
}

/// Parameters for `delegatorSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegatorSummaryParams {
    pub user: String,
}

/// Parameters for `extraAgents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtraAgentsParams {
    pub user: String,
}

/// Parameters for `frontendOpenOrders`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontendOpenOrdersParams {
    pub user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex: Option<String>,
}

/// Parameters for `fundingHistory` / `fundingHistoryAll` / `fundingHistoryPages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FundingHistoryParams {
    pub coin: String,
    pub start_time: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_time: Option<u64>,
}

/// Parameters for `historicalOrders`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoricalOrdersParams {
    pub user: String,
}

/// Parameters for `isVip`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IsVipParams {
    pub user: String,
}

/// Parameters for `l2Book`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct L2BookParams {
    pub coin: String,
    /// Significant figures aggregation (`2 | 3 | 4 | 5`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n_sig_figs: Option<u8>,
    /// Mantissa aggregation (`2 | 5`, only valid with `n_sig_figs = 5`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mantissa: Option<u8>,
}

/// Parameters for `leadingVaults`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadingVaultsParams {
    pub user: String,
}

/// Parameters for `legalCheck`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegalCheckParams {
    pub user: String,
}

/// Parameters for `marginTable`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarginTableParams {
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex: Option<String>,
}

/// Parameters for `maxBuilderFee`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaxBuilderFeeParams {
    pub user: String,
    pub builder: String,
}

/// Parameters for `meta`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetaParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex: Option<String>,
}

/// Parameters for `metaAndAssetCtxs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetaAndAssetCtxsParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex: Option<String>,
}

/// Parameters for `openOrders`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenOrdersParams {
    pub user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex: Option<String>,
}

/// Parameters for `orderStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderStatusParams {
    pub user: String,
    pub oid: OidOrCloid,
}

/// Parameters for `outcomeDeployerLimits`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeDeployerLimitsParams {
    pub venue: String,
}

/// Parameters for `perpAnnotation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerpAnnotationParams {
    pub coin: String,
}

/// Parameters for `perpDexLimits`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerpDexLimitsParams {
    pub dex: String,
}

/// Parameters for `perpDexStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerpDexStatusParams {
    pub dex: String,
}

/// Parameters for `perpsAtOpenInterestCap`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerpsAtOpenInterestCapParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex: Option<String>,
}

/// Parameters for `portfolio`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioParams {
    pub user: String,
}

/// Parameters for `preTransferCheck`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreTransferCheckParams {
    pub user: String,
    pub source: String,
}

/// Parameters for `recentTrades`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentTradesParams {
    pub coin: String,
}

/// Parameters for `referral`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferralParams {
    pub user: String,
}

/// Parameters for `settledOutcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettledOutcomeParams {
    pub outcome: u64,
}

/// Parameters for `spotClearinghouseState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotClearinghouseStateParams {
    pub user: String,
}

/// Parameters for `spotDeployState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotDeployStateParams {
    pub user: String,
}

/// Parameters for `subAccounts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubAccountsParams {
    pub user: String,
}

/// Parameters for `subAccounts2` / `subAccountsV2`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubAccounts2Params {
    pub user: String,
}

/// Alias for `SubAccounts2Params`.
pub type SubAccountsV2Params = SubAccounts2Params;

/// Parameters for `tokenDetails`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenDetailsParams {
    /// 34-character `0x`-prefixed token ID hex string.
    pub token_id: String,
}

/// Parameters for `twapHistory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TwapHistoryParams {
    pub user: String,
}

/// Parameters for `userAbstraction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserAbstractionParams {
    pub user: String,
}

/// Parameters for `userBorrowLendInterest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserBorrowLendInterestParams {
    pub user: String,
    pub start_time: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_time: Option<u64>,
}

/// Parameters for `userDexAbstraction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserDexAbstractionParams {
    pub user: String,
}

/// Parameters for `userFees`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserFeesParams {
    pub user: String,
}

/// Parameters for `userFills`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserFillsParams {
    pub user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aggregate_by_time: Option<bool>,
}

/// Parameters for `userFillsByTime` / `userFillsByTimeAll` / `userFillsByTimePages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserFillsByTimeParams {
    pub user: String,
    pub start_time: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_time: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aggregate_by_time: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reversed: Option<bool>,
}

/// Parameters for `userFunding`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserFundingParams {
    pub user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_time: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_time: Option<u64>,
}

/// Parameters for `userNonFundingLedgerUpdates`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserNonFundingLedgerUpdatesParams {
    pub user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_time: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_time: Option<u64>,
}

/// Parameters for `userNonFundingLedgerUpdatesAll` and `userNonFundingLedgerUpdatesPages`
/// (`start_time` is required for forward pagination).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserNonFundingLedgerUpdatesAllParams {
    pub user: String,
    pub start_time: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_time: Option<u64>,
}

/// Alias for `UserNonFundingLedgerUpdatesAllParams`.
pub type UserNonFundingLedgerUpdatesPagesParams = UserNonFundingLedgerUpdatesAllParams;

/// Parameters for `userRateLimit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserRateLimitParams {
    pub user: String,
}

/// Parameters for `userRole`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserRoleParams {
    pub user: String,
}

/// Parameters for `userStarState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserStarStateParams {
    pub user: String,
}

/// Parameters for `userToMultiSigSigners`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserToMultiSigSignersParams {
    pub user: String,
}

/// Parameters for `userTwapSliceFills`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserTwapSliceFillsParams {
    pub user: String,
}

/// Parameters for `userTwapSliceFillsByTime` / `userTwapSliceFillsByTimeAll` / `userTwapSliceFillsByTimePages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserTwapSliceFillsByTimeParams {
    pub user: String,
    pub start_time: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_time: Option<u64>,
}

/// Parameters for `userVaultEquities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserVaultEquitiesParams {
    pub user: String,
}

/// Parameters for `vaultDetails`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultDetailsParams {
    pub vault_address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

/// Parameters for `webData2`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebData2Params {
    pub user: String,
}

// ============================================================
// Ergonomic `From` Implementations for Single-Key Param Structs
// ============================================================

macro_rules! impl_from_str_user {
    ($($ty:ident),* $(,)?) => {
        $(
            impl From<&str> for $ty {
                #[inline]
                fn from(user: &str) -> Self {
                    Self { user: user.to_owned() }
                }
            }
            impl From<String> for $ty {
                #[inline]
                fn from(user: String) -> Self {
                    Self { user }
                }
            }
            impl From<&String> for $ty {
                #[inline]
                fn from(user: &String) -> Self {
                    Self { user: user.clone() }
                }
            }
        )*
    };
}

impl_from_str_user!(
    ApprovedBuildersParams,
    BorrowLendUserStateParams,
    DelegationsParams,
    DelegatorHistoryParams,
    DelegatorRewardsParams,
    DelegatorSummaryParams,
    ExtraAgentsParams,
    HistoricalOrdersParams,
    IsVipParams,
    LeadingVaultsParams,
    LegalCheckParams,
    PortfolioParams,
    ReferralParams,
    SpotClearinghouseStateParams,
    SpotDeployStateParams,
    SubAccountsParams,
    SubAccounts2Params,
    TwapHistoryParams,
    UserAbstractionParams,
    UserDexAbstractionParams,
    UserFeesParams,
    UserRateLimitParams,
    UserRoleParams,
    UserStarStateParams,
    UserToMultiSigSignersParams,
    UserTwapSliceFillsParams,
    UserVaultEquitiesParams,
    WebData2Params,
);

macro_rules! impl_from_str_field {
    ($ty:ident, $field:ident $(, $opt:ident)*) => {
        impl From<&str> for $ty {
            #[inline]
            fn from(val: &str) -> Self {
                Self {
                    $field: val.to_owned(),
                    $($opt: None,)*
                }
            }
        }
        impl From<String> for $ty {
            #[inline]
            fn from(val: String) -> Self {
                Self {
                    $field: val,
                    $($opt: None,)*
                }
            }
        }
        impl From<&String> for $ty {
            #[inline]
            fn from(val: &String) -> Self {
                Self {
                    $field: val.clone(),
                    $($opt: None,)*
                }
            }
        }
    };
}

impl_from_str_field!(ClearinghouseStateParams, user, dex);
impl_from_str_field!(FrontendOpenOrdersParams, user, dex);
impl_from_str_field!(OpenOrdersParams, user, dex);
impl_from_str_field!(L2BookParams, coin, n_sig_figs, mantissa);
impl_from_str_field!(OutcomeDeployerLimitsParams, venue);
impl_from_str_field!(PerpAnnotationParams, coin);
impl_from_str_field!(PerpDexLimitsParams, dex);
impl_from_str_field!(PerpDexStatusParams, dex);
impl_from_str_field!(RecentTradesParams, coin);
impl_from_str_field!(TokenDetailsParams, token_id);
impl_from_str_field!(UserFillsParams, user, aggregate_by_time);
impl_from_str_field!(UserFundingParams, user, start_time, end_time);
impl_from_str_field!(UserNonFundingLedgerUpdatesParams, user, start_time, end_time);
impl_from_str_field!(VaultDetailsParams, vault_address, user);

impl From<u64> for BorrowLendReserveStateParams {
    #[inline]
    fn from(token: u64) -> Self {
        Self { token }
    }
}

impl From<u64> for MarginTableParams {
    #[inline]
    fn from(id: u64) -> Self {
        Self { id, dex: None }
    }
}

impl From<u64> for SettledOutcomeParams {
    #[inline]
    fn from(outcome: u64) -> Self {
        Self { outcome }
    }
}
