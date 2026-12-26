//! Request parameter and event types for all 31 Hyperliquid WebSocket Subscription channels.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fmt;

// ============================================================================
// Validation helpers
// ============================================================================

/// All 14 candlestick intervals supported by Hyperliquid.
pub const VALID_CANDLE_INTERVALS: [&str; 14] = [
    "1m", "3m", "5m", "15m", "30m", "1h", "2h", "4h", "8h", "12h", "1d", "3d", "1w", "1M",
];

/// Returns `true` when `interval` is one of the 14 supported candle intervals.
#[inline]
pub fn is_valid_candle_interval(interval: &str) -> bool {
    VALID_CANDLE_INTERVALS.contains(&interval)
}

/// Returns `true` when `n` is a valid `nSigFigs` / `s` aggregation value (`2 | 3 | 4 | 5`).
#[inline]
pub const fn is_valid_n_sig_figs(n: u8) -> bool {
    matches!(n, 2 | 3 | 4 | 5)
}

/// Returns `true` when `m` is a valid `mantissa` / `m` aggregation value (`2 | 5`).
#[inline]
pub const fn is_valid_mantissa(m: u8) -> bool {
    matches!(m, 2 | 5)
}

// ============================================================================
// Shared Domain Types (decoupled from `api::info::types`)
// ============================================================================

/// Order book price level (`px`, `sz`, `n`) used by `bbo`, `l2`, and `l2Book`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct L2Level {
    /// Price.
    pub px: String,
    /// Total size at this level.
    pub sz: String,
    /// Number of individual orders.
    pub n: u64,
}

/// Perpetual asset context (`PerpAssetCtx`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PerpAssetCtx {
    /// Previous day's closing price.
    pub prev_day_px: String,
    /// Daily notional volume.
    pub day_ntl_vlm: String,
    /// Mark price.
    pub mark_px: String,
    /// Mid price.
    pub mid_px: Option<String>,
    /// Funding rate.
    pub funding: String,
    /// Total open interest.
    pub open_interest: String,
    /// Premium price.
    pub premium: Option<String>,
    /// Oracle price.
    pub oracle_px: String,
    /// Impact prices `[bid, ask]`.
    pub impact_pxs: Option<[String; 2]>,
    /// Daily volume in base currency.
    pub day_base_vlm: String,
}

/// Spot asset context (`SpotAssetCtx`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotAssetCtx {
    /// Previous day's closing price.
    pub prev_day_px: String,
    /// Daily notional volume.
    pub day_ntl_vlm: String,
    /// Mark price.
    pub mark_px: String,
    /// Mid price.
    pub mid_px: Option<String>,
    /// Circulating supply.
    pub circulating_supply: String,
    /// Asset symbol (e.g., `@1`).
    pub coin: String,
    /// Total supply.
    pub total_supply: String,
    /// Daily volume in base currency.
    pub day_base_vlm: String,
}

/// Leverage configuration (`isolated` or `cross`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Leverage {
    #[serde(rename_all = "camelCase")]
    Isolated {
        value: u32,
        #[serde(default)]
        raw_usd: String,
    },
    Cross {
        value: u32,
    },
}

impl<'de> Deserialize<'de> for Leverage {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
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
            fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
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
            fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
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
            fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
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
                    fn visit_some<D: Deserializer<'de>>(
                        self,
                        d: D,
                    ) -> std::result::Result<Self::Value, D::Error> {
                        d.deserialize_any(self)
                    }
                    #[inline]
                    fn visit_newtype_struct<D: Deserializer<'de>>(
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
                        RawUsdState::Absent => Ok(Leverage::Isolated {
                            value,
                            raw_usd: String::new(),
                        }),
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
        Self::Cross { value: 0 }
    }
}

/// Account margin summary.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MarginSummary {
    pub account_value: String,
    pub total_ntl_pos: String,
    pub total_raw_usd: String,
    pub total_margin_used: String,
}

/// Cumulative funding breakdown for a position.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CumFunding {
    pub all_time: String,
    pub since_open: String,
    pub since_change: String,
}

/// Perpetual position details.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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

/// Tagged asset position wrapper (`type: "oneWay"`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AssetPosition {
    #[serde(rename = "type")]
    pub position_type: String,
    pub position: Position,
}

/// Account summary for perpetual trading (`ClearinghouseStateResponse`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClearinghouseState {
    pub margin_summary: MarginSummary,
    pub cross_margin_summary: MarginSummary,
    pub cross_maintenance_margin_used: String,
    pub withdrawable: String,
    pub asset_positions: Vec<AssetPosition>,
    pub time: u64,
}

/// Open order (`OpenOrder`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OpenOrder {
    pub coin: String,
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

/// Open order with additional frontend display information (`FrontendOpenOrder`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FrontendOpenOrder {
    pub coin: String,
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

/// Order processing status covering all 32 Hyperliquid statuses plus forward-compatible `Unknown`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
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
    /// Forward-compatible catch-all for statuses introduced by the server.
    Unknown(String),
}

impl Default for OrderProcessingStatus {
    fn default() -> Self {
        Self::Open
    }
}

impl OrderProcessingStatus {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Open => "open",
            Self::Filled => "filled",
            Self::Canceled => "canceled",
            Self::Triggered => "triggered",
            Self::Rejected => "rejected",
            Self::MarginCanceled => "marginCanceled",
            Self::VaultWithdrawalCanceled => "vaultWithdrawalCanceled",
            Self::OpenInterestCapCanceled => "openInterestCapCanceled",
            Self::SelfTradeCanceled => "selfTradeCanceled",
            Self::ReduceOnlyCanceled => "reduceOnlyCanceled",
            Self::SiblingFilledCanceled => "siblingFilledCanceled",
            Self::DelistedCanceled => "delistedCanceled",
            Self::LiquidatedCanceled => "liquidatedCanceled",
            Self::OutcomeSettledCanceled => "outcomeSettledCanceled",
            Self::ScheduledCancel => "scheduledCancel",
            Self::InternalCancel => "internalCancel",
            Self::TickRejected => "tickRejected",
            Self::MinTradeNtlRejected => "minTradeNtlRejected",
            Self::PerpMarginRejected => "perpMarginRejected",
            Self::ReduceOnlyRejected => "reduceOnlyRejected",
            Self::BadAloPxRejected => "badAloPxRejected",
            Self::IocCancelRejected => "iocCancelRejected",
            Self::BadTriggerPxRejected => "badTriggerPxRejected",
            Self::MarketOrderNoLiquidityRejected => "marketOrderNoLiquidityRejected",
            Self::PositionIncreaseAtOpenInterestCapRejected => {
                "positionIncreaseAtOpenInterestCapRejected"
            }
            Self::PositionFlipAtOpenInterestCapRejected => "positionFlipAtOpenInterestCapRejected",
            Self::TooAggressiveAtOpenInterestCapRejected => {
                "tooAggressiveAtOpenInterestCapRejected"
            }
            Self::OpenInterestIncreaseRejected => "openInterestIncreaseRejected",
            Self::InsufficientSpotBalanceRejected => "insufficientSpotBalanceRejected",
            Self::OracleRejected => "oracleRejected",
            Self::PerpMaxPositionRejected => "perpMaxPositionRejected",
            Self::TooManyOpenOrdersRejected => "tooManyOpenOrdersRejected",
            Self::Unknown(s) => s.as_str(),
        }
    }

    pub fn from_wire(s: &str) -> Self {
        match s {
            "open" => Self::Open,
            "filled" => Self::Filled,
            "canceled" => Self::Canceled,
            "triggered" => Self::Triggered,
            "rejected" => Self::Rejected,
            "marginCanceled" => Self::MarginCanceled,
            "vaultWithdrawalCanceled" => Self::VaultWithdrawalCanceled,
            "openInterestCapCanceled" => Self::OpenInterestCapCanceled,
            "selfTradeCanceled" => Self::SelfTradeCanceled,
            "reduceOnlyCanceled" => Self::ReduceOnlyCanceled,
            "siblingFilledCanceled" => Self::SiblingFilledCanceled,
            "delistedCanceled" => Self::DelistedCanceled,
            "liquidatedCanceled" => Self::LiquidatedCanceled,
            "outcomeSettledCanceled" => Self::OutcomeSettledCanceled,
            "scheduledCancel" => Self::ScheduledCancel,
            "internalCancel" => Self::InternalCancel,
            "tickRejected" => Self::TickRejected,
            "minTradeNtlRejected" => Self::MinTradeNtlRejected,
            "perpMarginRejected" => Self::PerpMarginRejected,
            "reduceOnlyRejected" => Self::ReduceOnlyRejected,
            "badAloPxRejected" => Self::BadAloPxRejected,
            "iocCancelRejected" => Self::IocCancelRejected,
            "badTriggerPxRejected" => Self::BadTriggerPxRejected,
            "marketOrderNoLiquidityRejected" => Self::MarketOrderNoLiquidityRejected,
            "positionIncreaseAtOpenInterestCapRejected" => {
                Self::PositionIncreaseAtOpenInterestCapRejected
            }
            "positionFlipAtOpenInterestCapRejected" => Self::PositionFlipAtOpenInterestCapRejected,
            "tooAggressiveAtOpenInterestCapRejected" => {
                Self::TooAggressiveAtOpenInterestCapRejected
            }
            "openInterestIncreaseRejected" => Self::OpenInterestIncreaseRejected,
            "insufficientSpotBalanceRejected" => Self::InsufficientSpotBalanceRejected,
            "oracleRejected" => Self::OracleRejected,
            "perpMaxPositionRejected" => Self::PerpMaxPositionRejected,
            "tooManyOpenOrdersRejected" => Self::TooManyOpenOrdersRejected,
            other => Self::Unknown(other.to_owned()),
        }
    }
}

impl fmt::Display for OrderProcessingStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq<&str> for OrderProcessingStatus {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl Serialize for OrderProcessingStatus {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for OrderProcessingStatus {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(Self::from_wire(&s))
    }
}

/// Optional TWAP trigger configuration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TwapTrigger {
    pub px: String,
    pub above: bool,
}

/// TWAP order state (`TwapState`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TwapState {
    pub coin: String,
    pub executed_ntl: String,
    pub executed_sz: String,
    pub minutes: u64,
    pub randomize: bool,
    pub reduce_only: bool,
    pub side: String,
    pub sz: String,
    pub timestamp: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<TwapTrigger>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_px: Option<String>,
    pub user: String,
}

/// TWAP order status (`finished`, `activated`, `terminated`, `waitingForTrigger`, `stopped`, `error`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TwapStatus {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// TWAP history entry (`TwapHistoryResponse[i]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TwapHistoryItem {
    pub time: u64,
    pub state: TwapState,
    pub status: TwapStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub twap_id: Option<u64>,
}

/// Liquidation metadata attached to a user fill.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FillLiquidation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub liquidated_user: Option<String>,
    pub mark_px: String,
    pub method: String,
}

/// User trade fill (`UserFill` + optional `cloid` / `liquidation`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserFill {
    pub coin: String,
    pub px: String,
    pub sz: String,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub liquidation: Option<FillLiquidation>,
}

/// TWAP slice fill entry (`UserTwapSliceFillsResponse[i]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TwapSliceFill {
    pub fill: UserFill,
    pub twap_id: u64,
}

/// Spot token or outcome market balance (`SpotClearinghouseStateResponse.balances[i]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotBalance {
    pub coin: String,
    /// Present for standard spot tokens; absent for prediction outcome balances (`+N` / `oN`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<u64>,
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

/// Escrowed EVM token balance.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EvmEscrow {
    pub coin: String,
    pub token: u64,
    pub total: String,
}

/// Spot clearinghouse state (`SpotClearinghouseStateResponse`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotClearinghouseState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portfolio_margin_enabled: Option<bool>,
    pub balances: Vec<SpotBalance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evm_escrows: Option<Vec<EvmEscrow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portfolio_margin_ratio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_to_portfolio_borrow_ratio: Option<Vec<(u64, String)>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_to_portfolio_supply_ratio: Option<Vec<(u64, String)>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_to_available_after_maintenance: Option<Vec<(u64, String)>>,
}

/// Single trade in `trades` subscription stream (`WsTrade`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WsTrade {
    pub coin: String,
    pub side: String,
    pub px: String,
    pub sz: String,
    pub time: u64,
    pub hash: String,
    pub tid: u64,
    /// `[buyer, seller]` addresses involved in the trade.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub users: Option<[String; 2]>,
}

/// User funding update entry (shared by `userFundings` and `userEvents.funding`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserFunding {
    pub time: u64,
    pub coin: String,
    pub usdc: String,
    pub szi: String,
    pub funding_rate: String,
    pub n_samples: Option<u64>,
}

/// User liquidation event details (`userEvents.liquidation`, snake_case on the wire).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserLiquidation {
    pub lid: u64,
    pub liquidator: String,
    pub liquidated_user: String,
    pub liquidated_ntl_pos: String,
    pub liquidated_account_value: String,
}

/// Non-user initiated order cancellation (`userEvents.nonUserCancel[i]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NonUserCancel {
    pub coin: String,
    pub oid: u64,
}

/// Liquidated position entry inside a `liquidation` ledger delta.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LiquidatedPosition {
    pub coin: String,
    pub szi: String,
}

/// Non-funding ledger update delta (all 19 known variants + forward-compatible `Unknown`).
#[derive(Debug, Clone, PartialEq)]
pub enum LedgerDelta {
    AccountClassTransfer {
        usdc: String,
        to_perp: bool,
    },
    Deposit {
        usdc: String,
    },
    InternalTransfer {
        usdc: String,
        user: String,
        destination: String,
        fee: String,
    },
    Liquidation {
        liquidated_ntl_pos: String,
        account_value: String,
        leverage_type: String,
        liquidated_positions: Vec<LiquidatedPosition>,
    },
    RewardsClaim {
        amount: String,
        token: String,
    },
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
    SubAccountTransfer {
        usdc: String,
        user: String,
        destination: String,
    },
    VaultCreate {
        vault: String,
        usdc: String,
        fee: String,
    },
    VaultDeposit {
        vault: String,
        usdc: String,
    },
    VaultDistribution {
        vault: String,
        usdc: String,
    },
    VaultWithdraw {
        vault: String,
        user: String,
        requested_usd: String,
        commission: String,
        closing_cost: String,
        basis: String,
        net_withdrawn_usd: String,
    },
    Withdraw {
        usdc: String,
        nonce: u64,
        fee: String,
    },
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
    DeployGasAuction {
        token: String,
        amount: String,
    },
    CStakingTransfer {
        token: String,
        amount: String,
        is_deposit: bool,
    },
    BorrowLend {
        token: String,
        operation: String,
        amount: String,
        interest_amount: String,
    },
    SpotGenesis {
        token: String,
        amount: String,
    },
    ActivateDexAbstraction {
        dex: String,
        token: String,
        amount: String,
    },
    VaultLeaderCommission {
        user: String,
        usdc: String,
    },
    Hip3LiquidatorDeposit {
        dex: String,
        amount: String,
        token: String,
    },
    Hip3LiquidatorWithdraw {
        dex: String,
        amount: String,
        token: String,
    },
    AccountActivationGas {
        token: String,
        amount: String,
    },
    GossipPriorityGasAuction {
        token: String,
        amount: String,
    },
    ReserveRequestWeight {
        weight: u64,
        usdc: String,
    },
    /// Forward-compatible catch-all for ledger delta variants added server-side.
    Unknown(Value),
}

impl Default for LedgerDelta {
    fn default() -> Self {
        Self::Unknown(Value::Null)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum KnownLedgerDelta {
    #[serde(rename_all = "camelCase")]
    AccountClassTransfer {
        #[serde(default)]
        usdc: String,
        #[serde(default)]
        to_perp: bool,
    },
    #[serde(rename_all = "camelCase")]
    Deposit {
        #[serde(default)]
        usdc: String,
    },
    #[serde(rename_all = "camelCase")]
    InternalTransfer {
        #[serde(default)]
        usdc: String,
        #[serde(default)]
        user: String,
        #[serde(default)]
        destination: String,
        #[serde(default)]
        fee: String,
    },
    #[serde(rename_all = "camelCase")]
    Liquidation {
        #[serde(default)]
        liquidated_ntl_pos: String,
        #[serde(default)]
        account_value: String,
        #[serde(default)]
        leverage_type: String,
        #[serde(default)]
        liquidated_positions: Vec<LiquidatedPosition>,
    },
    #[serde(rename_all = "camelCase")]
    RewardsClaim {
        #[serde(default)]
        amount: String,
        #[serde(default)]
        token: String,
    },
    #[serde(rename_all = "camelCase")]
    SpotTransfer {
        #[serde(default)]
        token: String,
        #[serde(default)]
        amount: String,
        #[serde(default)]
        usdc_value: String,
        #[serde(default)]
        user: String,
        #[serde(default)]
        destination: String,
        #[serde(default)]
        fee: String,
        #[serde(default)]
        native_token_fee: String,
        #[serde(default)]
        nonce: Option<u64>,
        #[serde(default)]
        fee_token: String,
    },
    #[serde(rename_all = "camelCase")]
    SubAccountTransfer {
        #[serde(default)]
        usdc: String,
        #[serde(default)]
        user: String,
        #[serde(default)]
        destination: String,
    },
    #[serde(rename_all = "camelCase")]
    VaultCreate {
        #[serde(default)]
        vault: String,
        #[serde(default)]
        usdc: String,
        #[serde(default)]
        fee: String,
    },
    #[serde(rename_all = "camelCase")]
    VaultDeposit {
        #[serde(default)]
        vault: String,
        #[serde(default)]
        usdc: String,
    },
    #[serde(rename_all = "camelCase")]
    VaultDistribution {
        #[serde(default)]
        vault: String,
        #[serde(default)]
        usdc: String,
    },
    #[serde(rename_all = "camelCase")]
    VaultWithdraw {
        #[serde(default)]
        vault: String,
        #[serde(default)]
        user: String,
        #[serde(default)]
        requested_usd: String,
        #[serde(default)]
        commission: String,
        #[serde(default)]
        closing_cost: String,
        #[serde(default)]
        basis: String,
        #[serde(default)]
        net_withdrawn_usd: String,
    },
    #[serde(rename_all = "camelCase")]
    Withdraw {
        #[serde(default)]
        usdc: String,
        #[serde(default)]
        nonce: u64,
        #[serde(default)]
        fee: String,
    },
    #[serde(rename_all = "camelCase")]
    Send {
        #[serde(default)]
        user: String,
        #[serde(default)]
        destination: String,
        #[serde(default)]
        source_dex: String,
        #[serde(default)]
        destination_dex: String,
        #[serde(default)]
        token: String,
        #[serde(default)]
        amount: String,
        #[serde(default)]
        usdc_value: String,
        #[serde(default)]
        fee: String,
        #[serde(default)]
        native_token_fee: String,
        #[serde(default)]
        nonce: u64,
        #[serde(default)]
        fee_token: String,
    },
    #[serde(rename_all = "camelCase")]
    DeployGasAuction {
        #[serde(default)]
        token: String,
        #[serde(default)]
        amount: String,
    },
    #[serde(rename_all = "camelCase")]
    CStakingTransfer {
        #[serde(default)]
        token: String,
        #[serde(default)]
        amount: String,
        #[serde(default)]
        is_deposit: bool,
    },
    #[serde(rename_all = "camelCase")]
    BorrowLend {
        #[serde(default)]
        token: String,
        #[serde(default)]
        operation: String,
        #[serde(default)]
        amount: String,
        #[serde(default)]
        interest_amount: String,
    },
    #[serde(rename_all = "camelCase")]
    SpotGenesis {
        #[serde(default)]
        token: String,
        #[serde(default)]
        amount: String,
    },
    #[serde(rename_all = "camelCase")]
    ActivateDexAbstraction {
        #[serde(default)]
        dex: String,
        #[serde(default)]
        token: String,
        #[serde(default)]
        amount: String,
    },
    #[serde(rename_all = "camelCase")]
    VaultLeaderCommission {
        #[serde(default)]
        user: String,
        #[serde(default)]
        usdc: String,
    },
    #[serde(rename_all = "camelCase")]
    Hip3LiquidatorDeposit {
        #[serde(default)]
        dex: String,
        #[serde(default)]
        amount: String,
        #[serde(default)]
        token: String,
    },
    #[serde(rename_all = "camelCase")]
    Hip3LiquidatorWithdraw {
        #[serde(default)]
        dex: String,
        #[serde(default)]
        amount: String,
        #[serde(default)]
        token: String,
    },
    #[serde(rename_all = "camelCase")]
    AccountActivationGas {
        #[serde(default)]
        token: String,
        #[serde(default)]
        amount: String,
    },
    #[serde(rename_all = "camelCase")]
    GossipPriorityGasAuction {
        #[serde(default)]
        token: String,
        #[serde(default)]
        amount: String,
    },
    #[serde(rename_all = "camelCase")]
    ReserveRequestWeight {
        #[serde(default)]
        weight: u64,
        #[serde(default)]
        usdc: String,
    },
}

impl From<KnownLedgerDelta> for LedgerDelta {
    fn from(k: KnownLedgerDelta) -> Self {
        match k {
            KnownLedgerDelta::AccountClassTransfer { usdc, to_perp } => {
                Self::AccountClassTransfer { usdc, to_perp }
            }
            KnownLedgerDelta::Deposit { usdc } => Self::Deposit { usdc },
            KnownLedgerDelta::InternalTransfer {
                usdc,
                user,
                destination,
                fee,
            } => Self::InternalTransfer {
                usdc,
                user,
                destination,
                fee,
            },
            KnownLedgerDelta::Liquidation {
                liquidated_ntl_pos,
                account_value,
                leverage_type,
                liquidated_positions,
            } => Self::Liquidation {
                liquidated_ntl_pos,
                account_value,
                leverage_type,
                liquidated_positions,
            },
            KnownLedgerDelta::RewardsClaim { amount, token } => Self::RewardsClaim { amount, token },
            KnownLedgerDelta::SpotTransfer {
                token,
                amount,
                usdc_value,
                user,
                destination,
                fee,
                native_token_fee,
                nonce,
                fee_token,
            } => Self::SpotTransfer {
                token,
                amount,
                usdc_value,
                user,
                destination,
                fee,
                native_token_fee,
                nonce,
                fee_token,
            },
            KnownLedgerDelta::SubAccountTransfer {
                usdc,
                user,
                destination,
            } => Self::SubAccountTransfer {
                usdc,
                user,
                destination,
            },
            KnownLedgerDelta::VaultCreate { vault, usdc, fee } => {
                Self::VaultCreate { vault, usdc, fee }
            }
            KnownLedgerDelta::VaultDeposit { vault, usdc } => Self::VaultDeposit { vault, usdc },
            KnownLedgerDelta::VaultDistribution { vault, usdc } => {
                Self::VaultDistribution { vault, usdc }
            }
            KnownLedgerDelta::VaultWithdraw {
                vault,
                user,
                requested_usd,
                commission,
                closing_cost,
                basis,
                net_withdrawn_usd,
            } => Self::VaultWithdraw {
                vault,
                user,
                requested_usd,
                commission,
                closing_cost,
                basis,
                net_withdrawn_usd,
            },
            KnownLedgerDelta::Withdraw { usdc, nonce, fee } => Self::Withdraw { usdc, nonce, fee },
            KnownLedgerDelta::Send {
                user,
                destination,
                source_dex,
                destination_dex,
                token,
                amount,
                usdc_value,
                fee,
                native_token_fee,
                nonce,
                fee_token,
            } => Self::Send {
                user,
                destination,
                source_dex,
                destination_dex,
                token,
                amount,
                usdc_value,
                fee,
                native_token_fee,
                nonce,
                fee_token,
            },
            KnownLedgerDelta::DeployGasAuction { token, amount } => {
                Self::DeployGasAuction { token, amount }
            }
            KnownLedgerDelta::CStakingTransfer {
                token,
                amount,
                is_deposit,
            } => Self::CStakingTransfer {
                token,
                amount,
                is_deposit,
            },
            KnownLedgerDelta::BorrowLend {
                token,
                operation,
                amount,
                interest_amount,
            } => Self::BorrowLend {
                token,
                operation,
                amount,
                interest_amount,
            },
            KnownLedgerDelta::SpotGenesis { token, amount } => Self::SpotGenesis { token, amount },
            KnownLedgerDelta::ActivateDexAbstraction { dex, token, amount } => {
                Self::ActivateDexAbstraction { dex, token, amount }
            }
            KnownLedgerDelta::VaultLeaderCommission { user, usdc } => {
                Self::VaultLeaderCommission { user, usdc }
            }
            KnownLedgerDelta::Hip3LiquidatorDeposit { dex, amount, token } => {
                Self::Hip3LiquidatorDeposit { dex, amount, token }
            }
            KnownLedgerDelta::Hip3LiquidatorWithdraw { dex, amount, token } => {
                Self::Hip3LiquidatorWithdraw { dex, amount, token }
            }
            KnownLedgerDelta::AccountActivationGas { token, amount } => {
                Self::AccountActivationGas { token, amount }
            }
            KnownLedgerDelta::GossipPriorityGasAuction { token, amount } => {
                Self::GossipPriorityGasAuction { token, amount }
            }
            KnownLedgerDelta::ReserveRequestWeight { weight, usdc } => {
                Self::ReserveRequestWeight { weight, usdc }
            }
        }
    }
}

impl Serialize for LedgerDelta {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Unknown(v) => v.serialize(serializer),
            Self::AccountClassTransfer { usdc, to_perp } => KnownLedgerDelta::AccountClassTransfer {
                usdc: usdc.clone(),
                to_perp: *to_perp,
            }
            .serialize(serializer),
            Self::Deposit { usdc } => KnownLedgerDelta::Deposit { usdc: usdc.clone() }.serialize(serializer),
            Self::InternalTransfer {
                usdc,
                user,
                destination,
                fee,
            } => KnownLedgerDelta::InternalTransfer {
                usdc: usdc.clone(),
                user: user.clone(),
                destination: destination.clone(),
                fee: fee.clone(),
            }
            .serialize(serializer),
            Self::Liquidation {
                liquidated_ntl_pos,
                account_value,
                leverage_type,
                liquidated_positions,
            } => KnownLedgerDelta::Liquidation {
                liquidated_ntl_pos: liquidated_ntl_pos.clone(),
                account_value: account_value.clone(),
                leverage_type: leverage_type.clone(),
                liquidated_positions: liquidated_positions.clone(),
            }
            .serialize(serializer),
            Self::RewardsClaim { amount, token } => KnownLedgerDelta::RewardsClaim {
                amount: amount.clone(),
                token: token.clone(),
            }
            .serialize(serializer),
            Self::SpotTransfer {
                token,
                amount,
                usdc_value,
                user,
                destination,
                fee,
                native_token_fee,
                nonce,
                fee_token,
            } => KnownLedgerDelta::SpotTransfer {
                token: token.clone(),
                amount: amount.clone(),
                usdc_value: usdc_value.clone(),
                user: user.clone(),
                destination: destination.clone(),
                fee: fee.clone(),
                native_token_fee: native_token_fee.clone(),
                nonce: *nonce,
                fee_token: fee_token.clone(),
            }
            .serialize(serializer),
            Self::SubAccountTransfer {
                usdc,
                user,
                destination,
            } => KnownLedgerDelta::SubAccountTransfer {
                usdc: usdc.clone(),
                user: user.clone(),
                destination: destination.clone(),
            }
            .serialize(serializer),
            Self::VaultCreate { vault, usdc, fee } => KnownLedgerDelta::VaultCreate {
                vault: vault.clone(),
                usdc: usdc.clone(),
                fee: fee.clone(),
            }
            .serialize(serializer),
            Self::VaultDeposit { vault, usdc } => KnownLedgerDelta::VaultDeposit {
                vault: vault.clone(),
                usdc: usdc.clone(),
            }
            .serialize(serializer),
            Self::VaultDistribution { vault, usdc } => KnownLedgerDelta::VaultDistribution {
                vault: vault.clone(),
                usdc: usdc.clone(),
            }
            .serialize(serializer),
            Self::VaultWithdraw {
                vault,
                user,
                requested_usd,
                commission,
                closing_cost,
                basis,
                net_withdrawn_usd,
            } => KnownLedgerDelta::VaultWithdraw {
                vault: vault.clone(),
                user: user.clone(),
                requested_usd: requested_usd.clone(),
                commission: commission.clone(),
                closing_cost: closing_cost.clone(),
                basis: basis.clone(),
                net_withdrawn_usd: net_withdrawn_usd.clone(),
            }
            .serialize(serializer),
            Self::Withdraw { usdc, nonce, fee } => KnownLedgerDelta::Withdraw {
                usdc: usdc.clone(),
                nonce: *nonce,
                fee: fee.clone(),
            }
            .serialize(serializer),
            Self::Send {
                user,
                destination,
                source_dex,
                destination_dex,
                token,
                amount,
                usdc_value,
                fee,
                native_token_fee,
                nonce,
                fee_token,
            } => KnownLedgerDelta::Send {
                user: user.clone(),
                destination: destination.clone(),
                source_dex: source_dex.clone(),
                destination_dex: destination_dex.clone(),
                token: token.clone(),
                amount: amount.clone(),
                usdc_value: usdc_value.clone(),
                fee: fee.clone(),
                native_token_fee: native_token_fee.clone(),
                nonce: *nonce,
                fee_token: fee_token.clone(),
            }
            .serialize(serializer),
            Self::DeployGasAuction { token, amount } => KnownLedgerDelta::DeployGasAuction {
                token: token.clone(),
                amount: amount.clone(),
            }
            .serialize(serializer),
            Self::CStakingTransfer {
                token,
                amount,
                is_deposit,
            } => KnownLedgerDelta::CStakingTransfer {
                token: token.clone(),
                amount: amount.clone(),
                is_deposit: *is_deposit,
            }
            .serialize(serializer),
            Self::BorrowLend {
                token,
                operation,
                amount,
                interest_amount,
            } => KnownLedgerDelta::BorrowLend {
                token: token.clone(),
                operation: operation.clone(),
                amount: amount.clone(),
                interest_amount: interest_amount.clone(),
            }
            .serialize(serializer),
            Self::SpotGenesis { token, amount } => KnownLedgerDelta::SpotGenesis {
                token: token.clone(),
                amount: amount.clone(),
            }
            .serialize(serializer),
            Self::ActivateDexAbstraction { dex, token, amount } => {
                KnownLedgerDelta::ActivateDexAbstraction {
                    dex: dex.clone(),
                    token: token.clone(),
                    amount: amount.clone(),
                }
                .serialize(serializer)
            }
            Self::VaultLeaderCommission { user, usdc } => KnownLedgerDelta::VaultLeaderCommission {
                user: user.clone(),
                usdc: usdc.clone(),
            }
            .serialize(serializer),
            Self::Hip3LiquidatorDeposit { dex, amount, token } => {
                KnownLedgerDelta::Hip3LiquidatorDeposit {
                    dex: dex.clone(),
                    amount: amount.clone(),
                    token: token.clone(),
                }
                .serialize(serializer)
            }
            Self::Hip3LiquidatorWithdraw { dex, amount, token } => {
                KnownLedgerDelta::Hip3LiquidatorWithdraw {
                    dex: dex.clone(),
                    amount: amount.clone(),
                    token: token.clone(),
                }
                .serialize(serializer)
            }
            Self::AccountActivationGas { token, amount } => {
                KnownLedgerDelta::AccountActivationGas {
                    token: token.clone(),
                    amount: amount.clone(),
                }
                .serialize(serializer)
            }
            Self::GossipPriorityGasAuction { token, amount } => {
                KnownLedgerDelta::GossipPriorityGasAuction {
                    token: token.clone(),
                    amount: amount.clone(),
                }
                .serialize(serializer)
            }
            Self::ReserveRequestWeight { weight, usdc } => {
                KnownLedgerDelta::ReserveRequestWeight {
                    weight: *weight,
                    usdc: usdc.clone(),
                }
                .serialize(serializer)
            }
        }
    }
}

impl<'de> Deserialize<'de> for LedgerDelta {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        match serde_json::from_value::<KnownLedgerDelta>(value.clone()) {
            Ok(known) => Ok(known.into()),
            Err(_) => Ok(Self::Unknown(value)),
        }
    }
}

/// Non-funding ledger update item (`UserNonFundingLedgerUpdatesResponse[i]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LedgerUpdateItem {
    pub time: u64,
    pub hash: String,
    pub delta: LedgerDelta,
}

/// Leading vault entry (`LeadingVaultsResponse[i]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LeadingVault {
    pub address: String,
    pub name: String,
}

// ============================================================================
// 1. activeAssetCtx
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveAssetCtxParams {
    /// Asset symbol (e.g., `"BTC"`).
    pub coin: String,
}

impl ActiveAssetCtxParams {
    pub fn new(coin: impl Into<String>) -> Self {
        Self { coin: coin.into() }
    }
}

pub type ActiveAssetCtxParameters = ActiveAssetCtxParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActiveAssetCtxEvent {
    pub coin: String,
    pub ctx: PerpAssetCtx,
}

// ============================================================================
// 2. activeAssetData
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveAssetDataParams {
    /// Asset symbol (e.g., `"BTC"`).
    pub coin: String,
    /// User address.
    pub user: String,
}

impl ActiveAssetDataParams {
    pub fn new(coin: impl Into<String>, user: impl Into<String>) -> Self {
        Self {
            coin: coin.into(),
            user: user.into(),
        }
    }
}

pub type ActiveAssetDataParameters = ActiveAssetDataParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ActiveAssetDataEvent {
    pub user: String,
    pub coin: String,
    pub leverage: Leverage,
    pub max_trade_szs: [String; 2],
    pub available_to_trade: [String; 2],
    pub mark_px: String,
}

// ============================================================================
// 3. activeSpotAssetCtx
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSpotAssetCtxParams {
    /// Spot asset ID (e.g., `"@1"`).
    pub coin: String,
}

impl ActiveSpotAssetCtxParams {
    pub fn new(coin: impl Into<String>) -> Self {
        Self { coin: coin.into() }
    }
}

pub type ActiveSpotAssetCtxParameters = ActiveSpotAssetCtxParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActiveSpotAssetCtxEvent {
    pub coin: String,
    pub ctx: SpotAssetCtx,
}

// ============================================================================
// 4. allDexsAssetCtxs
// ============================================================================

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AllDexsAssetCtxsEvent {
    /// Array of `(dex, Vec<PerpAssetCtx>)` tuples (`""` for main dex).
    pub ctxs: Vec<(String, Vec<PerpAssetCtx>)>,
}

// ============================================================================
// 5. allDexsClearinghouseState
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllDexsClearinghouseStateParams {
    /// User address.
    pub user: String,
}

impl AllDexsClearinghouseStateParams {
    pub fn new(user: impl Into<String>) -> Self {
        Self { user: user.into() }
    }
}

pub type AllDexsClearinghouseStateParameters = AllDexsClearinghouseStateParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AllDexsClearinghouseStateEvent {
    pub user: String,
    /// Array of `(dex, ClearinghouseState)` tuples (`""` for main dex).
    pub clearinghouse_states: Vec<(String, ClearinghouseState)>,
}

// ============================================================================
// 6. allMids
// ============================================================================

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllMidsParams {
    /// DEX name (`None` or empty string for main dex).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex: Option<String>,
}

impl AllMidsParams {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_dex(dex: impl Into<String>) -> Self {
        Self {
            dex: Some(dex.into()),
        }
    }
}

pub type AllMidsParameters = AllMidsParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AllMidsEvent {
    /// Mapping of coin symbols to mid prices.
    pub mids: HashMap<String, String>,
    /// DEX name (omitted for main dex).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex: Option<String>,
}

// ============================================================================
// 7. assetCtxs
// ============================================================================

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetCtxsParams {
    /// DEX name (`None` defaults to `""` for main dex).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex: Option<String>,
}

impl AssetCtxsParams {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_dex(dex: impl Into<String>) -> Self {
        Self {
            dex: Some(dex.into()),
        }
    }
}

pub type AssetCtxsParameters = AssetCtxsParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AssetCtxsEvent {
    /// DEX name (`""` for main dex).
    pub dex: String,
    /// Contexts for each perpetual asset on this DEX.
    pub ctxs: Vec<PerpAssetCtx>,
}

// ============================================================================
// 8. bbo
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BboParams {
    /// Asset symbol (e.g., `"BTC"`).
    pub coin: String,
}

impl BboParams {
    pub fn new(coin: impl Into<String>) -> Self {
        Self { coin: coin.into() }
    }
}

pub type BboParameters = BboParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BboEvent {
    pub coin: String,
    pub time: u64,
    /// `[best_bid, best_ask]`.
    pub bbo: [Option<L2Level>; 2],
}

// ============================================================================
// 9. candle
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandleParams {
    /// Asset symbol (e.g., `"BTC"`).
    pub coin: String,
    /// Candlestick interval (`1m`, `3m`, `5m`, `15m`, `30m`, `1h`, `2h`, `4h`, `8h`, `12h`, `1d`, `3d`, `1w`, `1M`).
    pub interval: String,
}

impl CandleParams {
    pub fn new(coin: impl Into<String>, interval: impl Into<String>) -> Self {
        Self {
            coin: coin.into(),
            interval: interval.into(),
        }
    }
}

pub type CandleParameters = CandleParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CandleEvent {
    /// Opening timestamp (in ms since epoch).
    pub t: u64,
    /// Closing timestamp (in ms since epoch).
    #[serde(rename = "T")]
    pub t_close: u64,
    /// Asset symbol (e.g., `"BTC"`).
    pub s: String,
    /// Time interval.
    pub i: String,
    /// Opening price.
    pub o: String,
    /// Closing price.
    pub c: String,
    /// Highest price.
    pub h: String,
    /// Lowest price.
    pub l: String,
    /// Total volume traded in base currency.
    pub v: String,
    /// Number of trades executed.
    pub n: u64,
}

// ============================================================================
// 10. clearinghouseState
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearinghouseStateParams {
    /// User address.
    pub user: String,
    /// DEX name (`None` defaults to `""` for main dex).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex: Option<String>,
}

impl ClearinghouseStateParams {
    pub fn new(user: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            dex: None,
        }
    }

    pub fn with_dex(mut self, dex: impl Into<String>) -> Self {
        self.dex = Some(dex.into());
        self
    }
}

pub type ClearinghouseStateParameters = ClearinghouseStateParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClearinghouseStateEvent {
    pub dex: String,
    pub user: String,
    pub clearinghouse_state: ClearinghouseState,
}

// ============================================================================
// 11. fastAssetCtxs
// ============================================================================

/// Mark and mid price record for a single asset in `fastAssetCtxs`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FastAssetCtx {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark_px: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mid_px: Option<String>,
}

/// Decoded `fastAssetCtxs` event: coin symbol -> `{ markPx?, midPx? }`.
pub type FastAssetCtxsEvent = HashMap<String, FastAssetCtx>;

// ============================================================================
// 12. l2
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L2Params {
    /// Asset symbol (e.g., `"BTC"`).
    pub c: String,
    /// Number of significant figures (`2 | 3 | 4 | 5`; serialized as `null` when `None`).
    pub s: Option<u8>,
    /// Mantissa for aggregation (`2 | 5`, if `s == Some(5)`; serialized as `null` when `None`).
    pub m: Option<u8>,
}

impl L2Params {
    pub fn new(coin: impl Into<String>) -> Self {
        Self {
            c: coin.into(),
            s: None,
            m: None,
        }
    }

    pub fn with_n_sig_figs(mut self, s: u8) -> Self {
        self.s = Some(s);
        self
    }

    pub fn with_mantissa(mut self, m: u8) -> Self {
        self.m = Some(m);
        self
    }
}

pub type L2Parameters = L2Params;

/// Initial L2 order book snapshot (up to 20 levels per side).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct L2Snapshot {
    pub coin: String,
    pub time: u64,
    /// `[bids, asks]`.
    pub levels: [Vec<L2Level>; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spread: Option<String>,
}

/// Added or updated price level in an L2 incremental diff.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct L2LevelUpdate {
    /// Price.
    pub p: String,
    /// Total size.
    pub s: String,
}

/// Incremental L2 order book diff.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct L2Diff {
    /// Asset symbol (required on wire).
    pub c: String,
    /// Timestamp (in ms since epoch).
    #[serde(default)]
    pub t: u64,
    /// Added or changed `[bids, asks]` levels.
    #[serde(default)]
    pub l: [Vec<L2LevelUpdate>; 2],
    /// Indexes of removed `[bids, asks]` levels in the previous book.
    #[serde(default)]
    pub r: [Vec<usize>; 2],
    /// Spread (only present when `s` is non-null).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s: Option<String>,
}

/// L2 stream event: snapshot (`{ s }`) or incremental diff (`{ u }`, transparent over `{ c }`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum L2Event {
    #[serde(rename = "s")]
    Snapshot(L2Snapshot),
    #[serde(rename = "u")]
    Update(L2Diff),
}

// ============================================================================
// 13. l2Book
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct L2BookParams {
    /// Asset symbol (e.g., `"BTC"`).
    pub coin: String,
    /// Number of significant figures (`2 | 3 | 4 | 5`; serialized as `null` when `None`).
    pub n_sig_figs: Option<u8>,
    /// Mantissa (`2 | 5`; serialized as `null` when `None`).
    pub mantissa: Option<u8>,
    /// Optional fast-mode snapshot toggle (omitted from wire payload when `None`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
}

impl L2BookParams {
    pub fn new(coin: impl Into<String>) -> Self {
        Self {
            coin: coin.into(),
            n_sig_figs: None,
            mantissa: None,
            fast: None,
        }
    }

    pub fn with_n_sig_figs(mut self, n_sig_figs: u8) -> Self {
        self.n_sig_figs = Some(n_sig_figs);
        self
    }

    pub fn with_mantissa(mut self, mantissa: u8) -> Self {
        self.mantissa = Some(mantissa);
        self
    }

    pub fn with_fast(mut self, fast: bool) -> Self {
        self.fast = Some(fast);
        self
    }
}

pub type L2BookParameters = L2BookParams;

fn deserialize_l2_levels<'de, D>(
    deserializer: D,
) -> std::result::Result<[Vec<L2Level>; 2], D::Error>
where
    D: Deserializer<'de>,
{
    struct SideVec(Vec<L2Level>);
    impl<'de> Deserialize<'de> for SideVec {
        fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct L2BookEvent {
    pub coin: String,
    pub time: u64,
    /// `[bids, asks]`.
    #[serde(deserialize_with = "deserialize_l2_levels")]
    pub levels: [Vec<L2Level>; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spread: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
}

// ============================================================================
// 14. notification
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationParams {
    /// User address.
    pub user: String,
}

impl NotificationParams {
    pub fn new(user: impl Into<String>) -> Self {
        Self { user: user.into() }
    }
}

pub type NotificationParameters = NotificationParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationEvent {
    pub notification: String,
}

// ============================================================================
// 15. openOrders
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenOrdersParams {
    /// User address.
    pub user: String,
    /// DEX name (`None` defaults to `""` for main dex).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex: Option<String>,
}

impl OpenOrdersParams {
    pub fn new(user: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            dex: None,
        }
    }

    pub fn with_dex(mut self, dex: impl Into<String>) -> Self {
        self.dex = Some(dex.into());
        self
    }
}

pub type OpenOrdersParameters = OpenOrdersParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenOrdersEvent {
    pub dex: String,
    pub user: String,
    pub orders: Vec<FrontendOpenOrder>,
}

// ============================================================================
// 16. orderUpdates
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderUpdatesParams {
    /// User address.
    pub user: String,
}

impl OrderUpdatesParams {
    pub fn new(user: impl Into<String>) -> Self {
        Self { user: user.into() }
    }
}

pub type OrderUpdatesParameters = OrderUpdatesParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OrderUpdateItem {
    pub order: OpenOrder,
    pub status: OrderProcessingStatus,
    pub status_timestamp: u64,
}

pub type OrderUpdatesEvent = Vec<OrderUpdateItem>;

// ============================================================================
// 17. outcomeMetaUpdates
// ============================================================================

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutcomeSideSpec {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OutcomeCreatedUpdate {
    pub outcome: u64,
    pub name: String,
    pub description: String,
    pub side_specs: Vec<OutcomeSideSpec>,
    pub quote_token: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutcomeSettledUpdate {
    pub outcome: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QuestionUpdatedUpdate {
    pub question: u64,
    pub name: String,
    pub description: String,
    pub fallback_outcome: u64,
    pub named_outcomes: Vec<u64>,
    pub settled_named_outcomes: Vec<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuestionSettledUpdate {
    pub question: u64,
}

/// Prediction market outcome/question metadata update variant.
#[derive(Debug, Clone, PartialEq)]
pub enum OutcomeMetaUpdate {
    OutcomeCreated(OutcomeCreatedUpdate),
    OutcomeSettled(OutcomeSettledUpdate),
    QuestionUpdated(QuestionUpdatedUpdate),
    QuestionSettled(QuestionSettledUpdate),
    /// Forward-compatible catch-all for new update variants.
    Unknown(Value),
}

impl Serialize for OutcomeMetaUpdate {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = Map::with_capacity(1);
        match self {
            Self::OutcomeCreated(u) => {
                map.insert(
                    "outcomeCreated".to_owned(),
                    serde_json::to_value(u).map_err(serde::ser::Error::custom)?,
                );
                map.serialize(serializer)
            }
            Self::OutcomeSettled(u) => {
                map.insert(
                    "outcomeSettled".to_owned(),
                    serde_json::to_value(u).map_err(serde::ser::Error::custom)?,
                );
                map.serialize(serializer)
            }
            Self::QuestionUpdated(u) => {
                map.insert(
                    "questionUpdated".to_owned(),
                    serde_json::to_value(u).map_err(serde::ser::Error::custom)?,
                );
                map.serialize(serializer)
            }
            Self::QuestionSettled(u) => {
                map.insert(
                    "questionSettled".to_owned(),
                    serde_json::to_value(u).map_err(serde::ser::Error::custom)?,
                );
                map.serialize(serializer)
            }
            Self::Unknown(v) => v.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for OutcomeMetaUpdate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        if let Some(obj) = value.as_object() {
            if let Some(inner) = obj.get("outcomeCreated") {
                if let Ok(parsed) = serde_json::from_value::<OutcomeCreatedUpdate>(inner.clone()) {
                    return Ok(Self::OutcomeCreated(parsed));
                }
            }
            if let Some(inner) = obj.get("outcomeSettled") {
                if let Ok(parsed) = serde_json::from_value::<OutcomeSettledUpdate>(inner.clone()) {
                    return Ok(Self::OutcomeSettled(parsed));
                }
            }
            if let Some(inner) = obj.get("questionUpdated") {
                if let Ok(parsed) = serde_json::from_value::<QuestionUpdatedUpdate>(inner.clone()) {
                    return Ok(Self::QuestionUpdated(parsed));
                }
            }
            if let Some(inner) = obj.get("questionSettled") {
                if let Ok(parsed) = serde_json::from_value::<QuestionSettledUpdate>(inner.clone()) {
                    return Ok(Self::QuestionSettled(parsed));
                }
            }
        }
        Ok(Self::Unknown(value))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutcomeMetaUpdatesEvent {
    pub updates: Vec<OutcomeMetaUpdate>,
}

// ============================================================================
// 18. pac (compressed PerpAssetCtx stream)
// ============================================================================

/// Decoded `pac` event: `Vec<(dex, Vec<PartialPerpAssetCtx>)>`.
pub type PacEvent = Vec<(String, Vec<Value>)>;

// ============================================================================
// 19. sac (compressed SpotAssetCtx stream)
// ============================================================================

/// Decoded `sac` event: `HashMap<coin, PartialSpotAssetCtx>`.
pub type SacEvent = HashMap<String, Value>;

// ============================================================================
// 20. spotAssetCtxs
// ============================================================================

pub type SpotAssetCtxsEvent = Vec<SpotAssetCtx>;

// ============================================================================
// 21. spotState
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotStateParams {
    /// User address.
    pub user: String,
    /// Whether to ignore portfolio margin calculations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignore_portfolio_margin: Option<bool>,
}

impl SpotStateParams {
    pub fn new(user: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            ignore_portfolio_margin: None,
        }
    }

    pub fn with_ignore_portfolio_margin(mut self, ignore: bool) -> Self {
        self.ignore_portfolio_margin = Some(ignore);
        self
    }
}

pub type SpotStateParameters = SpotStateParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotStateEvent {
    pub user: String,
    pub spot_state: SpotClearinghouseState,
}

// ============================================================================
// 22. trades
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TradesParams {
    /// Asset symbol (e.g., `"BTC"`).
    pub coin: String,
}

impl TradesParams {
    pub fn new(coin: impl Into<String>) -> Self {
        Self { coin: coin.into() }
    }
}

pub type TradesParameters = TradesParams;

pub type TradesEvent = Vec<WsTrade>;

// ============================================================================
// 23. twapStates
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwapStatesParams {
    /// User address.
    pub user: String,
    /// DEX name (`None` defaults to `""` for main dex).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex: Option<String>,
}

impl TwapStatesParams {
    pub fn new(user: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            dex: None,
        }
    }

    pub fn with_dex(mut self, dex: impl Into<String>) -> Self {
        self.dex = Some(dex.into());
        self
    }
}

pub type TwapStatesParameters = TwapStatesParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TwapStatesEvent {
    pub dex: String,
    pub user: String,
    /// Array of `(twap_id, TwapState)` tuples.
    pub states: Vec<(u64, TwapState)>,
}

// ============================================================================
// 25. userEvents (channel: "user")
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserEventsParams {
    /// User address.
    pub user: String,
}

impl UserEventsParams {
    pub fn new(user: impl Into<String>) -> Self {
        Self { user: user.into() }
    }
}

pub type UserEventsParameters = UserEventsParams;

/// Opaque catch-all payload for unknown `userEvents` variants added server-side.
pub type UnknownUserEvent = Value;

/// Non-order user events on the `"user"` channel (forward-compatible via `Unknown(Value)`).
#[derive(Debug, Clone, PartialEq)]
pub enum UserEventsEvent {
    Fills(Vec<UserFill>),
    Funding(UserFunding),
    Liquidation(UserLiquidation),
    NonUserCancel(Vec<NonUserCancel>),
    TwapHistory(Vec<TwapHistoryItem>),
    TwapSliceFills(Vec<TwapSliceFill>),
    /// Unrecognized variant delivered with its raw JSON payload untouched.
    Unknown(UnknownUserEvent),
}

impl Serialize for UserEventsEvent {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = Map::with_capacity(1);
        match self {
            Self::Fills(v) => {
                map.insert(
                    "fills".to_owned(),
                    serde_json::to_value(v).map_err(serde::ser::Error::custom)?,
                );
                map.serialize(serializer)
            }
            Self::Funding(v) => {
                map.insert(
                    "funding".to_owned(),
                    serde_json::to_value(v).map_err(serde::ser::Error::custom)?,
                );
                map.serialize(serializer)
            }
            Self::Liquidation(v) => {
                map.insert(
                    "liquidation".to_owned(),
                    serde_json::to_value(v).map_err(serde::ser::Error::custom)?,
                );
                map.serialize(serializer)
            }
            Self::NonUserCancel(v) => {
                map.insert(
                    "nonUserCancel".to_owned(),
                    serde_json::to_value(v).map_err(serde::ser::Error::custom)?,
                );
                map.serialize(serializer)
            }
            Self::TwapHistory(v) => {
                map.insert(
                    "twapHistory".to_owned(),
                    serde_json::to_value(v).map_err(serde::ser::Error::custom)?,
                );
                map.serialize(serializer)
            }
            Self::TwapSliceFills(v) => {
                map.insert(
                    "twapSliceFills".to_owned(),
                    serde_json::to_value(v).map_err(serde::ser::Error::custom)?,
                );
                map.serialize(serializer)
            }
            Self::Unknown(v) => v.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for UserEventsEvent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Ok(Self::from_value(value))
    }
}

impl UserEventsEvent {
    /// Convert a raw JSON frame into a typed `UserEventsEvent`, preserving unrecognized payloads in `Unknown`.
    pub fn from_value(value: Value) -> Self {
        if let Some(obj) = value.as_object() {
            if let Some(inner) = obj.get("fills") {
                if let Ok(parsed) = serde_json::from_value::<Vec<UserFill>>(inner.clone()) {
                    return Self::Fills(parsed);
                }
            }
            if let Some(inner) = obj.get("funding") {
                if let Ok(parsed) = serde_json::from_value::<UserFunding>(inner.clone()) {
                    return Self::Funding(parsed);
                }
            }
            if let Some(inner) = obj.get("liquidation") {
                if let Ok(parsed) = serde_json::from_value::<UserLiquidation>(inner.clone()) {
                    return Self::Liquidation(parsed);
                }
            }
            if let Some(inner) = obj.get("nonUserCancel") {
                if let Ok(parsed) = serde_json::from_value::<Vec<NonUserCancel>>(inner.clone()) {
                    return Self::NonUserCancel(parsed);
                }
            }
            if let Some(inner) = obj.get("twapHistory") {
                if let Ok(parsed) = serde_json::from_value::<Vec<TwapHistoryItem>>(inner.clone()) {
                    return Self::TwapHistory(parsed);
                }
            }
            if let Some(inner) = obj.get("twapSliceFills") {
                if let Ok(parsed) = serde_json::from_value::<Vec<TwapSliceFill>>(inner.clone()) {
                    return Self::TwapSliceFills(parsed);
                }
            }
        }
        Self::Unknown(value)
    }
}

// ============================================================================
// 26. userFills
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserFillsParams {
    /// User address.
    pub user: String,
    /// Aggregate partial fills from a single crossing order (defaults to `false`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aggregate_by_time: Option<bool>,
}

impl UserFillsParams {
    pub fn new(user: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            aggregate_by_time: None,
        }
    }

    pub fn with_aggregate_by_time(mut self, aggregate: bool) -> Self {
        self.aggregate_by_time = Some(aggregate);
        self
    }
}

pub type UserFillsParameters = UserFillsParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserFillsEvent {
    pub user: String,
    pub fills: Vec<UserFill>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_snapshot: Option<bool>,
}

// ============================================================================
// 27. userFundings
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserFundingsParams {
    /// User address.
    pub user: String,
}

impl UserFundingsParams {
    pub fn new(user: impl Into<String>) -> Self {
        Self { user: user.into() }
    }
}

pub type UserFundingsParameters = UserFundingsParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserFundingsEvent {
    pub user: String,
    pub fundings: Vec<UserFunding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_snapshot: Option<bool>,
}

// ============================================================================
// 28. userHistoricalOrders
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserHistoricalOrdersParams {
    /// User address.
    pub user: String,
}

impl UserHistoricalOrdersParams {
    pub fn new(user: impl Into<String>) -> Self {
        Self { user: user.into() }
    }
}

pub type UserHistoricalOrdersParameters = UserHistoricalOrdersParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HistoricalOrderItem {
    pub order: FrontendOpenOrder,
    pub status: OrderProcessingStatus,
    pub status_timestamp: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserHistoricalOrdersEvent {
    pub user: String,
    pub order_history: Vec<HistoricalOrderItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_snapshot: Option<bool>,
}

// ============================================================================
// 29. userNonFundingLedgerUpdates
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserNonFundingLedgerUpdatesParams {
    /// User address.
    pub user: String,
}

impl UserNonFundingLedgerUpdatesParams {
    pub fn new(user: impl Into<String>) -> Self {
        Self { user: user.into() }
    }
}

pub type UserNonFundingLedgerUpdatesParameters = UserNonFundingLedgerUpdatesParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserNonFundingLedgerUpdatesEvent {
    pub user: String,
    pub non_funding_ledger_updates: Vec<LedgerUpdateItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_snapshot: Option<bool>,
}

// ============================================================================
// 30. userTwapHistory
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserTwapHistoryParams {
    /// User address.
    pub user: String,
}

impl UserTwapHistoryParams {
    pub fn new(user: impl Into<String>) -> Self {
        Self { user: user.into() }
    }
}

pub type UserTwapHistoryParameters = UserTwapHistoryParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserTwapHistoryEvent {
    pub user: String,
    pub history: Vec<TwapHistoryItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_snapshot: Option<bool>,
}

// ============================================================================
// 31. userTwapSliceFills
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserTwapSliceFillsParams {
    /// User address.
    pub user: String,
}

impl UserTwapSliceFillsParams {
    pub fn new(user: impl Into<String>) -> Self {
        Self { user: user.into() }
    }
}

pub type UserTwapSliceFillsParameters = UserTwapSliceFillsParams;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserTwapSliceFillsEvent {
    pub user: String,
    pub twap_slice_fills: Vec<TwapSliceFill>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_snapshot: Option<bool>,
}

// ============================================================================
// 32. webData3
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebData3Params {
    /// User address.
    pub user: String,
}

impl WebData3Params {
    pub fn new(user: impl Into<String>) -> Self {
        Self { user: user.into() }
    }
}

pub type WebData3Parameters = WebData3Params;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WebData3UserState {
    pub agent_address: Option<String>,
    pub agent_valid_until: Option<u64>,
    pub cum_ledger: String,
    pub server_time: u64,
    pub is_vault: bool,
    pub user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opt_out_of_spot_dusting: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dex_abstraction_enabled: Option<bool>,
    /// `"unifiedAccount" | "portfolioMargin" | "disabled" | "dexAbstraction"` (omitted in default mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abstraction: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PerpDexState {
    pub total_vault_equity: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub perps_at_open_interest_cap: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leading_vaults: Option<Vec<LeadingVault>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WebData3Event {
    pub user_state: WebData3UserState,
    pub perp_dex_states: Vec<PerpDexState>,
}


