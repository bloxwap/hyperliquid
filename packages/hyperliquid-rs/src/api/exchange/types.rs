//! Canonical wire structs, ergonomic parameter types, response types, and action canonicalizers
//! for the Hyperliquid Exchange API (all 62 unique actions + 5 aliases).
//!
//! **Wire key ordering invariant**: `serde_json` is built with `preserve_order`, so every wire
//! object emitted here preserves the exact Hyperliquid MessagePack / EIP-712 schema field order.

use crate::errors::{HyperliquidError, Result};
use crate::types::{
    normalize_address, normalize_cloid, normalize_signed_decimal, normalize_unsigned_decimal,
    validate_percent, OidOrCloid, Signature,
};
use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use std::fmt;
use std::net::IpAddr;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Maximum agent expiration lead time (`180` days in ms).
pub const MAX_AGENT_EXPIRATION_MS: i64 = 180 * 24 * 60 * 60 * 1_000;

/// Minimum lead time for `scheduleCancel` (`5` seconds in ms).
pub const MIN_SCHEDULE_CANCEL_LEAD_MS: i64 = 5_000;

/// Maximum weight allowed in `reserveRequestWeight` (`floor(u64::MAX / 10000)`).
pub const MAX_RESERVE_REQUEST_WEIGHT: u64 = 1_844_674_407_370_955;

/// Minimum initial deposit for `createVault` (100 USD scaled by `1e6`).
pub const MIN_CREATE_VAULT_INITIAL_USD: u64 = 100_000_000;

/// Maximum priority fee in `OrderGrouping::Priority { p }`.
pub const MAX_PRIORITY_GROUPING_P: u64 = 100_000_000;

// ============================================================================
// Request Options, Dispatch Policy & Prepared Requests
// ============================================================================

/// Per-request execution options for Exchange API calls.
#[derive(Debug, Clone, Default)]
pub struct ExchangeRequestOptions {
    /// Optional vault or sub-account address (L1 actions only).
    pub vault_address: Option<String>,
    /// Optional millisecond expiration timestamp (L1 actions only).
    pub expires_after: Option<u64>,
    /// Optional cancellation token aborting waiting or in-flight execution.
    pub cancel: Option<CancellationToken>,
    /// Opt-in escape hatch skipping parameter validation/normalization.
    /// Timestamp/window guards (`nonce`, `expires_after`, `scheduleCancel` +5s, `approveAgent` +180d)
    /// ALWAYS run even when `skip_validation` is `true`.
    pub skip_validation: bool,
}

impl ExchangeRequestOptions {
    #[inline]
    pub fn with_vault_address(mut self, vault_address: impl Into<String>) -> Self {
        self.vault_address = Some(vault_address.into());
        self
    }

    #[inline]
    pub fn with_expires_after(mut self, expires_after: u64) -> Self {
        self.expires_after = Some(expires_after);
        self
    }

    #[inline]
    pub fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.cancel = Some(cancel);
        self
    }

    #[inline]
    pub fn with_skip_validation(mut self, skip: bool) -> Self {
        self.skip_validation = skip;
        self
    }
}

/// How signed requests for one `(signer_address, is_testnet)` lane reach the transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DispatchPolicy {
    /// Default: requests are dispatched onto the wire in strict nonce issuance order without
    /// waiting for network responses.
    #[default]
    Ordered,
    /// Ready signatures may overtake slower earlier ones within HyperCore's 100-highest-nonces
    /// window (`max_overtakes <= 99`, `max_pending >= 1`). Managed execution only.
    Bounded {
        /// Maximum newer requests dispatched ahead of any outstanding request (`0..=99`).
        max_overtakes: usize,
        /// Maximum concurrent signing, waiting, and in-flight requests (`>= 1`).
        max_pending: usize,
    },
}

impl DispatchPolicy {
    /// Bounded dispatch policy with default HyperCore limits (`max_overtakes: 99`, `max_pending: 1000`).
    #[inline]
    pub const fn bounded_default() -> Self {
        Self::Bounded {
            max_overtakes: 99,
            max_pending: 1_000,
        }
    }

    /// Validate dispatch policy limits (`max_overtakes <= 99`, `max_pending >= 1`).
    pub fn validate(&self) -> Result<()> {
        if let Self::Bounded {
            max_overtakes,
            max_pending,
        } = *self
        {
            if max_overtakes > 99 || max_pending < 1 {
                return Err(HyperliquidError::validation(
                    "Bounded dispatch requires max_overtakes in [0, 99] and max_pending >= 1",
                ));
            }
        }
        Ok(())
    }

    #[inline]
    pub const fn is_bounded(&self) -> bool {
        matches!(self, Self::Bounded { .. })
    }
}

/// Fully signed Exchange wire payload captured before submission (`prepare_request` / `submit_prepared`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparedExchangeRequest {
    /// Canonical action object (or multi-sig wrapper).
    pub action: Value,
    /// Leader ECDSA signature over `action` and `nonce`.
    pub signature: Signature,
    /// Consumed millisecond nonce.
    pub nonce: u64,
    /// Optional vault address when trading on behalf of a vault/sub-account.
    #[serde(rename = "vaultAddress", skip_serializing_if = "Option::is_none")]
    pub vault_address: Option<String>,
    /// Optional expiration timestamp in ms.
    #[serde(rename = "expiresAfter", skip_serializing_if = "Option::is_none")]
    pub expires_after: Option<u64>,
    /// Internal signer-network lane key (`"${address}:${is_testnet}"`), omitted from wire JSON.
    #[serde(skip)]
    pub signing_key: Option<String>,
    /// Whether this request was signed for testnet, omitted from wire JSON.
    #[serde(skip)]
    pub is_testnet: bool,
    /// In-process poison counter shared with `prepare_request`'s capture transport.
    #[serde(skip)]
    pub(crate) poison_state: Option<Arc<AtomicUsize>>,
}

impl PreparedExchangeRequest {
    /// Build the exact wire JSON `Value` (`{ action, signature, nonce, vaultAddress?, expiresAfter? }`).
    pub fn to_wire_value(&self) -> Value {
        build_exchange_envelope_value(
            self.action.clone(),
            &self.signature,
            self.nonce,
            self.vault_address.as_deref(),
            self.expires_after,
        )
    }
}

/// Build an Exchange request envelope `Value` with exact Hyperliquid key order:
/// `action, signature, nonce, [vaultAddress], [expiresAfter]`.
pub(crate) fn build_exchange_envelope_value(
    action: Value,
    signature: &Signature,
    nonce: u64,
    vault_address: Option<&str>,
    expires_after: Option<u64>,
) -> Value {
    let mut sig_map = Map::with_capacity(3);
    sig_map.insert("r".to_owned(), Value::String(signature.r.clone()));
    sig_map.insert("s".to_owned(), Value::String(signature.s.clone()));
    sig_map.insert("v".to_owned(), Value::Number((signature.v as u64).into()));

    let cap = 3 + usize::from(vault_address.is_some()) + usize::from(expires_after.is_some());
    let mut env = Map::with_capacity(cap);
    env.insert("action".to_owned(), action);
    env.insert("signature".to_owned(), Value::Object(sig_map));
    env.insert("nonce".to_owned(), Value::Number(nonce.into()));
    if let Some(vault) = vault_address {
        env.insert("vaultAddress".to_owned(), Value::String(vault.to_owned()));
    }
    if let Some(exp) = expires_after {
        env.insert("expiresAfter".to_owned(), Value::Number(exp.into()));
    }
    Value::Object(env)
}

/// Stitch a full Exchange request JSON string using a pre-serialized `action_json` fragment
/// so large immutable actions (e.g. 100-order batches) are never re-serialized per submission.
pub(crate) fn build_exchange_envelope_raw_json(
    action_json: &str,
    signature: &Signature,
    nonce: u64,
    vault_address: Option<&str>,
    expires_after: Option<u64>,
) -> String {
    let mut out = String::with_capacity(action_json.len() + 256);
    out.push_str("{\"action\":");
    out.push_str(action_json);
    out.push_str(",\"signature\":{\"r\":\"");
    out.push_str(&signature.r);
    out.push_str("\",\"s\":\"");
    out.push_str(&signature.s);
    out.push_str("\",\"v\":");
    out.push_str(&signature.v.to_string());
    out.push_str("},\"nonce\":");
    out.push_str(&nonce.to_string());
    if let Some(vault) = vault_address {
        out.push_str(",\"vaultAddress\":\"");
        out.push_str(vault);
        out.push('"');
    }
    if let Some(exp) = expires_after {
        out.push_str(",\"expiresAfter\":");
        out.push_str(&exp.to_string());
    }
    out.push('}');
    out
}

// ============================================================================
// Response Types
// ============================================================================

/// Standard `{ status: "ok", response: { type: "default" } }` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultResponse {
    pub status: String,
    pub response: DefaultResponseBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultResponseBody {
    #[serde(rename = "type")]
    pub kind: String,
}

/// Per-order status inside [`OrderResponse`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderStatus {
    Resting {
        oid: u64,
        cloid: Option<String>,
    },
    Filled {
        total_sz: String,
        avg_px: String,
        oid: u64,
        cloid: Option<String>,
    },
    Error {
        error: String,
    },
    WaitingForFill,
    WaitingForTrigger,
}

impl Serialize for OrderStatus {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::WaitingForFill => serializer.serialize_str("waitingForFill"),
            Self::WaitingForTrigger => serializer.serialize_str("waitingForTrigger"),
            Self::Error { error } => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("error", error)?;
                map.end()
            }
            Self::Resting { oid, cloid } => {
                #[derive(Serialize)]
                struct RestingWire<'a> {
                    oid: u64,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    cloid: &'a Option<String>,
                }
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("resting", &RestingWire { oid: *oid, cloid })?;
                map.end()
            }
            Self::Filled {
                total_sz,
                avg_px,
                oid,
                cloid,
            } => {
                #[derive(Serialize)]
                struct FilledWire<'a> {
                    #[serde(rename = "totalSz")]
                    total_sz: &'a str,
                    #[serde(rename = "avgPx")]
                    avg_px: &'a str,
                    oid: u64,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    cloid: &'a Option<String>,
                }
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry(
                    "filled",
                    &FilledWire {
                        total_sz,
                        avg_px,
                        oid: *oid,
                        cloid,
                    },
                )?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for OrderStatus {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct OrderStatusVisitor;

        #[derive(Deserialize)]
        struct RestingHelper {
            oid: u64,
            #[serde(default)]
            cloid: Option<String>,
        }

        #[derive(Deserialize)]
        struct FilledHelper {
            #[serde(rename = "totalSz")]
            total_sz: String,
            #[serde(rename = "avgPx")]
            avg_px: String,
            oid: u64,
            #[serde(default)]
            cloid: Option<String>,
        }

        impl<'de> Visitor<'de> for OrderStatusVisitor {
            type Value = OrderStatus;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(
                    "an order status (\"waitingForFill\", \"waitingForTrigger\", \
                     {resting}, {filled}, or {error})",
                )
            }

            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                match v {
                    "waitingForFill" => Ok(OrderStatus::WaitingForFill),
                    "waitingForTrigger" => Ok(OrderStatus::WaitingForTrigger),
                    other => Err(E::unknown_variant(
                        other,
                        &["waitingForFill", "waitingForTrigger"],
                    )),
                }
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let Some(key) = map.next_key::<String>()? else {
                    return Err(de::Error::custom("empty OrderStatus object"));
                };
                let status = match key.as_str() {
                    "resting" => {
                        let r: RestingHelper = map.next_value()?;
                        OrderStatus::Resting {
                            oid: r.oid,
                            cloid: r.cloid,
                        }
                    }
                    "filled" => {
                        let f: FilledHelper = map.next_value()?;
                        OrderStatus::Filled {
                            total_sz: f.total_sz,
                            avg_px: f.avg_px,
                            oid: f.oid,
                            cloid: f.cloid,
                        }
                    }
                    "error" => {
                        let error: String = map.next_value()?;
                        OrderStatus::Error { error }
                    }
                    other => {
                        return Err(de::Error::unknown_field(
                            other,
                            &["resting", "filled", "error"],
                        ));
                    }
                };
                Ok(status)
            }
        }

        deserializer.deserialize_any(OrderStatusVisitor)
    }
}

/// Response for `order` and `batchModify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderResponse {
    pub status: String,
    pub response: OrderResponseBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderResponseBody {
    #[serde(rename = "type")]
    pub kind: String,
    pub data: OrderResponseData,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderResponseData {
    pub statuses: Vec<OrderStatus>,
}

/// Per-cancel status inside [`CancelResponse`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelStatus {
    Success,
    Error { error: String },
}

impl Serialize for CancelStatus {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Success => serializer.serialize_str("success"),
            Self::Error { error } => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("error", error)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for CancelStatus {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct CancelStatusVisitor;

        impl<'de> Visitor<'de> for CancelStatusVisitor {
            type Value = CancelStatus;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("\"success\" or {\"error\": \"...\"}")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                if v == "success" {
                    Ok(CancelStatus::Success)
                } else {
                    Err(E::unknown_variant(v, &["success"]))
                }
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let Some(key) = map.next_key::<String>()? else {
                    return Err(de::Error::custom("empty CancelStatus object"));
                };
                if key == "error" {
                    let error: String = map.next_value()?;
                    Ok(CancelStatus::Error { error })
                } else {
                    Err(de::Error::unknown_field(&key, &["error"]))
                }
            }
        }

        deserializer.deserialize_any(CancelStatusVisitor)
    }
}

/// Response for `cancel` and `cancelByCloid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelResponse {
    pub status: String,
    pub response: CancelResponseBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelResponseBody {
    #[serde(rename = "type")]
    pub kind: String,
    pub data: CancelResponseData,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelResponseData {
    pub statuses: Vec<CancelStatus>,
}

/// Status inside [`TwapOrderResponse`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TwapOrderStatus {
    Running { twap_id: u64 },
    Error { error: String },
}

impl Serialize for TwapOrderStatus {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Running { twap_id } => {
                #[derive(Serialize)]
                struct RunningWire {
                    #[serde(rename = "twapId")]
                    twap_id: u64,
                }
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("running", &RunningWire { twap_id: *twap_id })?;
                map.end()
            }
            Self::Error { error } => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("error", error)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for TwapOrderStatus {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct RunningHelper {
            #[serde(rename = "twapId")]
            twap_id: u64,
        }
        struct TwapOrderStatusVisitor;
        impl<'de> Visitor<'de> for TwapOrderStatusVisitor {
            type Value = TwapOrderStatus;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("{\"running\": {\"twapId\": ...}} or {\"error\": \"...\"}")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let Some(key) = map.next_key::<String>()? else {
                    return Err(de::Error::custom("empty TwapOrderStatus object"));
                };
                match key.as_str() {
                    "running" => {
                        let r: RunningHelper = map.next_value()?;
                        Ok(TwapOrderStatus::Running { twap_id: r.twap_id })
                    }
                    "error" => Ok(TwapOrderStatus::Error {
                        error: map.next_value()?,
                    }),
                    other => Err(de::Error::unknown_field(other, &["running", "error"])),
                }
            }
        }
        deserializer.deserialize_map(TwapOrderStatusVisitor)
    }
}

/// Response for `twapOrder`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwapOrderResponse {
    pub status: String,
    pub response: TwapOrderResponseBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwapOrderResponseBody {
    #[serde(rename = "type")]
    pub kind: String,
    pub data: TwapOrderResponseData,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwapOrderResponseData {
    pub status: TwapOrderStatus,
}

/// Response for `twapCancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwapCancelResponse {
    pub status: String,
    pub response: TwapCancelResponseBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwapCancelResponseBody {
    #[serde(rename = "type")]
    pub kind: String,
    pub data: TwapCancelResponseData,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwapCancelResponseData {
    pub status: CancelStatus,
}

/// Data inside [`TrailingStopResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TrailingStopData {
    Placed { oid: u64 },
    Error { error: String },
}

/// Response for `trailingStop`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrailingStopResponse {
    pub status: String,
    pub response: TrailingStopResponseBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrailingStopResponseBody {
    #[serde(rename = "type")]
    pub kind: String,
    pub data: TrailingStopData,
}

/// Response for `createSubAccount`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSubAccountResponse {
    pub status: String,
    pub response: CreateSubAccountResponseBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSubAccountResponseBody {
    #[serde(rename = "type")]
    pub kind: String,
    pub data: String,
}

/// Response for `createVault`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateVaultResponse {
    pub status: String,
    pub response: CreateVaultResponseBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateVaultResponseBody {
    #[serde(rename = "type")]
    pub kind: String,
    pub data: String,
}

// ============================================================================
// Order, Modify, Cancel, TWAP, Trailing Stop & Position Primitives
// ============================================================================

/// Limit order time-in-force.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Tif {
    Gtc,
    Ioc,
    Alo,
    FrontendMarket,
}

impl Tif {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gtc => "Gtc",
            Self::Ioc => "Ioc",
            Self::Alo => "Alo",
            Self::FrontendMarket => "FrontendMarket",
        }
    }
}

/// Trigger order TP/SL discriminator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TriggerTpsl {
    #[serde(rename = "tp")]
    Tp,
    #[serde(rename = "sl")]
    Sl,
}

/// Order type (`limit` or `trigger`), matching exact Hyperliquid wire format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderType {
    #[serde(rename = "limit")]
    Limit { tif: Tif },
    #[serde(rename = "trigger")]
    Trigger {
        #[serde(rename = "isMarket")]
        is_market: bool,
        #[serde(rename = "triggerPx")]
        trigger_px: String,
        tpsl: TriggerTpsl,
    },
}

/// Canonical wire representation of a single order.
/// Field order (`a, b, p, s, r, t, c?`) MUST match Hyperliquid msgpack spec verbatim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderWire {
    pub a: u64,
    pub b: bool,
    pub p: String,
    pub s: String,
    pub r: bool,
    pub t: OrderType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub c: Option<String>,
}

/// Order grouping strategy (`"na"`, `"normalTpsl"`, `"positionTpsl"`, or `{"p": u64}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum OrderGrouping {
    #[default]
    Na,
    NormalTpsl,
    PositionTpsl,
    Priority {
        p: u64,
    },
}

impl Serialize for OrderGrouping {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match *self {
            Self::Na => serializer.serialize_str("na"),
            Self::NormalTpsl => serializer.serialize_str("normalTpsl"),
            Self::PositionTpsl => serializer.serialize_str("positionTpsl"),
            Self::Priority { p } => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("p", &p)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for OrderGrouping {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct GroupingVisitor;
        impl<'de> Visitor<'de> for GroupingVisitor {
            type Value = OrderGrouping;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("\"na\", \"normalTpsl\", \"positionTpsl\", or {\"p\": u64}")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                match v {
                    "na" => Ok(OrderGrouping::Na),
                    "normalTpsl" => Ok(OrderGrouping::NormalTpsl),
                    "positionTpsl" => Ok(OrderGrouping::PositionTpsl),
                    other => Err(E::unknown_variant(
                        other,
                        &["na", "normalTpsl", "positionTpsl"],
                    )),
                }
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let Some(key) = map.next_key::<String>()? else {
                    return Err(de::Error::custom("empty OrderGrouping object"));
                };
                if key == "p" {
                    let p: u64 = map.next_value()?;
                    Ok(OrderGrouping::Priority { p })
                } else {
                    Err(de::Error::unknown_field(&key, &["p"]))
                }
            }
        }
        deserializer.deserialize_any(GroupingVisitor)
    }
}

/// Sub-builder fee split entry (`{ b, s }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubBuilder {
    pub b: String,
    pub s: u64,
}

/// Optional builder fee configuration on `order` (`{ b, f, s? }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuilderFee {
    pub b: String,
    pub f: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub s: Option<Vec<SubBuilder>>,
}

/// Ergonomic order parameter supporting either raw asset ID `a` or `coin` symbol resolution
/// on `ExchangeClient` (`coin` overrides `a` when set).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderParams {
    #[serde(default)]
    pub a: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coin: Option<String>,
    pub b: bool,
    pub p: String,
    pub s: String,
    pub r: bool,
    pub t: OrderType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub c: Option<String>,
}

impl From<OrderWire> for OrderParams {
    #[inline]
    fn from(w: OrderWire) -> Self {
        Self {
            a: w.a,
            coin: None,
            b: w.b,
            p: w.p,
            s: w.s,
            r: w.r,
            t: w.t,
            c: w.c,
        }
    }
}

impl TryFrom<OrderParams> for OrderWire {
    type Error = HyperliquidError;

    fn try_from(p: OrderParams) -> Result<Self> {
        if let Some(coin) = p.coin {
            return Err(HyperliquidError::validation(format!(
                "Raw order builder does not resolve coin symbol \"{coin}\"; pass raw asset ID `a` or use ExchangeClient"
            )));
        }
        Ok(Self {
            a: p.a,
            b: p.b,
            p: p.p,
            s: p.s,
            r: p.r,
            t: p.t,
            c: p.c,
        })
    }
}

/// Parameters for `order`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderRequestParams {
    pub orders: Vec<OrderParams>,
    #[serde(default)]
    pub grouping: Option<OrderGrouping>,
    #[serde(default)]
    pub builder: Option<BuilderFee>,
}

/// Single modification item for `batchModify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModifyItem {
    pub oid: OidOrCloid,
    pub order: OrderParams,
}

/// Parameters for `modify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModifyParams {
    pub oid: OidOrCloid,
    pub order: OrderParams,
    #[serde(default)]
    pub a: Option<bool>,
}

/// Parameters for `batchModify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchModifyParams {
    pub modifies: Vec<ModifyItem>,
    #[serde(default)]
    pub a: Option<bool>,
}

/// Single cancel item for `cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelItem {
    #[serde(default)]
    pub a: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coin: Option<String>,
    pub o: u64,
}

/// Parameters for `cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelParams {
    pub cancels: Vec<CancelItem>,
    #[serde(default)]
    pub f: Option<bool>,
}

/// Single cancel item for `cancelByCloid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelByCloidItem {
    #[serde(default)]
    pub asset: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coin: Option<String>,
    pub cloid: String,
}

/// Parameters for `cancelByCloid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelByCloidParams {
    pub cancels: Vec<CancelByCloidItem>,
    #[serde(default)]
    pub f: Option<bool>,
}

/// Canonical wire struct for `twap` inside `twapOrder` (`a, b, s, r, m, t`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwapWire {
    pub a: u64,
    pub b: bool,
    pub s: String,
    pub r: bool,
    pub m: u64,
    pub t: bool,
}

/// Ergonomic TWAP parameters with optional `coin` symbol resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwapParams {
    #[serde(default)]
    pub a: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coin: Option<String>,
    pub b: bool,
    pub s: String,
    pub r: bool,
    pub m: u64,
    pub t: bool,
}

impl From<TwapWire> for TwapParams {
    fn from(w: TwapWire) -> Self {
        Self {
            a: w.a,
            coin: None,
            b: w.b,
            s: w.s,
            r: w.r,
            m: w.m,
            t: w.t,
        }
    }
}

/// Optional target price condition inside [`TwapDetails`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwapTargetPrice {
    pub p: String,
    pub a: bool,
}

/// Optional `details` object inside `twapOrder` (`{ t: { p, a } | null, s: UnsignedDecimal | null }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwapDetails {
    pub t: Option<TwapTargetPrice>,
    pub s: Option<String>,
}

/// Parameters for `twapOrder`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwapOrderParams {
    pub twap: TwapParams,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<TwapDetails>,
}

/// Parameters for `twapCancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwapCancelParams {
    #[serde(default)]
    pub a: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coin: Option<String>,
    pub t: u64,
}

/// Retracement specification for `trailingStop` (`{ pct }` or `{ px }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TrailingStopRetracement {
    Pct { pct: String },
    Px { px: String },
}

/// Parameters for `trailingStop`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrailingStopParams {
    #[serde(default)]
    pub asset: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coin: Option<String>,
    #[serde(rename = "isBuy")]
    pub is_buy: bool,
    pub sz: String,
    #[serde(rename = "reduceOnly")]
    pub reduce_only: bool,
    pub retracement: TrailingStopRetracement,
    #[serde(rename = "activationPx")]
    pub activation_px: Option<String>,
}

/// Parameters for `updateLeverage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateLeverageParams {
    #[serde(default)]
    pub asset: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coin: Option<String>,
    #[serde(rename = "isCross")]
    pub is_cross: bool,
    pub leverage: u64,
}

/// Parameters for `updateIsolatedMargin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateIsolatedMarginParams {
    #[serde(default)]
    pub asset: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coin: Option<String>,
    #[serde(rename = "isBuy")]
    pub is_buy: bool,
    pub ntli: i64,
}

/// Parameters for `topUpIsolatedOnlyMargin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopUpIsolatedOnlyMarginParams {
    #[serde(default)]
    pub asset: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coin: Option<String>,
    pub leverage: String,
}

/// Operation discriminator for `borrowLend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BorrowLendOperation {
    Supply,
    Withdraw,
    Repay,
    Borrow,
}

/// Parameters for `borrowLend`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BorrowLendParams {
    pub operation: BorrowLendOperation,
    pub token: u64,
    pub amount: Option<String>,
}

/// Parameters for `scheduleCancel`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScheduleCancelParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<u64>,
}

// ============================================================================
// User-Signed Parameter Types
// ============================================================================

/// Parameters for `approveAgent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApproveAgentParams {
    #[serde(rename = "agentAddress")]
    pub agent_address: String,
    #[serde(rename = "agentName")]
    pub agent_name: Option<String>,
}

/// Parameters for `approveBuilderFee`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApproveBuilderFeeParams {
    #[serde(rename = "maxFeeRate")]
    pub max_fee_rate: String,
    pub builder: String,
}

/// Parameters for `cDeposit` / `stakingDeposit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CDepositParams {
    pub wei: u64,
}
pub type StakingDepositParams = CDepositParams;

/// Parameters for `cWithdraw` / `stakingWithdraw`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CWithdrawParams {
    pub wei: u64,
}
pub type StakingWithdrawParams = CWithdrawParams;

/// Multi-sig configuration payload for `convertToMultiSigUser`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiSigSignersConfig {
    #[serde(rename = "authorizedUsers")]
    pub authorized_users: Vec<String>,
    pub threshold: u64,
}

/// Input variants for `convertToMultiSigUser.signers`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultiSigSignersInput {
    /// Structured multi-sig signer configuration (`authorizedUsers` sorted & lowercased, `threshold` in `1..=10`).
    Signers(MultiSigSignersConfig),
    /// Disable multi-sig and revert to a single-sig user (`"null"`).
    Null,
    /// Pre-serialized JSON string (`"null"` or `{"authorizedUsers":[...],"threshold":N}`), validated and re-canonicalized.
    RawJson(String),
}

/// Parameters for `convertToMultiSigUser`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertToMultiSigUserParams {
    pub signers: MultiSigSignersInput,
}

/// Parameters for `linkStakingUser`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkStakingUserParams {
    pub user: String,
    #[serde(rename = "isFinalize")]
    pub is_finalize: bool,
}

/// Parameters for `sendAsset`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendAssetParams {
    pub destination: String,
    #[serde(rename = "sourceDex")]
    pub source_dex: String,
    #[serde(rename = "destinationDex")]
    pub destination_dex: String,
    pub token: String,
    pub amount: String,
    #[serde(rename = "fromSubAccount", default)]
    pub from_sub_account: Option<String>,
}

/// Address encoding for `sendToEvmWithData`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AddressEncoding {
    Hex,
    Base58,
}

/// Parameters for `sendToEvmWithData`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendToEvmWithDataParams {
    pub token: String,
    pub amount: String,
    #[serde(rename = "sourceDex")]
    pub source_dex: String,
    #[serde(rename = "destinationRecipient")]
    pub destination_recipient: String,
    #[serde(rename = "addressEncoding")]
    pub address_encoding: AddressEncoding,
    #[serde(rename = "destinationChainId")]
    pub destination_chain_id: u32,
    #[serde(rename = "gasLimit")]
    pub gas_limit: u64,
    pub data: String,
}

/// Parameters for `spotSend`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpotSendParams {
    pub destination: String,
    pub token: String,
    pub amount: String,
}

/// Parameters for `stakingLinkDisableTradingUser`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StakingLinkDisableTradingUserParams {
    #[serde(rename = "tradingUser")]
    pub trading_user: String,
}

/// Parameters for `tokenDelegate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenDelegateParams {
    pub validator: String,
    pub wei: u64,
    #[serde(rename = "isUndelegate")]
    pub is_undelegate: bool,
}

/// Parameters for `usdClassTransfer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsdClassTransferParams {
    pub amount: String,
    #[serde(rename = "toPerp")]
    pub to_perp: bool,
}

/// Parameters for `usdSend`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsdSendParams {
    pub destination: String,
    pub amount: String,
}

/// Parameters for `userDexAbstraction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserDexAbstractionParams {
    pub user: String,
    pub enabled: bool,
}

/// Parameters for `userPortfolioMargin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPortfolioMarginParams {
    pub user: String,
    pub enabled: bool,
}

/// Abstraction mode for `userSetAbstraction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UserAbstraction {
    #[serde(rename = "disabled")]
    Disabled,
    #[serde(rename = "unifiedAccount")]
    UnifiedAccount,
    #[serde(rename = "portfolioMargin")]
    PortfolioMargin,
    #[serde(rename = "dexAbstraction")]
    DexAbstraction,
}

impl UserAbstraction {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::UnifiedAccount => "unifiedAccount",
            Self::PortfolioMargin => "portfolioMargin",
            Self::DexAbstraction => "dexAbstraction",
        }
    }
}

/// Parameters for `userSetAbstraction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSetAbstractionParams {
    pub user: String,
    pub abstraction: UserAbstraction,
}

/// Parameters for `withdraw3` / `withdraw`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Withdraw3Params {
    pub destination: String,
    pub amount: String,
}
pub type WithdrawParams = Withdraw3Params;

// ============================================================================
// Remaining L1 Action Parameter Types
// ============================================================================

/// Action payload for `activateOutcomeDeployer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivateOutcomeDeployerAction {
    Activate { venue_name: String },
    Deactivate,
}

/// Parameters for `agentSendAsset` (L1 action; `nonce` injected at execution time).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSendAssetParams {
    pub destination: String,
    #[serde(rename = "sourceDex")]
    pub source_dex: String,
    #[serde(rename = "destinationDex")]
    pub destination_dex: String,
    pub token: String,
    pub amount: String,
    #[serde(rename = "fromSubAccount", default)]
    pub from_sub_account: Option<String>,
}

/// Abstraction discriminator for `agentSetAbstraction` (`"i"`, `"u"`, `"p"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AgentAbstraction {
    #[serde(rename = "i")]
    I,
    #[serde(rename = "u")]
    U,
    #[serde(rename = "p")]
    P,
}

impl AgentAbstraction {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::I => "i",
            Self::U => "u",
            Self::P => "p",
        }
    }
}

/// Parameters for `agentSetAbstraction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSetAbstractionParams {
    pub abstraction: AgentAbstraction,
}

/// Role for `authorizeAqav2Role`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Aqav2Role {
    Technical,
    Treasury,
}

/// Parameters for `authorizeAqav2Role`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizeAqav2RoleParams {
    pub token: u64,
    pub role: Aqav2Role,
}

/// Parameters for `cDeposit2` (L1 action).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CDeposit2Params {
    pub wei: u64,
}

/// Parameters for `createSubAccount`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSubAccountParams {
    pub name: String,
}

/// Parameters for `createVault` (`nonce` injected at execution time).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateVaultParams {
    pub name: String,
    pub description: String,
    #[serde(rename = "initialUsd")]
    pub initial_usd: u64,
}

/// Action payload for `cSignerAction` / `validatorSignerAction` (`"type": "CSignerAction"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CSignerAction {
    JailSelf,
    UnjailSelf,
}
pub type ValidatorSignerAction = CSignerAction;

/// Validator node IP wrapper (`{ "Ip": "..." }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorNodeIp {
    #[serde(rename = "Ip")]
    pub ip: String,
}

/// Payload for `CValidatorAction::ChangeProfile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeValidatorProfile {
    pub node_ip: Option<ValidatorNodeIp>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub unjailed: bool,
    pub disable_delegations: Option<bool>,
    pub commission_bps: Option<u64>,
    pub signer: Option<String>,
}

/// Profile nested inside `CValidatorAction::Register`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorProfile {
    pub node_ip: ValidatorNodeIp,
    pub name: String,
    pub description: String,
    pub delegations_disabled: bool,
    pub commission_bps: u64,
    pub signer: String,
}

/// Payload for `CValidatorAction::Register`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterValidator {
    pub profile: ValidatorProfile,
    pub unjailed: bool,
    pub initial_wei: u64,
}

/// Action payload for `cValidatorAction` / `validatorAction` (`"type": "CValidatorAction"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CValidatorAction {
    ChangeProfile(ChangeValidatorProfile),
    Register(RegisterValidator),
    Unregister,
}
pub type ValidatorAction = CValidatorAction;

/// Parameters for `evmUserModify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvmUserModifyParams {
    #[serde(rename = "usingBigBlocks")]
    pub using_big_blocks: bool,
}

/// Input discriminator for `finalizeEvmContract`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinalizeEvmContractInput {
    Create { nonce: u64 },
    FirstStorageSlot,
    CustomStorageSlot,
}

/// Parameters for `finalizeEvmContract`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalizeEvmContractParams {
    pub token: u64,
    pub input: FinalizeEvmContractInput,
}

/// Parameters for `gossipPriorityBid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GossipPriorityBidParams {
    #[serde(rename = "slotId")]
    pub slot_id: u64,
    pub ip: String,
    #[serde(rename = "maxGas")]
    pub max_gas: u64,
}

/// Parameters for `hip3LiquidatorTransfer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hip3LiquidatorTransferParams {
    pub dex: String,
    pub ntl: u64,
    #[serde(rename = "isDeposit")]
    pub is_deposit: bool,
}

/// Parameters for `noop` (explicit nonce; bypasses `NonceManager`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoopParams {
    pub nonce: u64,
}

/// Parameters for `registerReferrer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterReferrerParams {
    pub code: String,
}

/// Parameters for `reserveRequestWeight`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReserveRequestWeightParams {
    pub weight: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
}

/// Parameters for `setDisplayName`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetDisplayNameParams {
    #[serde(rename = "displayName")]
    pub display_name: String,
}

/// Parameters for `setReferrer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetReferrerParams {
    pub code: String,
}

/// Nested payload for `spotUser`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToggleSpotDusting {
    #[serde(rename = "optOut")]
    pub opt_out: bool,
}

/// Parameters for `spotUser`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpotUserParams {
    #[serde(rename = "toggleSpotDusting")]
    pub toggle_spot_dusting: ToggleSpotDusting,
}

/// Parameters for `subAccountModify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubAccountModifyParams {
    #[serde(rename = "subAccountUser")]
    pub sub_account_user: String,
    pub name: String,
}

/// Parameters for `subAccountSpotTransfer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubAccountSpotTransferParams {
    #[serde(rename = "subAccountUser")]
    pub sub_account_user: String,
    #[serde(rename = "isDeposit")]
    pub is_deposit: bool,
    pub token: String,
    pub amount: String,
}

/// Parameters for `subAccountTransfer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubAccountTransferParams {
    #[serde(rename = "subAccountUser")]
    pub sub_account_user: String,
    #[serde(rename = "isDeposit")]
    pub is_deposit: bool,
    pub usd: u64,
}

/// Action payload for `userOutcome`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserOutcomeAction {
    SplitOutcome {
        outcome: u64,
        amount: String,
    },
    MergeOutcome {
        outcome: u64,
        amount: Option<String>,
    },
    MergeQuestion {
        question: u64,
        amount: Option<String>,
    },
    NegateOutcome {
        question: u64,
        outcome: u64,
        amount: String,
    },
}

/// Parameters for `validatorL1Stream`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorL1StreamParams {
    #[serde(rename = "riskFreeRate")]
    pub risk_free_rate: String,
}

/// Parameters for `vaultDistribute`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultDistributeParams {
    #[serde(rename = "vaultAddress")]
    pub vault_address: String,
    pub usd: u64,
}

/// Parameters for `vaultModify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultModifyParams {
    #[serde(rename = "vaultAddress")]
    pub vault_address: String,
    #[serde(rename = "allowDeposits")]
    pub allow_deposits: Option<bool>,
    #[serde(rename = "alwaysCloseOnWithdraw")]
    pub always_close_on_withdraw: Option<bool>,
}

/// Parameters for `vaultTransfer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultTransferParams {
    #[serde(rename = "vaultAddress")]
    pub vault_address: String,
    #[serde(rename = "isDeposit")]
    pub is_deposit: bool,
    pub usd: u64,
}

// ============================================================================
// Outcome Deploy Types (`outcomeDeploy`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomeTemplateInstance {
    pub id: String,
    #[serde(rename = "keywordToValue")]
    pub keyword_to_value: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomeTemplateWithFeeScale {
    pub id: String,
    #[serde(rename = "keywordToValue")]
    pub keyword_to_value: Vec<(String, String)>,
    #[serde(rename = "deployerFeeScale")]
    pub deployer_fee_scale: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomeSettlement {
    pub outcome: u64,
    #[serde(rename = "settleFraction")]
    pub settle_fraction: String,
    pub details: String,
    #[serde(rename = "nameAndDescription")]
    pub name_and_description: (String, String),
    #[serde(rename = "sideNames")]
    pub side_names: (String, String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OutcomeSubDeployerVariant {
    #[serde(rename = "registerStandaloneOutcomeFromTemplate")]
    RegisterStandaloneOutcomeFromTemplate,
    #[serde(rename = "registerQuestionFromTemplate")]
    RegisterQuestionFromTemplate,
    #[serde(rename = "registerAndAssociateNamedOutcomeFromTemplate")]
    RegisterAndAssociateNamedOutcomeFromTemplate,
    #[serde(rename = "settleOutcome")]
    SettleOutcome,
    #[serde(rename = "settleQuestion")]
    SettleQuestion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomeSubDeployer {
    pub variant: OutcomeSubDeployerVariant,
    pub user: String,
    pub allowed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutcomeDeployOperation {
    RegisterStandaloneOutcomeFromTemplate(OutcomeTemplateWithFeeScale),
    RegisterQuestionFromTemplate {
        question_template_instance: OutcomeTemplateWithFeeScale,
        named_outcome_template_instances: Vec<OutcomeTemplateInstance>,
    },
    SettleOutcome(OutcomeSettlement),
    SettleQuestion2 {
        question: u64,
        outcome_settlements: Vec<OutcomeSettlement>,
        name_and_description: (String, String),
    },
    RegisterAndAssociateNamedOutcomeFromTemplate {
        question: u64,
        named_outcome_template_instance: OutcomeTemplateInstance,
    },
    SetSubDeployers(Vec<OutcomeSubDeployer>),
}

/// Parameters for `outcomeDeploy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutcomeDeployParams {
    pub venue: String,
    pub operation: OutcomeDeployOperation,
}

// ============================================================================
// Perp Deploy Types (`perpDeploy` — all 22 variants)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PerpMarginMode {
    #[serde(rename = "strictIsolated")]
    StrictIsolated,
    #[serde(rename = "noCross")]
    NoCross,
    #[serde(rename = "normal")]
    Normal,
}

/// Funding premium formula mode for `perpDeploy.setFundingPremiumFormulas`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PerpFundingPremiumFormula {
    /// Impact spread formula (`"s"`).
    #[serde(rename = "s")]
    S,
    /// Impact mid formula (`"m"`).
    #[serde(rename = "m")]
    M,
}

impl PerpFundingPremiumFormula {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::S => "s",
            Self::M => "m",
        }
    }
}

/// HIP-3* schema options on `PerpDeploySchema` (`registerAsset` / `registerAsset2`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hip3StarSchemaInput {
    /// When `true`, users with portfolio margin enabled are restricted to reduce-only actions on this DEX.
    #[serde(rename = "blockPortfolioMargin")]
    pub block_portfolio_margin: bool,
}

fn deserialize_optional_nullable<'de, D, T>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerpDeploySchema {
    #[serde(rename = "fullName")]
    pub full_name: String,
    #[serde(rename = "collateralToken")]
    pub collateral_token: u64,
    #[serde(rename = "oracleUpdater")]
    pub oracle_updater: Option<String>,
    #[serde(rename = "isStar", default, skip_serializing_if = "Option::is_none")]
    pub is_star: Option<bool>,
    #[serde(
        rename = "starSchema",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_nullable"
    )]
    pub star_schema: Option<Option<Hip3StarSchemaInput>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerpRegisterAsset2Request {
    pub coin: String,
    #[serde(rename = "szDecimals")]
    pub sz_decimals: u64,
    #[serde(rename = "oraclePx")]
    pub oracle_px: String,
    #[serde(rename = "marginTableId")]
    pub margin_table_id: u64,
    #[serde(rename = "marginMode")]
    pub margin_mode: PerpMarginMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerpRegisterAssetRequest {
    pub coin: String,
    #[serde(rename = "szDecimals")]
    pub sz_decimals: u64,
    #[serde(rename = "oraclePx")]
    pub oracle_px: String,
    #[serde(rename = "marginTableId")]
    pub margin_table_id: u64,
    #[serde(rename = "onlyIsolated")]
    pub only_isolated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerpDeployerFee {
    pub scale: String,
    #[serde(rename = "growthMode")]
    pub growth_mode: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerpMarginTier {
    #[serde(rename = "lowerBound")]
    pub lower_bound: u64,
    #[serde(rename = "maxLeverage")]
    pub max_leverage: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerpMarginTable {
    pub description: String,
    #[serde(rename = "marginTiers")]
    pub margin_tiers: Vec<PerpMarginTier>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Hip3StarSubDeployerVariant {
    #[serde(rename = "modifyApproval")]
    ModifyApproval,
    #[serde(rename = "modifyBackstopLiquidatorApproval")]
    ModifyBackstopLiquidatorApproval,
    #[serde(rename = "setReduceOnly")]
    SetReduceOnly,
    #[serde(rename = "cancel")]
    Cancel,
    #[serde(rename = "cancelAll")]
    CancelAll,
    #[serde(rename = "order")]
    Order,
    #[serde(rename = "sendAsset")]
    SendAsset,
    #[serde(rename = "setOracle")]
    SetOracle,
    #[serde(rename = "blockPortfolioMargin")]
    BlockPortfolioMargin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PerpSubDeployerVariant {
    Named(String),
    Hip3Star(Hip3StarSubDeployerVariant),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerpSubDeployer {
    pub variant: PerpSubDeployerVariant,
    pub user: String,
    pub allowed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StarProxyOperation {
    ModifyApproval(bool),
    ModifyBackstopLiquidatorApproval(bool),
    SetReduceOnly(bool),
    Cancel(CancelParams),
    CancelAll { assets: Option<Option<Vec<u64>>> },
    Order(OrderRequestParams),
    SendAsset { destination: String, amount: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PerpDeployStarOperation {
    SetOracle {
        oracle_pxs: Vec<(String, String)>,
    },
    /// Restrict or restore portfolio-margin users to reduce-only actions on this HIP-3* venue.
    BlockPortfolioMargin(bool),
    Proxy {
        user: String,
        operation: StarProxyOperation,
    },
}

/// All 22 variants of `perpDeploy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PerpDeployAction {
    RegisterAsset2 {
        max_gas: Option<u64>,
        asset_request: PerpRegisterAsset2Request,
        dex: String,
        schema: Option<PerpDeploySchema>,
    },
    RegisterAsset {
        max_gas: Option<u64>,
        asset_request: PerpRegisterAssetRequest,
        dex: String,
        schema: Option<PerpDeploySchema>,
    },
    SetOracle {
        dex: String,
        oracle_pxs: Vec<(String, String)>,
        mark_pxs: Vec<Vec<(String, String)>>,
        external_perp_pxs: Vec<(String, String)>,
    },
    SetFundingMultipliers(Vec<(String, String)>),
    SetFundingInterestRates(Vec<(String, String)>),
    SetFundingClamps(Vec<(String, String)>),
    /// Sorted asset/premium-formula tuples (`"s"` = impact spread, `"m"` = impact mid).
    SetFundingPremiumFormulas(Vec<(String, PerpFundingPremiumFormula)>),
    /// Sorted asset/external-perp-price-bound tuples (`None` restores the default bound).
    SetExternalPerpPxBounds(Vec<(String, Option<String>)>),
    SetDeployerFees(Vec<(String, PerpDeployerFee)>),
    HaltTrading {
        coin: String,
        is_halted: bool,
    },
    SetMarginTableIds(Vec<(String, u64)>),
    InsertMarginTable {
        dex: String,
        margin_table: PerpMarginTable,
    },
    SetFeeRecipient {
        dex: String,
        fee_recipient: String,
    },
    /// Disable or re-enable fee trials on a HIP-3 DEX.
    SetFeeTrialsDisabled {
        dex: String,
        disabled: bool,
    },
    SetOpenInterestCaps(Vec<(String, Option<u64>)>),
    SetSubDeployers {
        dex: String,
        sub_deployers: Vec<PerpSubDeployer>,
    },
    SetMarginModes(Vec<(String, PerpMarginMode)>),
    SetFeeScale {
        dex: String,
        scale: String,
    },
    SetGrowthModes(Vec<(String, bool)>),
    SetPerpAnnotation {
        coin: String,
        category: String,
        description: String,
        display_name: Option<String>,
        keywords: Vec<String>,
    },
    Star {
        dex: String,
        operation: PerpDeployStarOperation,
    },
    DisableDex(String),
}

// ============================================================================
// Spot Deploy Types (`spotDeploy` — all 14 variants)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpotTokenSpec {
    pub name: String,
    #[serde(rename = "szDecimals")]
    pub sz_decimals: u64,
    #[serde(rename = "weiDecimals")]
    pub wei_decimals: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpotTokenAnnotation {
    pub category: String,
    pub description: String,
    #[serde(rename = "displayName")]
    pub display_name: Option<String>,
    pub keywords: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpotDeployOutcome {
    RegisterStandaloneOutcomeFromTemplate(OutcomeTemplateInstance),
    RegisterQuestionFromTemplate {
        question_template_instance: OutcomeTemplateInstance,
        named_outcome_template_instances: Vec<OutcomeTemplateInstance>,
    },
    SettleOutcome(OutcomeSettlement),
    SettleQuestion2 {
        question: u64,
        outcome_settlements: Vec<OutcomeSettlement>,
        name_and_description: (String, String),
    },
}

/// All 14 variants of `spotDeploy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpotDeployAction {
    RegisterToken2 {
        spec: SpotTokenSpec,
        max_gas: u64,
        full_name: Option<String>,
    },
    UserGenesis {
        token: u64,
        user_and_wei: Vec<(String, String)>,
        existing_token_and_wei: Vec<(u64, String)>,
        blacklist_users: Option<Vec<(String, bool)>>,
    },
    Genesis {
        token: u64,
        max_supply: String,
        no_hyperliquidity: Option<bool>,
    },
    RegisterSpot {
        tokens: [u64; 2],
    },
    RegisterHyperliquidity {
        spot: u64,
        start_px: String,
        order_sz: String,
        n_orders: u64,
        n_seeded_levels: Option<u64>,
    },
    SetDeployerTradingFeeShare {
        token: u64,
        share: String,
    },
    EnableQuoteToken {
        token: u64,
    },
    DisableQuoteToken {
        token: u64,
    },
    EnableAlignedQuoteToken {
        token: u64,
    },
    DisableAlignedQuoteToken {
        token: u64,
    },
    SetTokenAnnotation {
        token: u64,
        annotation: SpotTokenAnnotation,
    },
    SetDeployerLabel {
        label: String,
    },
    RequestEvmContract {
        token: u64,
        address: String,
        evm_extra_wei_decimals: i64,
    },
    Outcome(SpotDeployOutcome),
}

// ============================================================================
// Validation & Canonical Wire Serialization Helpers
// ============================================================================

#[inline]
fn val_address(s: &str, skip: bool) -> Result<String> {
    if skip {
        Ok(s.to_owned())
    } else {
        normalize_address(s)
    }
}

#[inline]
fn val_cloid(s: &str, skip: bool) -> Result<String> {
    if skip {
        Ok(s.to_owned())
    } else {
        normalize_cloid(s)
    }
}

#[inline]
fn val_udec(s: &str, skip: bool) -> Result<String> {
    if skip {
        Ok(s.to_owned())
    } else {
        normalize_unsigned_decimal(s)
    }
}

#[inline]
fn val_pos_udec(s: &str, skip: bool) -> Result<String> {
    if skip {
        return Ok(s.to_owned());
    }
    let norm = normalize_unsigned_decimal(s)?;
    if norm == "0" {
        return Err(HyperliquidError::validation(
            "Value must be greater than zero",
        ));
    }
    Ok(norm)
}

#[inline]
fn val_sdec(s: &str, skip: bool) -> Result<String> {
    if skip {
        Ok(s.to_owned())
    } else {
        normalize_signed_decimal(s)
    }
}

#[inline]
fn val_percent(s: &str, skip: bool) -> Result<String> {
    if skip {
        Ok(s.to_owned())
    } else {
        validate_percent(s)
    }
}

#[inline]
fn val_ip(s: &str, skip: bool) -> Result<String> {
    if !skip && s.parse::<IpAddr>().is_err() {
        return Err(HyperliquidError::validation(format!(
            "Invalid IP address: {s}"
        )));
    }
    Ok(s.to_owned())
}

#[inline]
fn val_venue(s: &str, skip: bool) -> Result<String> {
    if !skip {
        let len = s.len();
        if !(2..=4).contains(&len) || !s.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(HyperliquidError::validation(format!(
                "Invalid venue/label \"{s}\": expected 2-4 lowercase ASCII letters"
            )));
        }
    }
    Ok(s.to_owned())
}

#[inline]
fn val_min_u64(val: u64, min: u64, field: &str, skip: bool) -> Result<u64> {
    if !skip && val < min {
        return Err(HyperliquidError::validation(format!(
            "Invalid {field}: expected >= {min}, received {val}"
        )));
    }
    Ok(val)
}

#[inline]
fn val_range_u64(val: u64, min: u64, max: u64, field: &str, skip: bool) -> Result<u64> {
    if !skip && (val < min || val > max) {
        return Err(HyperliquidError::validation(format!(
            "Invalid {field}: expected in [{min}, {max}], received {val}"
        )));
    }
    Ok(val)
}

#[inline]
fn val_len(s: &str, min: usize, max: usize, field: &str, skip: bool) -> Result<String> {
    if !skip {
        let n = s.chars().count();
        if n < min || n > max {
            return Err(HyperliquidError::validation(format!(
                "Invalid {field} length: expected in [{min}, {max}], received {n}"
            )));
        }
    }
    Ok(s.to_owned())
}

#[inline]
fn val_literal_true_opt(v: Option<bool>, field: &str, skip: bool) -> Result<Option<bool>> {
    if !skip && v == Some(false) {
        return Err(HyperliquidError::validation(format!(
            "Invalid {field}: expected `true` or `None`"
        )));
    }
    Ok(v.filter(|&b| b))
}

#[inline]
fn val_from_sub_account(v: Option<&str>, skip: bool) -> Result<String> {
    match v {
        None | Some("") => Ok(String::new()),
        Some(addr) => val_address(addr, skip),
    }
}

/// Check `valid_until` suffix on `approveAgent.agentName` against `now_ms + 180d`.
/// ALWAYS enforced even under `skip_validation: true`.
fn check_approve_agent_valid_until(
    agent_name: Option<&str>,
    now_ms: i64,
) -> Result<()> {
    let Some(name) = agent_name else {
        return Ok(());
    };
    if let Some((_, digits)) = split_valid_until_suffix(name) {
        let valid_until: u64 = digits.parse().map_err(|_| {
            HyperliquidError::validation(format!(
                "Invalid agent expiration (valid_until): {digits}"
            ))
        })?;
        if (valid_until as i128) > (now_ms as i128) + (MAX_AGENT_EXPIRATION_MS as i128) {
            return Err(HyperliquidError::validation(
                "Agent expiration (valid_until) must be at most 180 days in the future",
            ));
        }
    }
    Ok(())
}

/// Split trailing `" valid_until <digits>"` from `name` (matches `/ valid_until (\d+)$/`).
fn split_valid_until_suffix(name: &str) -> Option<(&str, &str)> {
    const MARKER: &str = " valid_until ";
    let idx = name.rfind(MARKER)?;
    let digits = &name[idx + MARKER.len()..];
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        Some((&name[..idx], digits))
    } else {
        None
    }
}

/// Check `scheduleCancel.time >= now_ms + 5_000`. ALWAYS enforced even under `skip_validation`.
fn check_schedule_cancel_time(time: Option<u64>, now_ms: i64) -> Result<()> {
    if let Some(t) = time {
        if (t as i128) < (now_ms as i128) + (MIN_SCHEDULE_CANCEL_LEAD_MS as i128) {
            return Err(HyperliquidError::validation(
                "Scheduled time must be at least 5 seconds in the future",
            ));
        }
    }
    Ok(())
}

/// Validate a `0x`-prefixed even-length hex bytes string (`/^0x([0-9a-fA-F]{2})*$/`).
fn validate_even_hex_bytes(s: &str) -> Result<String> {
    let Some(rest) = s.strip_prefix("0x") else {
        return Err(HyperliquidError::validation(format!(
            "Invalid hex bytes (expected 0x-prefixed even hex): {s}"
        )));
    };
    if rest.len() % 2 != 0 || !rest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HyperliquidError::validation(format!(
            "Invalid hex bytes (expected 0x-prefixed even hex): {s}"
        )));
    }
    Ok(s.to_owned())
}

/// Validate `usdClassTransfer.amount` (`UnsignedDecimal` or `/^[0-9]+(\.[0-9]+)?\s+subaccount:0x[0-9a-fA-F]{40}$/`).
fn validate_usd_class_amount(s: &str, skip: bool) -> Result<String> {
    if skip {
        return Ok(s.to_owned());
    }
    if let Ok(norm) = normalize_unsigned_decimal(s) {
        return Ok(norm);
    }
    // Check `<num><whitespace>subaccount:0x<40 hex chars>`
    if let Some(sub_pos) = s.find("subaccount:") {
        let prefix = &s[..sub_pos];
        let suffix = &s[sub_pos + "subaccount:".len()..];
        let has_ws = prefix.ends_with(|c: char| c.is_ascii_whitespace());
        let num_part = prefix.trim_end();
        let num_ok = !num_part.is_empty()
            && match num_part.split_once('.') {
                Some((i, f)) => {
                    !i.is_empty()
                        && !f.is_empty()
                        && i.bytes().all(|b| b.is_ascii_digit())
                        && f.bytes().all(|b| b.is_ascii_digit())
                }
                None => num_part.bytes().all(|b| b.is_ascii_digit()),
            };
        let addr_ok = suffix.len() == 42
            && suffix.starts_with("0x")
            && suffix[2..].bytes().all(|b| b.is_ascii_hexdigit());
        if has_ws && num_ok && addr_ok {
            return Ok(s.to_owned());
        }
    }
    Err(HyperliquidError::validation(format!(
        "Invalid usdClassTransfer amount: {s}"
    )))
}

/// Validate & normalize a single [`OrderWire`] and convert to canonical wire `Value`.
pub(crate) fn canonicalize_order_wire(order: &OrderWire, skip: bool) -> Result<OrderWire> {
    let p = val_pos_udec(&order.p, skip)?;
    let s = val_udec(&order.s, skip)?;
    let t = match &order.t {
        OrderType::Limit { tif } => OrderType::Limit { tif: *tif },
        OrderType::Trigger {
            is_market,
            trigger_px,
            tpsl,
        } => OrderType::Trigger {
            is_market: *is_market,
            trigger_px: val_pos_udec(trigger_px, skip)?,
            tpsl: *tpsl,
        },
    };
    let c = match &order.c {
        Some(cloid) => Some(val_cloid(cloid, skip)?),
        None => None,
    };
    Ok(OrderWire {
        a: order.a,
        b: order.b,
        p,
        s,
        r: order.r,
        t,
        c,
    })
}

pub(crate) fn order_wire_to_value(order: &OrderWire) -> Value {
    let t_val = match &order.t {
        OrderType::Limit { tif } => {
            let mut inner = Map::with_capacity(1);
            inner.insert("tif".to_owned(), Value::String(tif.as_str().to_owned()));
            let mut outer = Map::with_capacity(1);
            outer.insert("limit".to_owned(), Value::Object(inner));
            Value::Object(outer)
        }
        OrderType::Trigger {
            is_market,
            trigger_px,
            tpsl,
        } => {
            let mut inner = Map::with_capacity(3);
            inner.insert("isMarket".to_owned(), Value::Bool(*is_market));
            inner.insert("triggerPx".to_owned(), Value::String(trigger_px.clone()));
            inner.insert(
                "tpsl".to_owned(),
                Value::String(
                    match tpsl {
                        TriggerTpsl::Tp => "tp",
                        TriggerTpsl::Sl => "sl",
                    }
                    .to_owned(),
                ),
            );
            let mut outer = Map::with_capacity(1);
            outer.insert("trigger".to_owned(), Value::Object(inner));
            Value::Object(outer)
        }
    };
    let mut m = Map::with_capacity(if order.c.is_some() { 7 } else { 6 });
    m.insert("a".to_owned(), Value::Number(order.a.into()));
    m.insert("b".to_owned(), Value::Bool(order.b));
    m.insert("p".to_owned(), Value::String(order.p.clone()));
    m.insert("s".to_owned(), Value::String(order.s.clone()));
    m.insert("r".to_owned(), Value::Bool(order.r));
    m.insert("t".to_owned(), t_val);
    if let Some(ref c) = order.c {
        m.insert("c".to_owned(), Value::String(c.clone()));
    }
    Value::Object(m)
}

pub(crate) fn canonicalize_builder_fee(builder: &BuilderFee, skip: bool) -> Result<BuilderFee> {
    let b = val_address(&builder.b, skip)?;
    let f = val_range_u64(builder.f, 0, 1_000, "builder.f", skip)?;
    let s = if let Some(ref subs) = builder.s {
        if !skip && (subs.is_empty() || subs.len() > 5) {
            return Err(HyperliquidError::validation(
                "builder.s must contain between 1 and 5 sub-builders",
            ));
        }
        let mut norm_subs = Vec::with_capacity(subs.len());
        let mut sum: u64 = 0;
        for sub in subs {
            let sb = val_address(&sub.b, skip)?;
            let ss = val_range_u64(sub.s, 1, 100_000, "builder.s[].s", skip)?;
            sum = sum.saturating_add(ss);
            norm_subs.push(SubBuilder { b: sb, s: ss });
        }
        if !skip && sum > 100_000 {
            return Err(HyperliquidError::validation(
                "Sub-builder shares must sum to at most 100000 (100%)",
            ));
        }
        Some(norm_subs)
    } else {
        None
    };
    Ok(BuilderFee { b, f, s })
}

pub(crate) fn builder_fee_to_value(builder: &BuilderFee) -> Value {
    let mut m = Map::with_capacity(if builder.s.is_some() { 3 } else { 2 });
    m.insert("b".to_owned(), Value::String(builder.b.clone()));
    m.insert("f".to_owned(), Value::Number(builder.f.into()));
    if let Some(ref subs) = builder.s {
        let arr: Vec<Value> = subs
            .iter()
            .map(|sub| {
                let mut sm = Map::with_capacity(2);
                sm.insert("b".to_owned(), Value::String(sub.b.clone()));
                sm.insert("s".to_owned(), Value::Number(sub.s.into()));
                Value::Object(sm)
            })
            .collect();
        m.insert("s".to_owned(), Value::Array(arr));
    }
    Value::Object(m)
}

pub(crate) fn grouping_to_value(grouping: OrderGrouping) -> Value {
    match grouping {
        OrderGrouping::Na => Value::String("na".to_owned()),
        OrderGrouping::NormalTpsl => Value::String("normalTpsl".to_owned()),
        OrderGrouping::PositionTpsl => Value::String("positionTpsl".to_owned()),
        OrderGrouping::Priority { p } => {
            let mut m = Map::with_capacity(1);
            m.insert("p".to_owned(), Value::Number(p.into()));
            Value::Object(m)
        }
    }
}

pub(crate) fn validate_grouping(grouping: OrderGrouping, skip: bool) -> Result<OrderGrouping> {
    if let OrderGrouping::Priority { p } = grouping {
        val_range_u64(p, 0, MAX_PRIORITY_GROUPING_P, "grouping.p", skip)?;
    }
    Ok(grouping)
}

fn oid_to_value(oid: &OidOrCloid, skip: bool) -> Result<Value> {
    match oid {
        OidOrCloid::Oid(n) => Ok(Value::Number((*n).into())),
        OidOrCloid::Cloid(c) => Ok(Value::String(val_cloid(c, skip)?)),
    }
}

// ============================================================================
// Canonical Action Value Builders (exact wire key ordering for ALL 62 actions)
// ============================================================================

/// Single-wallet & multi-sig payload transform for unnamed `approveAgent`: drops `"agentName"`.
pub(crate) fn omit_agent_name_transform(action: &Value) -> Value {
    let Some(obj) = action.as_object() else {
        return action.clone();
    };
    let mut out = Map::with_capacity(obj.len());
    for (k, v) in obj {
        if k != "agentName" {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

/// Multi-sig payload transform for `userSetAbstraction`: maps verbose names to single-char codes.
pub(crate) fn user_set_abstraction_multisig_transform(action: &Value) -> Value {
    let Some(obj) = action.as_object() else {
        return action.clone();
    };
    let mapped = match obj.get("abstraction").and_then(Value::as_str) {
        Some("disabled") => Some("i"),
        Some("unifiedAccount") => Some("u"),
        Some("portfolioMargin") => Some("p"),
        _ => None,
    };
    let Some(code) = mapped else {
        return action.clone();
    };
    let mut out = Map::with_capacity(obj.len());
    for (k, v) in obj {
        if k == "abstraction" {
            out.insert(k.clone(), Value::String(code.to_owned()));
        } else {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

// --- User-Signed action builders (omit type-injected system fields; shell adds signatureChainId/hyperliquidChain/nonce|time) ---

pub(crate) fn wire_approve_agent(
    params: &ApproveAgentParams,
    now_ms: i64,
    skip: bool,
) -> Result<(Value, bool)> {
    // Always enforce +180d guard even when `skip_validation` is true.
    check_approve_agent_valid_until(params.agent_name.as_deref(), now_ms)?;
    let agent_address = val_address(&params.agent_address, skip)?;
    let agent_name = match params.agent_name.as_deref() {
        None | Some("") => String::new(),
        Some(name) => {
            if !skip {
                let base = split_valid_until_suffix(name)
                    .map(|(b, _)| b)
                    .unwrap_or(name);
                let len = base.chars().count();
                if len > 16 {
                    return Err(HyperliquidError::validation(format!(
                        "Invalid length: Expected <= 16 but received {len}"
                    )));
                }
            }
            name.to_owned()
        }
    };
    let is_unnamed = agent_name.is_empty();
    let mut m = Map::with_capacity(3);
    m.insert("type".to_owned(), Value::String("approveAgent".to_owned()));
    m.insert("agentAddress".to_owned(), Value::String(agent_address));
    m.insert("agentName".to_owned(), Value::String(agent_name));
    Ok((Value::Object(m), is_unnamed))
}

pub(crate) fn wire_approve_builder_fee(
    params: &ApproveBuilderFeeParams,
    skip: bool,
) -> Result<Value> {
    let max_fee_rate = val_percent(&params.max_fee_rate, skip)?;
    let builder = val_address(&params.builder, skip)?;
    let mut m = Map::with_capacity(3);
    m.insert(
        "type".to_owned(),
        Value::String("approveBuilderFee".to_owned()),
    );
    m.insert("maxFeeRate".to_owned(), Value::String(max_fee_rate));
    m.insert("builder".to_owned(), Value::String(builder));
    Ok(Value::Object(m))
}

pub(crate) fn wire_c_deposit(params: &CDepositParams, skip: bool) -> Result<Value> {
    let wei = val_min_u64(params.wei, 1, "wei", skip)?;
    let mut m = Map::with_capacity(2);
    m.insert("type".to_owned(), Value::String("cDeposit".to_owned()));
    m.insert("wei".to_owned(), Value::Number(wei.into()));
    Ok(Value::Object(m))
}

fn canonicalize_multi_sig_signers_config(
    cfg: &MultiSigSignersConfig,
    skip: bool,
) -> Result<String> {
    let threshold = val_range_u64(cfg.threshold, 1, 10, "threshold", skip)?;
    let mut users = Vec::with_capacity(cfg.authorized_users.len());
    for u in &cfg.authorized_users {
        users.push(val_address(u, skip)?);
    }
    if !skip {
        users.sort();
    }
    let mut obj = Map::with_capacity(2);
    obj.insert(
        "authorizedUsers".to_owned(),
        Value::Array(users.into_iter().map(Value::String).collect()),
    );
    obj.insert("threshold".to_owned(), Value::Number(threshold.into()));
    Ok(serde_json::to_string(&Value::Object(obj))?)
}

pub(crate) fn wire_convert_to_multi_sig_user(
    params: &ConvertToMultiSigUserParams,
    skip: bool,
) -> Result<Value> {
    let signers_json = match &params.signers {
        MultiSigSignersInput::Null => "null".to_owned(),
        MultiSigSignersInput::Signers(cfg) => canonicalize_multi_sig_signers_config(cfg, skip)?,
        MultiSigSignersInput::RawJson(raw) => {
            if skip {
                raw.clone()
            } else {
                let parsed: Value = serde_json::from_str(raw).map_err(|e| {
                    HyperliquidError::validation(format!("Invalid signers JSON: {e}"))
                })?;
                if parsed.is_null() {
                    "null".to_owned()
                } else {
                    let cfg: MultiSigSignersConfig =
                        serde_json::from_value(parsed).map_err(|e| {
                            HyperliquidError::validation(format!("Invalid signers config: {e}"))
                        })?;
                    canonicalize_multi_sig_signers_config(&cfg, false)?
                }
            }
        }
    };
    let mut m = Map::with_capacity(2);
    m.insert(
        "type".to_owned(),
        Value::String("convertToMultiSigUser".to_owned()),
    );
    m.insert("signers".to_owned(), Value::String(signers_json));
    Ok(Value::Object(m))
}

pub(crate) fn wire_c_withdraw(params: &CWithdrawParams, skip: bool) -> Result<Value> {
    let wei = val_min_u64(params.wei, 1, "wei", skip)?;
    let mut m = Map::with_capacity(2);
    m.insert("type".to_owned(), Value::String("cWithdraw".to_owned()));
    m.insert("wei".to_owned(), Value::Number(wei.into()));
    Ok(Value::Object(m))
}

pub(crate) fn wire_link_staking_user(params: &LinkStakingUserParams, skip: bool) -> Result<Value> {
    let user = val_address(&params.user, skip)?;
    let mut m = Map::with_capacity(3);
    m.insert(
        "type".to_owned(),
        Value::String("linkStakingUser".to_owned()),
    );
    m.insert("user".to_owned(), Value::String(user));
    m.insert("isFinalize".to_owned(), Value::Bool(params.is_finalize));
    Ok(Value::Object(m))
}

pub(crate) fn wire_send_asset(params: &SendAssetParams, skip: bool) -> Result<Value> {
    let destination = val_address(&params.destination, skip)?;
    let amount = val_udec(&params.amount, skip)?;
    let from_sub = val_from_sub_account(params.from_sub_account.as_deref(), skip)?;
    let mut m = Map::with_capacity(7);
    m.insert("type".to_owned(), Value::String("sendAsset".to_owned()));
    m.insert("destination".to_owned(), Value::String(destination));
    m.insert(
        "sourceDex".to_owned(),
        Value::String(params.source_dex.clone()),
    );
    m.insert(
        "destinationDex".to_owned(),
        Value::String(params.destination_dex.clone()),
    );
    m.insert("token".to_owned(), Value::String(params.token.clone()));
    m.insert("amount".to_owned(), Value::String(amount));
    m.insert("fromSubAccount".to_owned(), Value::String(from_sub));
    Ok(Value::Object(m))
}

pub(crate) fn wire_send_to_evm_with_data(
    params: &SendToEvmWithDataParams,
    skip: bool,
) -> Result<Value> {
    let amount = val_udec(&params.amount, skip)?;
    let data = if skip {
        params.data.clone()
    } else {
        validate_even_hex_bytes(&params.data)?
    };
    let encoding = match params.address_encoding {
        AddressEncoding::Hex => "hex",
        AddressEncoding::Base58 => "base58",
    };
    let mut m = Map::with_capacity(9);
    m.insert(
        "type".to_owned(),
        Value::String("sendToEvmWithData".to_owned()),
    );
    m.insert("token".to_owned(), Value::String(params.token.clone()));
    m.insert("amount".to_owned(), Value::String(amount));
    m.insert(
        "sourceDex".to_owned(),
        Value::String(params.source_dex.clone()),
    );
    m.insert(
        "destinationRecipient".to_owned(),
        Value::String(params.destination_recipient.clone()),
    );
    m.insert(
        "addressEncoding".to_owned(),
        Value::String(encoding.to_owned()),
    );
    m.insert(
        "destinationChainId".to_owned(),
        Value::Number((params.destination_chain_id as u64).into()),
    );
    m.insert("gasLimit".to_owned(), Value::Number(params.gas_limit.into()));
    m.insert("data".to_owned(), Value::String(data));
    Ok(Value::Object(m))
}

pub(crate) fn wire_spot_send(params: &SpotSendParams, skip: bool) -> Result<Value> {
    let destination = val_address(&params.destination, skip)?;
    let amount = val_udec(&params.amount, skip)?;
    let mut m = Map::with_capacity(4);
    m.insert("type".to_owned(), Value::String("spotSend".to_owned()));
    m.insert("destination".to_owned(), Value::String(destination));
    m.insert("token".to_owned(), Value::String(params.token.clone()));
    m.insert("amount".to_owned(), Value::String(amount));
    Ok(Value::Object(m))
}

pub(crate) fn wire_staking_link_disable_trading_user(
    params: &StakingLinkDisableTradingUserParams,
    skip: bool,
) -> Result<Value> {
    let trading_user = val_address(&params.trading_user, skip)?;
    let mut m = Map::with_capacity(2);
    m.insert(
        "type".to_owned(),
        Value::String("stakingLinkDisableTradingUser".to_owned()),
    );
    m.insert("tradingUser".to_owned(), Value::String(trading_user));
    Ok(Value::Object(m))
}

pub(crate) fn wire_token_delegate(params: &TokenDelegateParams, skip: bool) -> Result<Value> {
    let validator = val_address(&params.validator, skip)?;
    let wei = val_min_u64(params.wei, 1, "wei", skip)?;
    let mut m = Map::with_capacity(4);
    m.insert("type".to_owned(), Value::String("tokenDelegate".to_owned()));
    m.insert("validator".to_owned(), Value::String(validator));
    m.insert("wei".to_owned(), Value::Number(wei.into()));
    m.insert(
        "isUndelegate".to_owned(),
        Value::Bool(params.is_undelegate),
    );
    Ok(Value::Object(m))
}

pub(crate) fn wire_usd_class_transfer(
    params: &UsdClassTransferParams,
    skip: bool,
) -> Result<Value> {
    let amount = validate_usd_class_amount(&params.amount, skip)?;
    let mut m = Map::with_capacity(3);
    m.insert(
        "type".to_owned(),
        Value::String("usdClassTransfer".to_owned()),
    );
    m.insert("amount".to_owned(), Value::String(amount));
    m.insert("toPerp".to_owned(), Value::Bool(params.to_perp));
    Ok(Value::Object(m))
}

pub(crate) fn wire_usd_send(params: &UsdSendParams, skip: bool) -> Result<Value> {
    let destination = val_address(&params.destination, skip)?;
    let amount = val_udec(&params.amount, skip)?;
    let mut m = Map::with_capacity(3);
    m.insert("type".to_owned(), Value::String("usdSend".to_owned()));
    m.insert("destination".to_owned(), Value::String(destination));
    m.insert("amount".to_owned(), Value::String(amount));
    Ok(Value::Object(m))
}

pub(crate) fn wire_user_dex_abstraction(
    params: &UserDexAbstractionParams,
    skip: bool,
) -> Result<Value> {
    let user = val_address(&params.user, skip)?;
    let mut m = Map::with_capacity(3);
    m.insert(
        "type".to_owned(),
        Value::String("userDexAbstraction".to_owned()),
    );
    m.insert("user".to_owned(), Value::String(user));
    m.insert("enabled".to_owned(), Value::Bool(params.enabled));
    Ok(Value::Object(m))
}

pub(crate) fn wire_user_portfolio_margin(
    params: &UserPortfolioMarginParams,
    skip: bool,
) -> Result<Value> {
    let user = val_address(&params.user, skip)?;
    let mut m = Map::with_capacity(3);
    m.insert(
        "type".to_owned(),
        Value::String("userPortfolioMargin".to_owned()),
    );
    m.insert("user".to_owned(), Value::String(user));
    m.insert("enabled".to_owned(), Value::Bool(params.enabled));
    Ok(Value::Object(m))
}

pub(crate) fn wire_user_set_abstraction(
    params: &UserSetAbstractionParams,
    skip: bool,
) -> Result<Value> {
    let user = val_address(&params.user, skip)?;
    let mut m = Map::with_capacity(3);
    m.insert(
        "type".to_owned(),
        Value::String("userSetAbstraction".to_owned()),
    );
    m.insert("user".to_owned(), Value::String(user));
    m.insert(
        "abstraction".to_owned(),
        Value::String(params.abstraction.as_str().to_owned()),
    );
    Ok(Value::Object(m))
}

pub(crate) fn wire_withdraw3(params: &Withdraw3Params, skip: bool) -> Result<Value> {
    let destination = val_address(&params.destination, skip)?;
    let amount = val_udec(&params.amount, skip)?;
    let mut m = Map::with_capacity(3);
    m.insert("type".to_owned(), Value::String("withdraw3".to_owned()));
    m.insert("destination".to_owned(), Value::String(destination));
    m.insert("amount".to_owned(), Value::String(amount));
    Ok(Value::Object(m))
}

// --- L1-Signed action builders (exact wire field ordering!) ---

pub(crate) fn wire_activate_outcome_deployer(
    action: &ActivateOutcomeDeployerAction,
    skip: bool,
) -> Result<Value> {
    let mut m = Map::with_capacity(2);
    m.insert(
        "type".to_owned(),
        Value::String("activateOutcomeDeployer".to_owned()),
    );
    match action {
        ActivateOutcomeDeployerAction::Activate { venue_name } => {
            let venue = val_venue(venue_name, skip)?;
            let mut inner = Map::with_capacity(1);
            inner.insert("venueName".to_owned(), Value::String(venue));
            m.insert("activate".to_owned(), Value::Object(inner));
        }
        ActivateOutcomeDeployerAction::Deactivate => {
            m.insert("deactivate".to_owned(), Value::Null);
        }
    }
    Ok(Value::Object(m))
}

pub(crate) fn wire_agent_enable_dex_abstraction() -> Value {
    let mut m = Map::with_capacity(1);
    m.insert(
        "type".to_owned(),
        Value::String("agentEnableDexAbstraction".to_owned()),
    );
    Value::Object(m)
}

pub(crate) fn wire_agent_send_asset(params: &AgentSendAssetParams, skip: bool) -> Result<Value> {
    let destination = val_address(&params.destination, skip)?;
    let amount = val_udec(&params.amount, skip)?;
    let from_sub = val_from_sub_account(params.from_sub_account.as_deref(), skip)?;
    let mut m = Map::with_capacity(8);
    m.insert("type".to_owned(), Value::String("agentSendAsset".to_owned()));
    m.insert("destination".to_owned(), Value::String(destination));
    m.insert(
        "sourceDex".to_owned(),
        Value::String(params.source_dex.clone()),
    );
    m.insert(
        "destinationDex".to_owned(),
        Value::String(params.destination_dex.clone()),
    );
    m.insert("token".to_owned(), Value::String(params.token.clone()));
    m.insert("amount".to_owned(), Value::String(amount));
    m.insert("fromSubAccount".to_owned(), Value::String(from_sub));
    m.insert("nonce".to_owned(), Value::Number(0u64.into()));
    Ok(Value::Object(m))
}

pub(crate) fn wire_agent_set_abstraction(params: &AgentSetAbstractionParams) -> Value {
    let mut m = Map::with_capacity(2);
    m.insert(
        "type".to_owned(),
        Value::String("agentSetAbstraction".to_owned()),
    );
    m.insert(
        "abstraction".to_owned(),
        Value::String(params.abstraction.as_str().to_owned()),
    );
    Value::Object(m)
}

pub(crate) fn wire_authorize_aqav2_role(params: &AuthorizeAqav2RoleParams) -> Value {
    let role = match params.role {
        Aqav2Role::Technical => "technical",
        Aqav2Role::Treasury => "treasury",
    };
    let mut m = Map::with_capacity(3);
    m.insert(
        "type".to_owned(),
        Value::String("authorizeAqav2Role".to_owned()),
    );
    m.insert("token".to_owned(), Value::Number(params.token.into()));
    m.insert("role".to_owned(), Value::String(role.to_owned()));
    Value::Object(m)
}

pub(crate) fn wire_batch_modify(params: &BatchModifyParams, skip: bool) -> Result<Value> {
    let mut modifies = Vec::with_capacity(params.modifies.len());
    for item in &params.modifies {
        let oid = oid_to_value(&item.oid, skip)?;
        let order_wire = OrderWire::try_from(item.order.clone())?;
        let canon = canonicalize_order_wire(&order_wire, skip)?;
        let mut entry = Map::with_capacity(2);
        entry.insert("oid".to_owned(), oid);
        entry.insert("order".to_owned(), order_wire_to_value(&canon));
        modifies.push(Value::Object(entry));
    }
    let a = val_literal_true_opt(params.a, "a", skip)?;
    let mut m = Map::with_capacity(if a.is_some() { 3 } else { 2 });
    m.insert("type".to_owned(), Value::String("batchModify".to_owned()));
    m.insert("modifies".to_owned(), Value::Array(modifies));
    if a == Some(true) {
        m.insert("a".to_owned(), Value::Bool(true));
    }
    Ok(Value::Object(m))
}

pub(crate) fn wire_borrow_lend(params: &BorrowLendParams, skip: bool) -> Result<Value> {
    let op = match params.operation {
        BorrowLendOperation::Supply => "supply",
        BorrowLendOperation::Withdraw => "withdraw",
        BorrowLendOperation::Repay => "repay",
        BorrowLendOperation::Borrow => "borrow",
    };
    let amount = match &params.amount {
        Some(a) => Value::String(val_udec(a, skip)?),
        None => Value::Null,
    };
    let mut m = Map::with_capacity(4);
    m.insert("type".to_owned(), Value::String("borrowLend".to_owned()));
    m.insert("operation".to_owned(), Value::String(op.to_owned()));
    m.insert("token".to_owned(), Value::Number(params.token.into()));
    m.insert("amount".to_owned(), amount);
    Ok(Value::Object(m))
}

pub(crate) fn wire_cancel(params: &CancelParams, skip: bool) -> Result<Value> {
    if !skip && params.cancels.is_empty() {
        return Err(HyperliquidError::validation(
            "cancel requires at least 1 cancel entry",
        ));
    }
    let mut cancels = Vec::with_capacity(params.cancels.len());
    for item in &params.cancels {
        if let Some(ref coin) = item.coin {
            return Err(HyperliquidError::validation(format!(
                "Raw cancel builder does not resolve coin symbol \"{coin}\"; pass raw asset ID `a` or use ExchangeClient"
            )));
        }
        let mut entry = Map::with_capacity(2);
        entry.insert("a".to_owned(), Value::Number(item.a.into()));
        entry.insert("o".to_owned(), Value::Number(item.o.into()));
        cancels.push(Value::Object(entry));
    }
    let f = val_literal_true_opt(params.f, "f", skip)?;
    let mut m = Map::with_capacity(if f.is_some() { 3 } else { 2 });
    m.insert("type".to_owned(), Value::String("cancel".to_owned()));
    m.insert("cancels".to_owned(), Value::Array(cancels));
    if f == Some(true) {
        m.insert("f".to_owned(), Value::Bool(true));
    }
    Ok(Value::Object(m))
}

pub(crate) fn wire_cancel_by_cloid(params: &CancelByCloidParams, skip: bool) -> Result<Value> {
    let mut cancels = Vec::with_capacity(params.cancels.len());
    for item in &params.cancels {
        if let Some(ref coin) = item.coin {
            return Err(HyperliquidError::validation(format!(
                "Raw cancelByCloid builder does not resolve coin symbol \"{coin}\"; pass raw asset ID `asset` or use ExchangeClient"
            )));
        }
        let cloid = val_cloid(&item.cloid, skip)?;
        let mut entry = Map::with_capacity(2);
        entry.insert("asset".to_owned(), Value::Number(item.asset.into()));
        entry.insert("cloid".to_owned(), Value::String(cloid));
        cancels.push(Value::Object(entry));
    }
    let f = val_literal_true_opt(params.f, "f", skip)?;
    let mut m = Map::with_capacity(if f.is_some() { 3 } else { 2 });
    m.insert("type".to_owned(), Value::String("cancelByCloid".to_owned()));
    m.insert("cancels".to_owned(), Value::Array(cancels));
    if f == Some(true) {
        m.insert("f".to_owned(), Value::Bool(true));
    }
    Ok(Value::Object(m))
}

pub(crate) fn wire_c_deposit2(params: &CDeposit2Params, skip: bool) -> Result<Value> {
    let wei = val_min_u64(params.wei, 1, "wei", skip)?;
    let mut m = Map::with_capacity(2);
    m.insert("type".to_owned(), Value::String("cDeposit2".to_owned()));
    m.insert("wei".to_owned(), Value::Number(wei.into()));
    Ok(Value::Object(m))
}

pub(crate) fn wire_claim_rewards() -> Value {
    let mut m = Map::with_capacity(1);
    m.insert("type".to_owned(), Value::String("claimRewards".to_owned()));
    Value::Object(m)
}

pub(crate) fn wire_create_sub_account(
    params: &CreateSubAccountParams,
    skip: bool,
) -> Result<Value> {
    let name = val_len(&params.name, 1, 16, "name", skip)?;
    let mut m = Map::with_capacity(2);
    m.insert(
        "type".to_owned(),
        Value::String("createSubAccount".to_owned()),
    );
    m.insert("name".to_owned(), Value::String(name));
    Ok(Value::Object(m))
}

pub(crate) fn wire_create_vault(params: &CreateVaultParams, skip: bool) -> Result<Value> {
    let name = val_len(&params.name, 3, 50, "name", skip)?;
    let description = val_len(&params.description, 10, 250, "description", skip)?;
    let initial_usd = val_min_u64(
        params.initial_usd,
        MIN_CREATE_VAULT_INITIAL_USD,
        "initialUsd",
        skip,
    )?;
    let mut m = Map::with_capacity(5);
    m.insert("type".to_owned(), Value::String("createVault".to_owned()));
    m.insert("name".to_owned(), Value::String(name));
    m.insert("description".to_owned(), Value::String(description));
    m.insert("initialUsd".to_owned(), Value::Number(initial_usd.into()));
    m.insert("nonce".to_owned(), Value::Number(0u64.into()));
    Ok(Value::Object(m))
}

pub(crate) fn wire_c_signer_action(action: CSignerAction) -> Value {
    let mut m = Map::with_capacity(2);
    m.insert("type".to_owned(), Value::String("CSignerAction".to_owned()));
    match action {
        CSignerAction::JailSelf => {
            m.insert("jailSelf".to_owned(), Value::Null);
        }
        CSignerAction::UnjailSelf => {
            m.insert("unjailSelf".to_owned(), Value::Null);
        }
    }
    Value::Object(m)
}

pub(crate) fn wire_c_validator_action(action: &CValidatorAction, skip: bool) -> Result<Value> {
    let mut m = Map::with_capacity(2);
    m.insert(
        "type".to_owned(),
        Value::String("CValidatorAction".to_owned()),
    );
    match action {
        CValidatorAction::ChangeProfile(cp) => {
            let node_ip = match &cp.node_ip {
                Some(nip) => {
                    let ip = val_ip(&nip.ip, skip)?;
                    let mut im = Map::with_capacity(1);
                    im.insert("Ip".to_owned(), Value::String(ip));
                    Value::Object(im)
                }
                None => Value::Null,
            };
            let signer = match &cp.signer {
                Some(s) => Value::String(val_address(s, skip)?),
                None => Value::Null,
            };
            let mut inner = Map::with_capacity(7);
            inner.insert("node_ip".to_owned(), node_ip);
            inner.insert(
                "name".to_owned(),
                cp.name.clone().map(Value::String).unwrap_or(Value::Null),
            );
            inner.insert(
                "description".to_owned(),
                cp.description
                    .clone()
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            );
            inner.insert("unjailed".to_owned(), Value::Bool(cp.unjailed));
            inner.insert(
                "disable_delegations".to_owned(),
                cp.disable_delegations
                    .map(Value::Bool)
                    .unwrap_or(Value::Null),
            );
            inner.insert(
                "commission_bps".to_owned(),
                cp.commission_bps
                    .map(|n| Value::Number(n.into()))
                    .unwrap_or(Value::Null),
            );
            inner.insert("signer".to_owned(), signer);
            m.insert("changeProfile".to_owned(), Value::Object(inner));
        }
        CValidatorAction::Register(reg) => {
            let ip = val_ip(&reg.profile.node_ip.ip, skip)?;
            let signer = val_address(&reg.profile.signer, skip)?;
            let mut ip_map = Map::with_capacity(1);
            ip_map.insert("Ip".to_owned(), Value::String(ip));

            let mut prof = Map::with_capacity(6);
            prof.insert("node_ip".to_owned(), Value::Object(ip_map));
            prof.insert("name".to_owned(), Value::String(reg.profile.name.clone()));
            prof.insert(
                "description".to_owned(),
                Value::String(reg.profile.description.clone()),
            );
            prof.insert(
                "delegations_disabled".to_owned(),
                Value::Bool(reg.profile.delegations_disabled),
            );
            prof.insert(
                "commission_bps".to_owned(),
                Value::Number(reg.profile.commission_bps.into()),
            );
            prof.insert("signer".to_owned(), Value::String(signer));

            let mut inner = Map::with_capacity(3);
            inner.insert("profile".to_owned(), Value::Object(prof));
            inner.insert("unjailed".to_owned(), Value::Bool(reg.unjailed));
            inner.insert("initial_wei".to_owned(), Value::Number(reg.initial_wei.into()));
            m.insert("register".to_owned(), Value::Object(inner));
        }
        CValidatorAction::Unregister => {
            m.insert("unregister".to_owned(), Value::Null);
        }
    }
    Ok(Value::Object(m))
}

pub(crate) fn wire_evm_user_modify(params: &EvmUserModifyParams) -> Value {
    let mut m = Map::with_capacity(2);
    m.insert("type".to_owned(), Value::String("evmUserModify".to_owned()));
    m.insert(
        "usingBigBlocks".to_owned(),
        Value::Bool(params.using_big_blocks),
    );
    Value::Object(m)
}

pub(crate) fn wire_finalize_evm_contract(params: &FinalizeEvmContractParams) -> Value {
    let input_val = match &params.input {
        FinalizeEvmContractInput::Create { nonce } => {
            let mut inner = Map::with_capacity(1);
            inner.insert("nonce".to_owned(), Value::Number((*nonce).into()));
            let mut outer = Map::with_capacity(1);
            outer.insert("create".to_owned(), Value::Object(inner));
            Value::Object(outer)
        }
        FinalizeEvmContractInput::FirstStorageSlot => Value::String("firstStorageSlot".to_owned()),
        FinalizeEvmContractInput::CustomStorageSlot => {
            Value::String("customStorageSlot".to_owned())
        }
    };
    let mut m = Map::with_capacity(3);
    m.insert(
        "type".to_owned(),
        Value::String("finalizeEvmContract".to_owned()),
    );
    m.insert("token".to_owned(), Value::Number(params.token.into()));
    m.insert("input".to_owned(), input_val);
    Value::Object(m)
}

pub(crate) fn wire_gossip_priority_bid(
    params: &GossipPriorityBidParams,
    skip: bool,
) -> Result<Value> {
    let slot_id = val_range_u64(params.slot_id, 0, 2, "slotId", skip)?;
    let ip = val_ip(&params.ip, skip)?;
    let mut m = Map::with_capacity(4);
    m.insert(
        "type".to_owned(),
        Value::String("gossipPriorityBid".to_owned()),
    );
    m.insert("slotId".to_owned(), Value::Number(slot_id.into()));
    m.insert("ip".to_owned(), Value::String(ip));
    m.insert("maxGas".to_owned(), Value::Number(params.max_gas.into()));
    Ok(Value::Object(m))
}

pub(crate) fn wire_hip3_liquidator_transfer(params: &Hip3LiquidatorTransferParams) -> Value {
    let mut m = Map::with_capacity(4);
    m.insert(
        "type".to_owned(),
        Value::String("hip3LiquidatorTransfer".to_owned()),
    );
    m.insert("dex".to_owned(), Value::String(params.dex.clone()));
    m.insert("ntl".to_owned(), Value::Number(params.ntl.into()));
    m.insert("isDeposit".to_owned(), Value::Bool(params.is_deposit));
    Value::Object(m)
}

pub(crate) fn wire_modify(params: &ModifyParams, skip: bool) -> Result<Value> {
    let oid = oid_to_value(&params.oid, skip)?;
    let order_wire = OrderWire::try_from(params.order.clone())?;
    let canon = canonicalize_order_wire(&order_wire, skip)?;
    let a = val_literal_true_opt(params.a, "a", skip)?;
    let mut m = Map::with_capacity(if a.is_some() { 4 } else { 3 });
    m.insert("type".to_owned(), Value::String("modify".to_owned()));
    m.insert("oid".to_owned(), oid);
    m.insert("order".to_owned(), order_wire_to_value(&canon));
    if a == Some(true) {
        m.insert("a".to_owned(), Value::Bool(true));
    }
    Ok(Value::Object(m))
}

pub(crate) fn wire_noop() -> Value {
    let mut m = Map::with_capacity(1);
    m.insert("type".to_owned(), Value::String("noop".to_owned()));
    Value::Object(m)
}

pub(crate) fn wire_order(params: &OrderRequestParams, skip: bool) -> Result<Value> {
    if !skip && params.orders.is_empty() {
        return Err(HyperliquidError::validation(
            "order requires at least 1 order entry",
        ));
    }
    let mut orders = Vec::with_capacity(params.orders.len());
    for o in &params.orders {
        let wire = OrderWire::try_from(o.clone())?;
        let canon = canonicalize_order_wire(&wire, skip)?;
        orders.push(order_wire_to_value(&canon));
    }
    let grouping = validate_grouping(params.grouping.unwrap_or(OrderGrouping::Na), skip)?;
    let builder = match &params.builder {
        Some(b) => Some(canonicalize_builder_fee(b, skip)?),
        None => None,
    };
    let mut m = Map::with_capacity(if builder.is_some() { 4 } else { 3 });
    m.insert("type".to_owned(), Value::String("order".to_owned()));
    m.insert("orders".to_owned(), Value::Array(orders));
    m.insert("grouping".to_owned(), grouping_to_value(grouping));
    if let Some(ref b) = builder {
        m.insert("builder".to_owned(), builder_fee_to_value(b));
    }
    Ok(Value::Object(m))
}

fn wire_outcome_template(t: &OutcomeTemplateInstance) -> Value {
    let ktv: Vec<Value> = t
        .keyword_to_value
        .iter()
        .map(|(k, v)| Value::Array(vec![Value::String(k.clone()), Value::String(v.clone())]))
        .collect();
    let mut m = Map::with_capacity(2);
    m.insert("id".to_owned(), Value::String(t.id.clone()));
    m.insert("keywordToValue".to_owned(), Value::Array(ktv));
    Value::Object(m)
}

fn val_fee_scale(s: &str, skip: bool) -> Result<String> {
    let norm = val_udec(s, skip)?;
    if !skip {
        let v: f64 = norm.parse().unwrap_or(f64::INFINITY);
        if v > 10.0 {
            return Err(HyperliquidError::validation(
                "Fee scale must be between 0 and 10",
            ));
        }
    }
    Ok(norm)
}

fn wire_outcome_template_with_fee_scale(
    t: &OutcomeTemplateWithFeeScale,
    skip: bool,
) -> Result<Value> {
    let fee = val_fee_scale(&t.deployer_fee_scale, skip)?;
    let ktv: Vec<Value> = t
        .keyword_to_value
        .iter()
        .map(|(k, v)| Value::Array(vec![Value::String(k.clone()), Value::String(v.clone())]))
        .collect();
    let mut m = Map::with_capacity(3);
    m.insert("id".to_owned(), Value::String(t.id.clone()));
    m.insert("keywordToValue".to_owned(), Value::Array(ktv));
    m.insert("deployerFeeScale".to_owned(), Value::String(fee));
    Ok(Value::Object(m))
}

fn wire_outcome_settlement(s: &OutcomeSettlement, skip: bool) -> Result<Value> {
    let frac = val_udec(&s.settle_fraction, skip)?;
    let mut m = Map::with_capacity(5);
    m.insert("outcome".to_owned(), Value::Number(s.outcome.into()));
    m.insert("settleFraction".to_owned(), Value::String(frac));
    m.insert("details".to_owned(), Value::String(s.details.clone()));
    m.insert(
        "nameAndDescription".to_owned(),
        Value::Array(vec![
            Value::String(s.name_and_description.0.clone()),
            Value::String(s.name_and_description.1.clone()),
        ]),
    );
    m.insert(
        "sideNames".to_owned(),
        Value::Array(vec![
            Value::String(s.side_names.0.clone()),
            Value::String(s.side_names.1.clone()),
        ]),
    );
    Ok(Value::Object(m))
}

pub(crate) fn wire_outcome_deploy(params: &OutcomeDeployParams, skip: bool) -> Result<Value> {
    let venue = val_venue(&params.venue, skip)?;
    let mut op_map = Map::with_capacity(1);
    match &params.operation {
        OutcomeDeployOperation::RegisterStandaloneOutcomeFromTemplate(t) => {
            op_map.insert(
                "registerStandaloneOutcomeFromTemplate".to_owned(),
                wire_outcome_template_with_fee_scale(t, skip)?,
            );
        }
        OutcomeDeployOperation::RegisterQuestionFromTemplate {
            question_template_instance,
            named_outcome_template_instances,
        } => {
            let mut inner = Map::with_capacity(2);
            inner.insert(
                "questionTemplateInstance".to_owned(),
                wire_outcome_template_with_fee_scale(question_template_instance, skip)?,
            );
            inner.insert(
                "namedOutcomeTemplateInstances".to_owned(),
                Value::Array(
                    named_outcome_template_instances
                        .iter()
                        .map(wire_outcome_template)
                        .collect(),
                ),
            );
            op_map.insert("registerQuestionFromTemplate".to_owned(), Value::Object(inner));
        }
        OutcomeDeployOperation::SettleOutcome(s) => {
            op_map.insert("settleOutcome".to_owned(), wire_outcome_settlement(s, skip)?);
        }
        OutcomeDeployOperation::SettleQuestion2 {
            question,
            outcome_settlements,
            name_and_description,
        } => {
            let mut settlements = Vec::with_capacity(outcome_settlements.len());
            for s in outcome_settlements {
                settlements.push(wire_outcome_settlement(s, skip)?);
            }
            let mut inner = Map::with_capacity(3);
            inner.insert("question".to_owned(), Value::Number((*question).into()));
            inner.insert("outcomeSettlements".to_owned(), Value::Array(settlements));
            inner.insert(
                "nameAndDescription".to_owned(),
                Value::Array(vec![
                    Value::String(name_and_description.0.clone()),
                    Value::String(name_and_description.1.clone()),
                ]),
            );
            op_map.insert("settleQuestion2".to_owned(), Value::Object(inner));
        }
        OutcomeDeployOperation::RegisterAndAssociateNamedOutcomeFromTemplate {
            question,
            named_outcome_template_instance,
        } => {
            let mut inner = Map::with_capacity(2);
            inner.insert("question".to_owned(), Value::Number((*question).into()));
            inner.insert(
                "namedOutcomeTemplateInstance".to_owned(),
                wire_outcome_template(named_outcome_template_instance),
            );
            op_map.insert(
                "registerAndAssociateNamedOutcomeFromTemplate".to_owned(),
                Value::Object(inner),
            );
        }
        OutcomeDeployOperation::SetSubDeployers(list) => {
            let mut arr = Vec::with_capacity(list.len());
            for sd in list {
                let user = val_address(&sd.user, skip)?;
                let variant = match sd.variant {
                    OutcomeSubDeployerVariant::RegisterStandaloneOutcomeFromTemplate => {
                        "registerStandaloneOutcomeFromTemplate"
                    }
                    OutcomeSubDeployerVariant::RegisterQuestionFromTemplate => {
                        "registerQuestionFromTemplate"
                    }
                    OutcomeSubDeployerVariant::RegisterAndAssociateNamedOutcomeFromTemplate => {
                        "registerAndAssociateNamedOutcomeFromTemplate"
                    }
                    OutcomeSubDeployerVariant::SettleOutcome => "settleOutcome",
                    OutcomeSubDeployerVariant::SettleQuestion => "settleQuestion",
                };
                let mut item = Map::with_capacity(3);
                item.insert("variant".to_owned(), Value::String(variant.to_owned()));
                item.insert("user".to_owned(), Value::String(user));
                item.insert("allowed".to_owned(), Value::Bool(sd.allowed));
                arr.push(Value::Object(item));
            }
            op_map.insert("setSubDeployers".to_owned(), Value::Array(arr));
        }
    }
    let mut m = Map::with_capacity(3);
    m.insert("type".to_owned(), Value::String("outcomeDeploy".to_owned()));
    m.insert("venue".to_owned(), Value::String(venue));
    m.insert("operation".to_owned(), Value::Object(op_map));
    Ok(Value::Object(m))
}

fn wire_perp_schema(schema: Option<&PerpDeploySchema>, skip: bool) -> Result<Value> {
    let Some(s) = schema else {
        return Ok(Value::Null);
    };
    let updater = match &s.oracle_updater {
        Some(u) => Value::String(val_address(u, skip)?),
        None => Value::Null,
    };
    let cap = 3 + usize::from(s.is_star.is_some()) + usize::from(s.star_schema.is_some());
    let mut m = Map::with_capacity(cap);
    m.insert("fullName".to_owned(), Value::String(s.full_name.clone()));
    m.insert(
        "collateralToken".to_owned(),
        Value::Number(s.collateral_token.into()),
    );
    m.insert("oracleUpdater".to_owned(), updater);
    if let Some(is_star) = s.is_star {
        m.insert("isStar".to_owned(), Value::Bool(is_star));
    }
    if let Some(star_schema) = &s.star_schema {
        let val = match star_schema {
            Some(inner) => {
                let mut sm = Map::with_capacity(1);
                sm.insert(
                    "blockPortfolioMargin".to_owned(),
                    Value::Bool(inner.block_portfolio_margin),
                );
                Value::Object(sm)
            }
            None => Value::Null,
        };
        m.insert("starSchema".to_owned(), val);
    }
    Ok(Value::Object(m))
}

#[inline]
fn perp_margin_mode_str(mode: PerpMarginMode) -> &'static str {
    match mode {
        PerpMarginMode::StrictIsolated => "strictIsolated",
        PerpMarginMode::NoCross => "noCross",
        PerpMarginMode::Normal => "normal",
    }
}

fn wire_str_udec_pairs(pairs: &[(String, String)], skip: bool) -> Result<Vec<Value>> {
    let mut out = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        out.push(Value::Array(vec![
            Value::String(k.clone()),
            Value::String(val_udec(v, skip)?),
        ]));
    }
    Ok(out)
}

pub(crate) fn wire_perp_deploy(action: &PerpDeployAction, skip: bool) -> Result<Value> {
    let mut m = Map::with_capacity(2);
    m.insert("type".to_owned(), Value::String("perpDeploy".to_owned()));
    match action {
        PerpDeployAction::RegisterAsset2 {
            max_gas,
            asset_request,
            dex,
            schema,
        } => {
            let mut ar = Map::with_capacity(5);
            ar.insert("coin".to_owned(), Value::String(asset_request.coin.clone()));
            ar.insert(
                "szDecimals".to_owned(),
                Value::Number(asset_request.sz_decimals.into()),
            );
            ar.insert(
                "oraclePx".to_owned(),
                Value::String(val_udec(&asset_request.oracle_px, skip)?),
            );
            ar.insert(
                "marginTableId".to_owned(),
                Value::Number(asset_request.margin_table_id.into()),
            );
            ar.insert(
                "marginMode".to_owned(),
                Value::String(perp_margin_mode_str(asset_request.margin_mode).to_owned()),
            );

            let mut inner = Map::with_capacity(4);
            inner.insert(
                "maxGas".to_owned(),
                max_gas.map(|n| Value::Number(n.into())).unwrap_or(Value::Null),
            );
            inner.insert("assetRequest".to_owned(), Value::Object(ar));
            inner.insert("dex".to_owned(), Value::String(dex.clone()));
            inner.insert("schema".to_owned(), wire_perp_schema(schema.as_ref(), skip)?);
            m.insert("registerAsset2".to_owned(), Value::Object(inner));
        }
        PerpDeployAction::RegisterAsset {
            max_gas,
            asset_request,
            dex,
            schema,
        } => {
            let mut ar = Map::with_capacity(5);
            ar.insert("coin".to_owned(), Value::String(asset_request.coin.clone()));
            ar.insert(
                "szDecimals".to_owned(),
                Value::Number(asset_request.sz_decimals.into()),
            );
            ar.insert(
                "oraclePx".to_owned(),
                Value::String(val_udec(&asset_request.oracle_px, skip)?),
            );
            ar.insert(
                "marginTableId".to_owned(),
                Value::Number(asset_request.margin_table_id.into()),
            );
            ar.insert(
                "onlyIsolated".to_owned(),
                Value::Bool(asset_request.only_isolated),
            );

            let mut inner = Map::with_capacity(4);
            inner.insert(
                "maxGas".to_owned(),
                max_gas.map(|n| Value::Number(n.into())).unwrap_or(Value::Null),
            );
            inner.insert("assetRequest".to_owned(), Value::Object(ar));
            inner.insert("dex".to_owned(), Value::String(dex.clone()));
            inner.insert("schema".to_owned(), wire_perp_schema(schema.as_ref(), skip)?);
            m.insert("registerAsset".to_owned(), Value::Object(inner));
        }
        PerpDeployAction::SetOracle {
            dex,
            oracle_pxs,
            mark_pxs,
            external_perp_pxs,
        } => {
            let mut mp = Vec::with_capacity(mark_pxs.len());
            for row in mark_pxs {
                mp.push(Value::Array(wire_str_udec_pairs(row, skip)?));
            }
            let mut inner = Map::with_capacity(4);
            inner.insert("dex".to_owned(), Value::String(dex.clone()));
            inner.insert(
                "oraclePxs".to_owned(),
                Value::Array(wire_str_udec_pairs(oracle_pxs, skip)?),
            );
            inner.insert("markPxs".to_owned(), Value::Array(mp));
            inner.insert(
                "externalPerpPxs".to_owned(),
                Value::Array(wire_str_udec_pairs(external_perp_pxs, skip)?),
            );
            m.insert("setOracle".to_owned(), Value::Object(inner));
        }
        PerpDeployAction::SetFundingMultipliers(pairs) => {
            m.insert(
                "setFundingMultipliers".to_owned(),
                Value::Array(wire_str_udec_pairs(pairs, skip)?),
            );
        }
        PerpDeployAction::SetFundingInterestRates(pairs) => {
            let mut arr = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                arr.push(Value::Array(vec![
                    Value::String(k.clone()),
                    Value::String(val_sdec(v, skip)?),
                ]));
            }
            m.insert("setFundingInterestRates".to_owned(), Value::Array(arr));
        }
        PerpDeployAction::SetFundingClamps(pairs) => {
            let mut arr = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                let norm = val_udec(v, skip)?;
                if !skip && norm.parse::<f64>().unwrap_or(f64::INFINITY) > 0.01 {
                    return Err(HyperliquidError::validation(
                        "Funding clamp must be at most 0.01.",
                    ));
                }
                arr.push(Value::Array(vec![
                    Value::String(k.clone()),
                    Value::String(norm),
                ]));
            }
            m.insert("setFundingClamps".to_owned(), Value::Array(arr));
        }
        PerpDeployAction::SetFundingPremiumFormulas(pairs) => {
            let mut arr = Vec::with_capacity(pairs.len());
            for (k, formula) in pairs {
                arr.push(Value::Array(vec![
                    Value::String(k.clone()),
                    Value::String(formula.as_str().to_owned()),
                ]));
            }
            m.insert("setFundingPremiumFormulas".to_owned(), Value::Array(arr));
        }
        PerpDeployAction::SetExternalPerpPxBounds(pairs) => {
            let mut arr = Vec::with_capacity(pairs.len());
            for (k, bound) in pairs {
                let val = match bound {
                    Some(b) => Value::String(val_udec(b, skip)?),
                    None => Value::Null,
                };
                arr.push(Value::Array(vec![Value::String(k.clone()), val]));
            }
            m.insert("setExternalPerpPxBounds".to_owned(), Value::Array(arr));
        }
        PerpDeployAction::SetDeployerFees(pairs) => {
            let mut arr = Vec::with_capacity(pairs.len());
            for (k, fee) in pairs {
                let scale = val_udec(&fee.scale, skip)?;
                if !skip {
                    let s_num = scale.parse::<f64>().unwrap_or(f64::INFINITY);
                    let valid = if fee.growth_mode {
                        s_num < 10.0
                    } else {
                        s_num <= 3.0
                    };
                    if !valid {
                        return Err(HyperliquidError::validation(
                            "Fee scale exceeds the range for this growth mode.",
                        ));
                    }
                }
                let mut fm = Map::with_capacity(2);
                fm.insert("scale".to_owned(), Value::String(scale));
                fm.insert("growthMode".to_owned(), Value::Bool(fee.growth_mode));
                arr.push(Value::Array(vec![
                    Value::String(k.clone()),
                    Value::Object(fm),
                ]));
            }
            m.insert("setDeployerFees".to_owned(), Value::Array(arr));
        }
        PerpDeployAction::HaltTrading { coin, is_halted } => {
            let mut inner = Map::with_capacity(2);
            inner.insert("coin".to_owned(), Value::String(coin.clone()));
            inner.insert("isHalted".to_owned(), Value::Bool(*is_halted));
            m.insert("haltTrading".to_owned(), Value::Object(inner));
        }
        PerpDeployAction::SetMarginTableIds(pairs) => {
            let arr: Vec<Value> = pairs
                .iter()
                .map(|(k, id)| {
                    Value::Array(vec![Value::String(k.clone()), Value::Number((*id).into())])
                })
                .collect();
            m.insert("setMarginTableIds".to_owned(), Value::Array(arr));
        }
        PerpDeployAction::InsertMarginTable { dex, margin_table } => {
            if !skip && margin_table.margin_tiers.len() > 3 {
                return Err(HyperliquidError::validation(
                    "marginTiers must contain at most 3 tiers",
                ));
            }
            let mut tiers = Vec::with_capacity(margin_table.margin_tiers.len());
            for tier in &margin_table.margin_tiers {
                let max_lev =
                    val_range_u64(tier.max_leverage, 1, 50, "marginTiers[].maxLeverage", skip)?;
                let mut tm = Map::with_capacity(2);
                tm.insert("lowerBound".to_owned(), Value::Number(tier.lower_bound.into()));
                tm.insert("maxLeverage".to_owned(), Value::Number(max_lev.into()));
                tiers.push(Value::Object(tm));
            }
            let mut mt = Map::with_capacity(2);
            mt.insert(
                "description".to_owned(),
                Value::String(margin_table.description.clone()),
            );
            mt.insert("marginTiers".to_owned(), Value::Array(tiers));
            let mut inner = Map::with_capacity(2);
            inner.insert("dex".to_owned(), Value::String(dex.clone()));
            inner.insert("marginTable".to_owned(), Value::Object(mt));
            m.insert("insertMarginTable".to_owned(), Value::Object(inner));
        }
        PerpDeployAction::SetFeeRecipient { dex, fee_recipient } => {
            let addr = val_address(fee_recipient, skip)?;
            let mut inner = Map::with_capacity(2);
            inner.insert("dex".to_owned(), Value::String(dex.clone()));
            inner.insert("feeRecipient".to_owned(), Value::String(addr));
            m.insert("setFeeRecipient".to_owned(), Value::Object(inner));
        }
        PerpDeployAction::SetFeeTrialsDisabled { dex, disabled } => {
            let mut inner = Map::with_capacity(2);
            inner.insert("dex".to_owned(), Value::String(dex.clone()));
            inner.insert("disabled".to_owned(), Value::Bool(*disabled));
            m.insert("setFeeTrialsDisabled".to_owned(), Value::Object(inner));
        }
        PerpDeployAction::SetOpenInterestCaps(pairs) => {
            let arr: Vec<Value> = pairs
                .iter()
                .map(|(k, cap)| {
                    Value::Array(vec![
                        Value::String(k.clone()),
                        cap.map(|n| Value::Number(n.into())).unwrap_or(Value::Null),
                    ])
                })
                .collect();
            m.insert("setOpenInterestCaps".to_owned(), Value::Array(arr));
        }
        PerpDeployAction::SetSubDeployers { dex, sub_deployers } => {
            let mut arr = Vec::with_capacity(sub_deployers.len());
            for sd in sub_deployers {
                let user = val_address(&sd.user, skip)?;
                let var_val = match &sd.variant {
                    PerpSubDeployerVariant::Named(s) => Value::String(s.clone()),
                    PerpSubDeployerVariant::Hip3Star(v) => {
                        let s = match v {
                            Hip3StarSubDeployerVariant::ModifyApproval => "modifyApproval",
                            Hip3StarSubDeployerVariant::ModifyBackstopLiquidatorApproval => {
                                "modifyBackstopLiquidatorApproval"
                            }
                            Hip3StarSubDeployerVariant::SetReduceOnly => "setReduceOnly",
                            Hip3StarSubDeployerVariant::Cancel => "cancel",
                            Hip3StarSubDeployerVariant::CancelAll => "cancelAll",
                            Hip3StarSubDeployerVariant::Order => "order",
                            Hip3StarSubDeployerVariant::SendAsset => "sendAsset",
                            Hip3StarSubDeployerVariant::SetOracle => "setOracle",
                            Hip3StarSubDeployerVariant::BlockPortfolioMargin => {
                                "blockPortfolioMargin"
                            }
                        };
                        let mut hm = Map::with_capacity(1);
                        hm.insert("hip3Star".to_owned(), Value::String(s.to_owned()));
                        Value::Object(hm)
                    }
                };
                let mut item = Map::with_capacity(3);
                item.insert("variant".to_owned(), var_val);
                item.insert("user".to_owned(), Value::String(user));
                item.insert("allowed".to_owned(), Value::Bool(sd.allowed));
                arr.push(Value::Object(item));
            }
            let mut inner = Map::with_capacity(2);
            inner.insert("dex".to_owned(), Value::String(dex.clone()));
            inner.insert("subDeployers".to_owned(), Value::Array(arr));
            m.insert("setSubDeployers".to_owned(), Value::Object(inner));
        }
        PerpDeployAction::SetMarginModes(pairs) => {
            let arr: Vec<Value> = pairs
                .iter()
                .map(|(k, mode)| {
                    Value::Array(vec![
                        Value::String(k.clone()),
                        Value::String(perp_margin_mode_str(*mode).to_owned()),
                    ])
                })
                .collect();
            m.insert("setMarginModes".to_owned(), Value::Array(arr));
        }
        PerpDeployAction::SetFeeScale { dex, scale } => {
            let mut inner = Map::with_capacity(2);
            inner.insert("dex".to_owned(), Value::String(dex.clone()));
            inner.insert("scale".to_owned(), Value::String(val_udec(scale, skip)?));
            m.insert("setFeeScale".to_owned(), Value::Object(inner));
        }
        PerpDeployAction::SetGrowthModes(pairs) => {
            let arr: Vec<Value> = pairs
                .iter()
                .map(|(k, b)| Value::Array(vec![Value::String(k.clone()), Value::Bool(*b)]))
                .collect();
            m.insert("setGrowthModes".to_owned(), Value::Array(arr));
        }
        PerpDeployAction::SetPerpAnnotation {
            coin,
            category,
            description,
            display_name,
            keywords,
        } => {
            let mut inner = Map::with_capacity(5);
            inner.insert("coin".to_owned(), Value::String(coin.clone()));
            inner.insert("category".to_owned(), Value::String(category.clone()));
            inner.insert("description".to_owned(), Value::String(description.clone()));
            inner.insert(
                "displayName".to_owned(),
                display_name
                    .clone()
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            );
            inner.insert(
                "keywords".to_owned(),
                Value::Array(keywords.iter().cloned().map(Value::String).collect()),
            );
            m.insert("setPerpAnnotation".to_owned(), Value::Object(inner));
        }
        PerpDeployAction::Star { dex, operation } => {
            let mut op_map = Map::with_capacity(1);
            match operation {
                PerpDeployStarOperation::SetOracle { oracle_pxs } => {
                    let mut so = Map::with_capacity(1);
                    so.insert(
                        "oraclePxs".to_owned(),
                        Value::Array(wire_str_udec_pairs(oracle_pxs, skip)?),
                    );
                    op_map.insert("setOracle".to_owned(), Value::Object(so));
                }
                PerpDeployStarOperation::BlockPortfolioMargin(block) => {
                    op_map.insert("blockPortfolioMargin".to_owned(), Value::Bool(*block));
                }
                PerpDeployStarOperation::Proxy { user, operation } => {
                    let addr = val_address(user, skip)?;
                    let mut pm = Map::with_capacity(1);
                    match operation {
                        StarProxyOperation::ModifyApproval(v) => {
                            pm.insert("modifyApproval".to_owned(), Value::Bool(*v));
                        }
                        StarProxyOperation::ModifyBackstopLiquidatorApproval(v) => {
                            pm.insert(
                                "modifyBackstopLiquidatorApproval".to_owned(),
                                Value::Bool(*v),
                            );
                        }
                        StarProxyOperation::SetReduceOnly(v) => {
                            pm.insert("setReduceOnly".to_owned(), Value::Bool(*v));
                        }
                        StarProxyOperation::Cancel(cancel_params) => {
                            let mut full = wire_cancel(cancel_params, skip)?;
                            if let Some(obj) = full.as_object_mut() {
                                obj.shift_remove("type");
                            }
                            pm.insert("cancel".to_owned(), full);
                        }
                        StarProxyOperation::CancelAll { assets } => {
                            let mut ca = Map::new();
                            if let Some(opt_assets) = assets {
                                match opt_assets {
                                    None => {
                                        ca.insert("assets".to_owned(), Value::Null);
                                    }
                                    Some(list) => {
                                        if !skip && (list.is_empty() || list.len() > 10) {
                                            return Err(HyperliquidError::validation(
                                                "cancelAll.assets must contain between 1 and 10 asset IDs",
                                            ));
                                        }
                                        ca.insert(
                                            "assets".to_owned(),
                                            Value::Array(
                                                list.iter()
                                                    .map(|&id| Value::Number(id.into()))
                                                    .collect(),
                                            ),
                                        );
                                    }
                                }
                            }
                            pm.insert("cancelAll".to_owned(), Value::Object(ca));
                        }
                        StarProxyOperation::Order(order_params) => {
                            if !skip && !order_params.orders.iter().all(|o| o.r) {
                                return Err(HyperliquidError::validation(
                                    "Every proxied order must be reduce-only.",
                                ));
                            }
                            let mut full = wire_order(order_params, skip)?;
                            if let Some(obj) = full.as_object_mut() {
                                obj.shift_remove("type");
                            }
                            pm.insert("order".to_owned(), full);
                        }
                        StarProxyOperation::SendAsset {
                            destination,
                            amount,
                        } => {
                            let mut sa = Map::with_capacity(2);
                            sa.insert(
                                "destination".to_owned(),
                                Value::String(val_address(destination, skip)?),
                            );
                            sa.insert(
                                "amount".to_owned(),
                                Value::String(val_udec(amount, skip)?),
                            );
                            pm.insert("sendAsset".to_owned(), Value::Object(sa));
                        }
                    }
                    op_map.insert(
                        "proxy".to_owned(),
                        Value::Array(vec![Value::String(addr), Value::Object(pm)]),
                    );
                }
            }
            let mut inner = Map::with_capacity(2);
            inner.insert("dex".to_owned(), Value::String(dex.clone()));
            inner.insert("operation".to_owned(), Value::Object(op_map));
            m.insert("star".to_owned(), Value::Object(inner));
        }
        PerpDeployAction::DisableDex(dex) => {
            m.insert("disableDex".to_owned(), Value::String(dex.clone()));
        }
    }
    Ok(Value::Object(m))
}

pub(crate) fn wire_register_referrer(
    params: &RegisterReferrerParams,
    skip: bool,
) -> Result<Value> {
    let code = val_len(&params.code, 1, 20, "code", skip)?;
    let mut m = Map::with_capacity(2);
    m.insert(
        "type".to_owned(),
        Value::String("registerReferrer".to_owned()),
    );
    m.insert("code".to_owned(), Value::String(code));
    Ok(Value::Object(m))
}

pub(crate) fn wire_reserve_request_weight(
    params: &ReserveRequestWeightParams,
    skip: bool,
) -> Result<Value> {
    let weight = val_range_u64(params.weight, 0, MAX_RESERVE_REQUEST_WEIGHT, "weight", skip)?;
    let destination = match &params.destination {
        Some(d) => Some(val_address(d, skip)?),
        None => None,
    };
    let mut m = Map::with_capacity(if destination.is_some() { 3 } else { 2 });
    m.insert(
        "type".to_owned(),
        Value::String("reserveRequestWeight".to_owned()),
    );
    m.insert("weight".to_owned(), Value::Number(weight.into()));
    if let Some(dest) = destination {
        m.insert("destination".to_owned(), Value::String(dest));
    }
    Ok(Value::Object(m))
}

pub(crate) fn wire_schedule_cancel(
    params: &ScheduleCancelParams,
    now_ms: i64,
) -> Result<Value> {
    // Always enforce +5s guard even when `skip_validation` is true.
    check_schedule_cancel_time(params.time, now_ms)?;
    let mut m = Map::with_capacity(if params.time.is_some() { 2 } else { 1 });
    m.insert("type".to_owned(), Value::String("scheduleCancel".to_owned()));
    if let Some(t) = params.time {
        m.insert("time".to_owned(), Value::Number(t.into()));
    }
    Ok(Value::Object(m))
}

pub(crate) fn wire_set_display_name(params: &SetDisplayNameParams, skip: bool) -> Result<Value> {
    let name = val_len(&params.display_name, 0, 20, "displayName", skip)?;
    let mut m = Map::with_capacity(2);
    m.insert("type".to_owned(), Value::String("setDisplayName".to_owned()));
    m.insert("displayName".to_owned(), Value::String(name));
    Ok(Value::Object(m))
}

pub(crate) fn wire_set_referrer(params: &SetReferrerParams, skip: bool) -> Result<Value> {
    let code = val_len(&params.code, 1, 20, "code", skip)?;
    let mut m = Map::with_capacity(2);
    m.insert("type".to_owned(), Value::String("setReferrer".to_owned()));
    m.insert("code".to_owned(), Value::String(code));
    Ok(Value::Object(m))
}

pub(crate) fn wire_spot_deploy(action: &SpotDeployAction, skip: bool) -> Result<Value> {
    let mut m = Map::with_capacity(2);
    m.insert("type".to_owned(), Value::String("spotDeploy".to_owned()));
    match action {
        SpotDeployAction::RegisterToken2 {
            spec,
            max_gas,
            full_name,
        } => {
            let mut sm = Map::with_capacity(3);
            sm.insert("name".to_owned(), Value::String(spec.name.clone()));
            sm.insert(
                "szDecimals".to_owned(),
                Value::Number(spec.sz_decimals.into()),
            );
            sm.insert(
                "weiDecimals".to_owned(),
                Value::Number(spec.wei_decimals.into()),
            );
            let mut inner = Map::with_capacity(if full_name.is_some() { 3 } else { 2 });
            inner.insert("spec".to_owned(), Value::Object(sm));
            inner.insert("maxGas".to_owned(), Value::Number((*max_gas).into()));
            if let Some(fn_str) = full_name {
                inner.insert("fullName".to_owned(), Value::String(fn_str.clone()));
            }
            m.insert("registerToken2".to_owned(), Value::Object(inner));
        }
        SpotDeployAction::UserGenesis {
            token,
            user_and_wei,
            existing_token_and_wei,
            blacklist_users,
        } => {
            let mut uaw = Vec::with_capacity(user_and_wei.len());
            for (u, w) in user_and_wei {
                uaw.push(Value::Array(vec![
                    Value::String(val_address(u, skip)?),
                    Value::String(val_udec(w, skip)?),
                ]));
            }
            let mut etw = Vec::with_capacity(existing_token_and_wei.len());
            for (t, w) in existing_token_and_wei {
                etw.push(Value::Array(vec![
                    Value::Number((*t).into()),
                    Value::String(val_udec(w, skip)?),
                ]));
            }
            let mut inner = Map::with_capacity(if blacklist_users.is_some() { 4 } else { 3 });
            inner.insert("token".to_owned(), Value::Number((*token).into()));
            inner.insert("userAndWei".to_owned(), Value::Array(uaw));
            inner.insert("existingTokenAndWei".to_owned(), Value::Array(etw));
            if let Some(bl) = blacklist_users {
                let mut bl_arr = Vec::with_capacity(bl.len());
                for (u, flag) in bl {
                    bl_arr.push(Value::Array(vec![
                        Value::String(val_address(u, skip)?),
                        Value::Bool(*flag),
                    ]));
                }
                inner.insert("blacklistUsers".to_owned(), Value::Array(bl_arr));
            }
            m.insert("userGenesis".to_owned(), Value::Object(inner));
        }
        SpotDeployAction::Genesis {
            token,
            max_supply,
            no_hyperliquidity,
        } => {
            let ms = val_udec(max_supply, skip)?;
            let no_hl = val_literal_true_opt(*no_hyperliquidity, "noHyperliquidity", skip)?;
            let mut inner = Map::with_capacity(if no_hl.is_some() { 3 } else { 2 });
            inner.insert("token".to_owned(), Value::Number((*token).into()));
            inner.insert("maxSupply".to_owned(), Value::String(ms));
            if no_hl == Some(true) {
                inner.insert("noHyperliquidity".to_owned(), Value::Bool(true));
            }
            m.insert("genesis".to_owned(), Value::Object(inner));
        }
        SpotDeployAction::RegisterSpot { tokens } => {
            let mut inner = Map::with_capacity(1);
            inner.insert(
                "tokens".to_owned(),
                Value::Array(vec![
                    Value::Number(tokens[0].into()),
                    Value::Number(tokens[1].into()),
                ]),
            );
            m.insert("registerSpot".to_owned(), Value::Object(inner));
        }
        SpotDeployAction::RegisterHyperliquidity {
            spot,
            start_px,
            order_sz,
            n_orders,
            n_seeded_levels,
        } => {
            let mut inner = Map::with_capacity(if n_seeded_levels.is_some() { 5 } else { 4 });
            inner.insert("spot".to_owned(), Value::Number((*spot).into()));
            inner.insert("startPx".to_owned(), Value::String(val_udec(start_px, skip)?));
            inner.insert("orderSz".to_owned(), Value::String(val_udec(order_sz, skip)?));
            inner.insert("nOrders".to_owned(), Value::Number((*n_orders).into()));
            if let Some(seeded) = n_seeded_levels {
                inner.insert("nSeededLevels".to_owned(), Value::Number((*seeded).into()));
            }
            m.insert("registerHyperliquidity".to_owned(), Value::Object(inner));
        }
        SpotDeployAction::SetDeployerTradingFeeShare { token, share } => {
            let mut inner = Map::with_capacity(2);
            inner.insert("token".to_owned(), Value::Number((*token).into()));
            inner.insert("share".to_owned(), Value::String(val_percent(share, skip)?));
            m.insert("setDeployerTradingFeeShare".to_owned(), Value::Object(inner));
        }
        SpotDeployAction::EnableQuoteToken { token } => {
            let mut inner = Map::with_capacity(1);
            inner.insert("token".to_owned(), Value::Number((*token).into()));
            m.insert("enableQuoteToken".to_owned(), Value::Object(inner));
        }
        SpotDeployAction::DisableQuoteToken { token } => {
            let mut inner = Map::with_capacity(1);
            inner.insert("token".to_owned(), Value::Number((*token).into()));
            m.insert("disableQuoteToken".to_owned(), Value::Object(inner));
        }
        SpotDeployAction::EnableAlignedQuoteToken { token } => {
            let mut inner = Map::with_capacity(1);
            inner.insert("token".to_owned(), Value::Number((*token).into()));
            m.insert("enableAlignedQuoteToken".to_owned(), Value::Object(inner));
        }
        SpotDeployAction::DisableAlignedQuoteToken { token } => {
            let mut inner = Map::with_capacity(1);
            inner.insert("token".to_owned(), Value::Number((*token).into()));
            m.insert("disableAlignedQuoteToken".to_owned(), Value::Object(inner));
        }
        SpotDeployAction::SetTokenAnnotation { token, annotation } => {
            let category = val_len(&annotation.category, 0, 15, "annotation.category", skip)?;
            let description =
                val_len(&annotation.description, 0, 400, "annotation.description", skip)?;
            let display_name = match &annotation.display_name {
                Some(dn) => Value::String(val_len(dn, 0, 9, "annotation.displayName", skip)?),
                None => Value::Null,
            };
            if !skip && annotation.keywords.len() > 2 {
                return Err(HyperliquidError::validation(
                    "annotation.keywords must contain at most 2 items",
                ));
            }
            let mut kws = Vec::with_capacity(annotation.keywords.len());
            for kw in &annotation.keywords {
                kws.push(Value::String(val_len(kw, 0, 10, "annotation.keywords[]", skip)?));
            }
            let mut am = Map::with_capacity(4);
            am.insert("category".to_owned(), Value::String(category));
            am.insert("description".to_owned(), Value::String(description));
            am.insert("displayName".to_owned(), display_name);
            am.insert("keywords".to_owned(), Value::Array(kws));
            let mut inner = Map::with_capacity(2);
            inner.insert("token".to_owned(), Value::Number((*token).into()));
            inner.insert("annotation".to_owned(), Value::Object(am));
            m.insert("setTokenAnnotation".to_owned(), Value::Object(inner));
        }
        SpotDeployAction::SetDeployerLabel { label } => {
            let mut inner = Map::with_capacity(1);
            inner.insert("label".to_owned(), Value::String(val_venue(label, skip)?));
            m.insert("setDeployerLabel".to_owned(), Value::Object(inner));
        }
        SpotDeployAction::RequestEvmContract {
            token,
            address,
            evm_extra_wei_decimals,
        } => {
            if !skip && !(-2..=18).contains(evm_extra_wei_decimals) {
                return Err(HyperliquidError::validation(format!(
                    "evmExtraWeiDecimals must be in [-2, 18], received {evm_extra_wei_decimals}"
                )));
            }
            let mut inner = Map::with_capacity(3);
            inner.insert("token".to_owned(), Value::Number((*token).into()));
            inner.insert("address".to_owned(), Value::String(val_address(address, skip)?));
            inner.insert(
                "evmExtraWeiDecimals".to_owned(),
                Value::Number((*evm_extra_wei_decimals).into()),
            );
            m.insert("requestEvmContract".to_owned(), Value::Object(inner));
        }
        SpotDeployAction::Outcome(outcome) => {
            let mut om = Map::with_capacity(1);
            match outcome {
                SpotDeployOutcome::RegisterStandaloneOutcomeFromTemplate(t) => {
                    om.insert(
                        "registerStandaloneOutcomeFromTemplate".to_owned(),
                        wire_outcome_template(t),
                    );
                }
                SpotDeployOutcome::RegisterQuestionFromTemplate {
                    question_template_instance,
                    named_outcome_template_instances,
                } => {
                    let mut inner = Map::with_capacity(2);
                    inner.insert(
                        "questionTemplateInstance".to_owned(),
                        wire_outcome_template(question_template_instance),
                    );
                    inner.insert(
                        "namedOutcomeTemplateInstances".to_owned(),
                        Value::Array(
                            named_outcome_template_instances
                                .iter()
                                .map(wire_outcome_template)
                                .collect(),
                        ),
                    );
                    om.insert("registerQuestionFromTemplate".to_owned(), Value::Object(inner));
                }
                SpotDeployOutcome::SettleOutcome(s) => {
                    om.insert("settleOutcome".to_owned(), wire_outcome_settlement(s, skip)?);
                }
                SpotDeployOutcome::SettleQuestion2 {
                    question,
                    outcome_settlements,
                    name_and_description,
                } => {
                    let mut settlements = Vec::with_capacity(outcome_settlements.len());
                    for s in outcome_settlements {
                        settlements.push(wire_outcome_settlement(s, skip)?);
                    }
                    let mut inner = Map::with_capacity(3);
                    inner.insert("question".to_owned(), Value::Number((*question).into()));
                    inner.insert("outcomeSettlements".to_owned(), Value::Array(settlements));
                    inner.insert(
                        "nameAndDescription".to_owned(),
                        Value::Array(vec![
                            Value::String(name_and_description.0.clone()),
                            Value::String(name_and_description.1.clone()),
                        ]),
                    );
                    om.insert("settleQuestion2".to_owned(), Value::Object(inner));
                }
            }
            m.insert("outcome".to_owned(), Value::Object(om));
        }
    }
    Ok(Value::Object(m))
}

pub(crate) fn wire_spot_user(params: &SpotUserParams) -> Value {
    let mut inner = Map::with_capacity(1);
    inner.insert(
        "optOut".to_owned(),
        Value::Bool(params.toggle_spot_dusting.opt_out),
    );
    let mut m = Map::with_capacity(2);
    m.insert("type".to_owned(), Value::String("spotUser".to_owned()));
    m.insert("toggleSpotDusting".to_owned(), Value::Object(inner));
    Value::Object(m)
}

pub(crate) fn wire_sub_account_modify(
    params: &SubAccountModifyParams,
    skip: bool,
) -> Result<Value> {
    let user = val_address(&params.sub_account_user, skip)?;
    let name = val_len(&params.name, 1, 16, "name", skip)?;
    let mut m = Map::with_capacity(3);
    m.insert(
        "type".to_owned(),
        Value::String("subAccountModify".to_owned()),
    );
    m.insert("subAccountUser".to_owned(), Value::String(user));
    m.insert("name".to_owned(), Value::String(name));
    Ok(Value::Object(m))
}

pub(crate) fn wire_sub_account_spot_transfer(
    params: &SubAccountSpotTransferParams,
    skip: bool,
) -> Result<Value> {
    let user = val_address(&params.sub_account_user, skip)?;
    let amount = val_udec(&params.amount, skip)?;
    let mut m = Map::with_capacity(5);
    m.insert(
        "type".to_owned(),
        Value::String("subAccountSpotTransfer".to_owned()),
    );
    m.insert("subAccountUser".to_owned(), Value::String(user));
    m.insert("isDeposit".to_owned(), Value::Bool(params.is_deposit));
    m.insert("token".to_owned(), Value::String(params.token.clone()));
    m.insert("amount".to_owned(), Value::String(amount));
    Ok(Value::Object(m))
}

pub(crate) fn wire_sub_account_transfer(
    params: &SubAccountTransferParams,
    skip: bool,
) -> Result<Value> {
    let user = val_address(&params.sub_account_user, skip)?;
    let usd = val_min_u64(params.usd, 1, "usd", skip)?;
    let mut m = Map::with_capacity(4);
    m.insert(
        "type".to_owned(),
        Value::String("subAccountTransfer".to_owned()),
    );
    m.insert("subAccountUser".to_owned(), Value::String(user));
    m.insert("isDeposit".to_owned(), Value::Bool(params.is_deposit));
    m.insert("usd".to_owned(), Value::Number(usd.into()));
    Ok(Value::Object(m))
}

pub(crate) fn wire_top_up_isolated_only_margin(
    params: &TopUpIsolatedOnlyMarginParams,
    skip: bool,
) -> Result<Value> {
    if let Some(ref coin) = params.coin {
        return Err(HyperliquidError::validation(format!(
            "Raw topUpIsolatedOnlyMargin builder does not resolve coin symbol \"{coin}\"; pass raw asset ID `asset` or use ExchangeClient"
        )));
    }
    let leverage = val_udec(&params.leverage, skip)?;
    let mut m = Map::with_capacity(3);
    m.insert(
        "type".to_owned(),
        Value::String("topUpIsolatedOnlyMargin".to_owned()),
    );
    m.insert("asset".to_owned(), Value::Number(params.asset.into()));
    m.insert("leverage".to_owned(), Value::String(leverage));
    Ok(Value::Object(m))
}

pub(crate) fn wire_trailing_stop(params: &TrailingStopParams, skip: bool) -> Result<Value> {
    if let Some(ref coin) = params.coin {
        return Err(HyperliquidError::validation(format!(
            "Raw trailingStop builder does not resolve coin symbol \"{coin}\"; pass raw asset ID `asset` or use ExchangeClient"
        )));
    }
    let sz = val_udec(&params.sz, skip)?;
    let mut retr_map = Map::with_capacity(1);
    match &params.retracement {
        TrailingStopRetracement::Pct { pct } => {
            retr_map.insert("pct".to_owned(), Value::String(val_percent(pct, skip)?));
        }
        TrailingStopRetracement::Px { px } => {
            retr_map.insert("px".to_owned(), Value::String(val_udec(px, skip)?));
        }
    }
    let activation_px = match &params.activation_px {
        Some(px) => Value::String(val_udec(px, skip)?),
        None => Value::Null,
    };
    let mut m = Map::with_capacity(7);
    m.insert("type".to_owned(), Value::String("trailingStop".to_owned()));
    m.insert("asset".to_owned(), Value::Number(params.asset.into()));
    m.insert("isBuy".to_owned(), Value::Bool(params.is_buy));
    m.insert("sz".to_owned(), Value::String(sz));
    m.insert("reduceOnly".to_owned(), Value::Bool(params.reduce_only));
    m.insert("retracement".to_owned(), Value::Object(retr_map));
    m.insert("activationPx".to_owned(), activation_px);
    Ok(Value::Object(m))
}

pub(crate) fn wire_twap_cancel(params: &TwapCancelParams) -> Result<Value> {
    if let Some(ref coin) = params.coin {
        return Err(HyperliquidError::validation(format!(
            "Raw twapCancel builder does not resolve coin symbol \"{coin}\"; pass raw asset ID `a` or use ExchangeClient"
        )));
    }
    let mut m = Map::with_capacity(3);
    m.insert("type".to_owned(), Value::String("twapCancel".to_owned()));
    m.insert("a".to_owned(), Value::Number(params.a.into()));
    m.insert("t".to_owned(), Value::Number(params.t.into()));
    Ok(Value::Object(m))
}

pub(crate) fn wire_twap_order(params: &TwapOrderParams, skip: bool) -> Result<Value> {
    if let Some(ref coin) = params.twap.coin {
        return Err(HyperliquidError::validation(format!(
            "Raw twapOrder builder does not resolve coin symbol \"{coin}\"; pass raw asset ID `a` or use ExchangeClient"
        )));
    }
    let s = val_udec(&params.twap.s, skip)?;
    let minutes = val_range_u64(params.twap.m, 5, 1_440, "twap.m", skip)?;
    let mut twap_map = Map::with_capacity(6);
    twap_map.insert("a".to_owned(), Value::Number(params.twap.a.into()));
    twap_map.insert("b".to_owned(), Value::Bool(params.twap.b));
    twap_map.insert("s".to_owned(), Value::String(s));
    twap_map.insert("r".to_owned(), Value::Bool(params.twap.r));
    twap_map.insert("m".to_owned(), Value::Number(minutes.into()));
    twap_map.insert("t".to_owned(), Value::Bool(params.twap.t));

    let mut m = Map::with_capacity(if params.details.is_some() { 3 } else { 2 });
    m.insert("type".to_owned(), Value::String("twapOrder".to_owned()));
    m.insert("twap".to_owned(), Value::Object(twap_map));
    if let Some(ref det) = params.details {
        let t_val = match &det.t {
            Some(tp) => {
                let mut tm = Map::with_capacity(2);
                tm.insert("p".to_owned(), Value::String(val_udec(&tp.p, skip)?));
                tm.insert("a".to_owned(), Value::Bool(tp.a));
                Value::Object(tm)
            }
            None => Value::Null,
        };
        let s_val = match &det.s {
            Some(ds) => Value::String(val_udec(ds, skip)?),
            None => Value::Null,
        };
        let mut dm = Map::with_capacity(2);
        dm.insert("t".to_owned(), t_val);
        dm.insert("s".to_owned(), s_val);
        m.insert("details".to_owned(), Value::Object(dm));
    }
    Ok(Value::Object(m))
}

pub(crate) fn wire_update_isolated_margin(params: &UpdateIsolatedMarginParams) -> Result<Value> {
    if let Some(ref coin) = params.coin {
        return Err(HyperliquidError::validation(format!(
            "Raw updateIsolatedMargin builder does not resolve coin symbol \"{coin}\"; pass raw asset ID `asset` or use ExchangeClient"
        )));
    }
    let mut m = Map::with_capacity(4);
    m.insert(
        "type".to_owned(),
        Value::String("updateIsolatedMargin".to_owned()),
    );
    m.insert("asset".to_owned(), Value::Number(params.asset.into()));
    m.insert("isBuy".to_owned(), Value::Bool(params.is_buy));
    m.insert("ntli".to_owned(), Value::Number(params.ntli.into()));
    Ok(Value::Object(m))
}

pub(crate) fn wire_update_leverage(params: &UpdateLeverageParams, skip: bool) -> Result<Value> {
    if let Some(ref coin) = params.coin {
        return Err(HyperliquidError::validation(format!(
            "Raw updateLeverage builder does not resolve coin symbol \"{coin}\"; pass raw asset ID `asset` or use ExchangeClient"
        )));
    }
    let leverage = val_min_u64(params.leverage, 1, "leverage", skip)?;
    let mut m = Map::with_capacity(4);
    m.insert("type".to_owned(), Value::String("updateLeverage".to_owned()));
    m.insert("asset".to_owned(), Value::Number(params.asset.into()));
    m.insert("isCross".to_owned(), Value::Bool(params.is_cross));
    m.insert("leverage".to_owned(), Value::Number(leverage.into()));
    Ok(Value::Object(m))
}

pub(crate) fn wire_user_outcome(action: &UserOutcomeAction, skip: bool) -> Result<Value> {
    let mut m = Map::with_capacity(2);
    m.insert("type".to_owned(), Value::String("userOutcome".to_owned()));
    match action {
        UserOutcomeAction::SplitOutcome { outcome, amount } => {
            let mut inner = Map::with_capacity(2);
            inner.insert("outcome".to_owned(), Value::Number((*outcome).into()));
            inner.insert("amount".to_owned(), Value::String(val_udec(amount, skip)?));
            m.insert("splitOutcome".to_owned(), Value::Object(inner));
        }
        UserOutcomeAction::MergeOutcome { outcome, amount } => {
            let amt = match amount {
                Some(a) => Value::String(val_udec(a, skip)?),
                None => Value::Null,
            };
            let mut inner = Map::with_capacity(2);
            inner.insert("outcome".to_owned(), Value::Number((*outcome).into()));
            inner.insert("amount".to_owned(), amt);
            m.insert("mergeOutcome".to_owned(), Value::Object(inner));
        }
        UserOutcomeAction::MergeQuestion { question, amount } => {
            let amt = match amount {
                Some(a) => Value::String(val_udec(a, skip)?),
                None => Value::Null,
            };
            let mut inner = Map::with_capacity(2);
            inner.insert("question".to_owned(), Value::Number((*question).into()));
            inner.insert("amount".to_owned(), amt);
            m.insert("mergeQuestion".to_owned(), Value::Object(inner));
        }
        UserOutcomeAction::NegateOutcome {
            question,
            outcome,
            amount,
        } => {
            let mut inner = Map::with_capacity(3);
            inner.insert("question".to_owned(), Value::Number((*question).into()));
            inner.insert("outcome".to_owned(), Value::Number((*outcome).into()));
            inner.insert("amount".to_owned(), Value::String(val_udec(amount, skip)?));
            m.insert("negateOutcome".to_owned(), Value::Object(inner));
        }
    }
    Ok(Value::Object(m))
}

pub(crate) fn wire_validator_l1_stream(
    params: &ValidatorL1StreamParams,
    skip: bool,
) -> Result<Value> {
    let rate = val_udec(&params.risk_free_rate, skip)?;
    let mut m = Map::with_capacity(2);
    m.insert(
        "type".to_owned(),
        Value::String("validatorL1Stream".to_owned()),
    );
    m.insert("riskFreeRate".to_owned(), Value::String(rate));
    Ok(Value::Object(m))
}

pub(crate) fn wire_vault_distribute(params: &VaultDistributeParams, skip: bool) -> Result<Value> {
    let vault = val_address(&params.vault_address, skip)?;
    let mut m = Map::with_capacity(3);
    m.insert(
        "type".to_owned(),
        Value::String("vaultDistribute".to_owned()),
    );
    m.insert("vaultAddress".to_owned(), Value::String(vault));
    m.insert("usd".to_owned(), Value::Number(params.usd.into()));
    Ok(Value::Object(m))
}

pub(crate) fn wire_vault_modify(params: &VaultModifyParams, skip: bool) -> Result<Value> {
    let vault = val_address(&params.vault_address, skip)?;
    let mut m = Map::with_capacity(4);
    m.insert("type".to_owned(), Value::String("vaultModify".to_owned()));
    m.insert("vaultAddress".to_owned(), Value::String(vault));
    m.insert(
        "allowDeposits".to_owned(),
        params.allow_deposits.map(Value::Bool).unwrap_or(Value::Null),
    );
    m.insert(
        "alwaysCloseOnWithdraw".to_owned(),
        params
            .always_close_on_withdraw
            .map(Value::Bool)
            .unwrap_or(Value::Null),
    );
    Ok(Value::Object(m))
}

pub(crate) fn wire_vault_transfer(params: &VaultTransferParams, skip: bool) -> Result<Value> {
    let vault = val_address(&params.vault_address, skip)?;
    let usd = val_min_u64(params.usd, 1, "usd", skip)?;
    let mut m = Map::with_capacity(4);
    m.insert("type".to_owned(), Value::String("vaultTransfer".to_owned()));
    m.insert("vaultAddress".to_owned(), Value::String(vault));
    m.insert("isDeposit".to_owned(), Value::Bool(params.is_deposit));
    m.insert("usd".to_owned(), Value::Number(usd.into()));
    Ok(Value::Object(m))
}
