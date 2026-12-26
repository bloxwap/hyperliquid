//! Per-channel NUL-delimited routing table, zero-parse unlistened channel pre-filter,
//! high-speed `EventDispatcher`, and request identity / echo-matching utilities.
//!
//! Mirrors:
//! - `packages/hyperliquid/src/transport/websocket/_routing.ts`
//! - `packages/hyperliquid/src/transport/websocket/_events.ts`
//! - `packages/hyperliquid/src/transport/websocket/_id.ts`

use crate::transport::base::{RawSubscriptionListener, SubscriptionListener};
use memchr::memmem::Finder;
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use serde::de::{
    Deserialize, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor,
};
use serde_json::value::RawValue;
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

/// Separates a channel from its route key(s) in a routed event type.
///
/// NUL (`\0`) cannot appear in any Hyperliquid channel name, coin, interval, dex, or address.
pub const KEY_SEPARATOR: char = '\0';

/// Exact compact-JSON prefix written by Hyperliquid servers for `{ "channel": "..." }` frames.
const CHANNEL_PREFIX: &str = r#"{"channel":""#;

// =============================================================================
// Per-channel routing table (all 19 routed channels)
// =============================================================================

/// Routing discriminator family for a Hyperliquid subscription channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RouteKind {
    /// `payload.coin` <-> `data.coin`
    /// (`activeAssetCtx`, `activeSpotAssetCtx`, `bbo`, `l2Book`).
    ByCoin,
    /// `payload.coin` + lowercased `payload.user` <-> `data.coin` + lowercased `data.user`
    /// (`activeAssetData`).
    ByCoinUser,
    /// `payload.coin` + `payload.interval` <-> `data.s` + `data.i`
    /// (`candle`).
    ByCandle,
    /// `payload.coin` <-> `data[0].coin`
    /// (`trades`).
    ByTradesCoin,
    /// lowercased `payload.user` <-> lowercased `data.user`
    /// (`allDexsClearinghouseState`, `spotState`, `userFills`, `userFundings`,
    /// `userHistoricalOrders`, `userNonFundingLedgerUpdates`, `userTwapHistory`, `userTwapSliceFills`).
    ByUser,
    /// lowercased `payload.user` + exact `payload.dex` <-> lowercased `data.user` + exact `data.dex`
    /// (`clearinghouseState`, `openOrders`, `twapStates`).
    ByUserDex,
    /// lowercased `payload.user` <-> lowercased `data.userState.user`
    /// (`webData3`).
    ByUserState,
}

impl RouteKind {
    /// Whether this route defines a secondary discriminator key.
    #[inline]
    pub const fn has_secondary(self) -> bool {
        matches!(self, Self::ByCoinUser | Self::ByCandle | Self::ByUserDex)
    }
}

/// Returns the routing descriptor for `channel`, or `None` for broadcast channels.
#[inline]
pub fn route_kind(channel: &str) -> Option<RouteKind> {
    match channel {
        // --- Coin channels (7) ---
        "activeAssetCtx" | "activeSpotAssetCtx" | "bbo" | "l2Book" => Some(RouteKind::ByCoin),
        "activeAssetData" => Some(RouteKind::ByCoinUser),
        "candle" => Some(RouteKind::ByCandle),
        "trades" => Some(RouteKind::ByTradesCoin),
        // --- User channels (12) ---
        "allDexsClearinghouseState"
        | "spotState"
        | "userFills"
        | "userFundings"
        | "userHistoricalOrders"
        | "userNonFundingLedgerUpdates"
        | "userTwapHistory"
        | "userTwapSliceFills" => Some(RouteKind::ByUser),
        "clearinghouseState" | "openOrders" | "twapStates" => Some(RouteKind::ByUserDex),
        "webData3" => Some(RouteKind::ByUserState),
        _ => None,
    }
}

/// Case-folds ASCII uppercase letters only when present, avoiding allocation for lowercase strings.
#[inline]
fn fold_ascii_lower<'a>(s: &'a str) -> Cow<'a, str> {
    if s.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(s.to_ascii_lowercase())
    } else {
        Cow::Borrowed(s)
    }
}

/// Case-folds ASCII uppercase letters on a `Cow<'a, str>`, borrowing without allocation when
/// already lowercase.
#[inline]
fn fold_ascii_lower_cow<'a>(s: Cow<'a, str>) -> Cow<'a, str> {
    match s {
        Cow::Borrowed(b) => fold_ascii_lower(b),
        Cow::Owned(mut o) => {
            if o.bytes().any(|b| b.is_ascii_uppercase()) {
                o.make_ascii_lowercase();
            }
            Cow::Owned(o)
        }
    }
}

#[inline]
fn string_prop<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.as_object()?.get(key)?.as_str()
}

#[inline]
fn payload_route_keys_cow<'a>(
    kind: RouteKind,
    payload: &'a Value,
) -> (Option<Cow<'a, str>>, Option<Cow<'a, str>>) {
    match kind {
        RouteKind::ByCoin | RouteKind::ByTradesCoin => {
            (string_prop(payload, "coin").map(Cow::Borrowed), None)
        }
        RouteKind::ByCoinUser => {
            let Some(coin) = string_prop(payload, "coin") else {
                return (None, None);
            };
            let user = string_prop(payload, "user").map(fold_ascii_lower);
            (Some(Cow::Borrowed(coin)), user)
        }
        RouteKind::ByCandle => {
            let Some(coin) = string_prop(payload, "coin") else {
                return (None, None);
            };
            let interval = string_prop(payload, "interval").map(Cow::Borrowed);
            (Some(Cow::Borrowed(coin)), interval)
        }
        RouteKind::ByUser | RouteKind::ByUserState => {
            (string_prop(payload, "user").map(fold_ascii_lower), None)
        }
        RouteKind::ByUserDex => {
            let Some(user) = string_prop(payload, "user").map(fold_ascii_lower) else {
                return (None, None);
            };
            let dex = string_prop(payload, "dex").map(Cow::Borrowed);
            (Some(user), dex)
        }
    }
}

#[inline]
fn frame_route_keys_cow<'a>(
    kind: RouteKind,
    data: &'a Value,
) -> (Option<Cow<'a, str>>, Option<Cow<'a, str>>) {
    match kind {
        RouteKind::ByCoin => (string_prop(data, "coin").map(Cow::Borrowed), None),
        RouteKind::ByCoinUser => {
            let Some(coin) = string_prop(data, "coin") else {
                return (None, None);
            };
            let user = string_prop(data, "user").map(fold_ascii_lower);
            (Some(Cow::Borrowed(coin)), user)
        }
        RouteKind::ByCandle => {
            let Some(coin) = string_prop(data, "s") else {
                return (None, None);
            };
            let interval = string_prop(data, "i").map(Cow::Borrowed);
            (Some(Cow::Borrowed(coin)), interval)
        }
        RouteKind::ByTradesCoin => {
            let coin = data
                .as_array()
                .and_then(|arr| arr.first())
                .and_then(|first| string_prop(first, "coin"))
                .map(Cow::Borrowed);
            (coin, None)
        }
        RouteKind::ByUser => (string_prop(data, "user").map(fold_ascii_lower), None),
        RouteKind::ByUserDex => {
            let Some(user) = string_prop(data, "user").map(fold_ascii_lower) else {
                return (None, None);
            };
            let dex = string_prop(data, "dex").map(Cow::Borrowed);
            (Some(user), dex)
        }
        RouteKind::ByUserState => {
            let user = data
                .as_object()
                .and_then(|obj| obj.get("userState"))
                .and_then(|us| string_prop(us, "user"))
                .map(fold_ascii_lower);
            (user, None)
        }
    }
}

/// Computes the NUL-delimited event type a subscription for `(channel, payload)` listens on.
///
/// Returns `channel` bare when `channel` is broadcast or `payload` lacks its primary discriminator.
pub fn payload_event_type(channel: &str, payload: &Value) -> String {
    let Some(kind) = route_kind(channel) else {
        return channel.to_owned();
    };
    let (primary, secondary) = payload_route_keys_cow(kind, payload);
    let Some(primary) = primary else {
        return channel.to_owned();
    };
    if let Some(sec) = secondary {
        let mut out = String::with_capacity(channel.len() + primary.len() + sec.len() + 2);
        out.push_str(channel);
        out.push(KEY_SEPARATOR);
        out.push_str(&primary);
        out.push(KEY_SEPARATOR);
        out.push_str(&sec);
        out
    } else {
        let mut out = String::with_capacity(channel.len() + primary.len() + 1);
        out.push_str(channel);
        out.push(KEY_SEPARATOR);
        out.push_str(&primary);
        out
    }
}

/// Extracts `(primary, secondary)` route keys from an inbound frame `data` for `channel`.
pub fn frame_route_keys(channel: &str, data: &Value) -> (Option<String>, Option<String>) {
    let Some(kind) = route_kind(channel) else {
        return (None, None);
    };
    let (primary, secondary) = frame_route_keys_cow(kind, data);
    (primary.map(Cow::into_owned), secondary.map(Cow::into_owned))
}

// =============================================================================
// Zero-parse unlistened channel pre-filter
// =============================================================================

/// Fast prefix peek returning `(channel_slice, remainder_after_closing_quote)` when `raw` begins
/// with `{"channel":"<unescaped>"` containing only valid unescaped JSON string bytes (`>= 0x20`,
/// no `\` or `"`). Does not scan the remainder.
#[inline]
fn peek_raw_channel(raw: &str) -> Option<(&str, &str)> {
    let bytes = raw.as_bytes();
    if bytes.len() < CHANNEL_PREFIX.len() + 2 || !bytes.starts_with(CHANNEL_PREFIX.as_bytes()) {
        return None;
    }
    let rest = &bytes[CHANNEL_PREFIX.len()..];
    for (i, &b) in rest.iter().enumerate() {
        if b == b'\\' || b < 0x20 {
            return None;
        }
        if b == b'"' {
            let start = CHANNEL_PREFIX.len();
            let end = start + i;
            return Some((&raw[start..end], &raw[end + 1..]));
        }
    }
    None
}

static CHANNEL_KEY_FINDER: LazyLock<Finder<'static>> =
    LazyLock::new(|| Finder::new(b"\"channel\""));
static UNICODE_ESC_FINDER: LazyLock<Finder<'static>> =
    LazyLock::new(|| Finder::new(b"\\u"));
static COIN_KEY_FINDER: LazyLock<Finder<'static>> = LazyLock::new(|| Finder::new(b"\"coin\""));
static USER_KEY_FINDER: LazyLock<Finder<'static>> = LazyLock::new(|| Finder::new(b"\"user\""));
static DEX_KEY_FINDER: LazyLock<Finder<'static>> = LazyLock::new(|| Finder::new(b"\"dex\""));

/// Returns `true` when `remainder` is guaranteed to contain neither a duplicate `"channel"` key
/// nor any `\u` unicode escape (which could spell `"channel"`).
///
/// Uses SIMD-accelerated `memchr::memmem::Finder` (NEON on aarch64 / SSE2+AVX2 on x86_64).
#[inline]
fn remainder_has_no_channel_override(remainder: &str) -> bool {
    let bytes = remainder.as_bytes();
    CHANNEL_KEY_FINDER.find(bytes).is_none() && UNICODE_ESC_FINDER.find(bytes).is_none()
}

/// Extracts `<name>` from a compact JSON `{"channel":"<name>"...` frame WITHOUT invoking
/// `serde_json::from_str`.
///
/// Returns `None` whenever the raw prefix cannot be trusted unambiguously:
/// - `raw` does not start with `{"channel":"`;
/// - the channel value contains a `\` escape or lacks a closing `"`;
/// - the remainder contains a duplicate `"channel"` key or any `\u` escape.
#[inline]
pub fn extract_raw_channel_prefix(raw: &str) -> Option<&str> {
    let (channel, remainder) = peek_raw_channel(raw)?;
    if remainder_has_no_channel_override(remainder) {
        Some(channel)
    } else {
        None
    }
}

// =============================================================================
// Zero-Value Minimal Envelope & Borrowed Routing-Key Deserializers
// =============================================================================

/// Deserializes any JSON value, returning `Some(Cow<'de, str>)` when it is a JSON string
/// (borrowing unescaped slices directly) and `None` for any non-string JSON value (matching
/// `Value::as_str()`).
struct OptJsonStr<'a>(Option<Cow<'a, str>>);

impl<'de> Deserialize<'de> for OptJsonStr<'de> {
    #[inline]
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct OptStrVisitor;
        impl<'de> Visitor<'de> for OptStrVisitor {
            type Value = OptJsonStr<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }

            #[inline]
            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(OptJsonStr(Some(Cow::Borrowed(v))))
            }

            #[inline]
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OptJsonStr(Some(Cow::Owned(v.to_owned()))))
            }

            #[inline]
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(OptJsonStr(Some(Cow::Owned(v))))
            }

            #[inline]
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(OptJsonStr(None))
            }

            #[inline]
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(OptJsonStr(None))
            }

            #[inline]
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(OptJsonStr(None))
            }

            #[inline]
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(OptJsonStr(None))
            }

            #[inline]
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(OptJsonStr(None))
            }

            #[inline]
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(OptJsonStr(None))
            }

            #[inline]
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                d.deserialize_any(self)
            }

            #[inline]
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(OptJsonStr(None))
            }

            #[inline]
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(OptJsonStr(None))
            }
        }
        deserializer.deserialize_any(OptStrVisitor)
    }
}

/// Zero-allocation `DeserializeSeed` matching up to two object key names without copying keys.
struct FieldKeySeed {
    k1: &'static str,
    k2: Option<&'static str>,
}

impl<'de> DeserializeSeed<'de> for FieldKeySeed {
    type Value = u8;

    #[inline]
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct KeyVisitor {
            k1: &'static str,
            k2: Option<&'static str>,
        }
        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = u8;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("field identifier")
            }

            #[inline]
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                if v == self.k1 {
                    Ok(0)
                } else if self.k2 == Some(v) {
                    Ok(1)
                } else {
                    Ok(2)
                }
            }
        }
        deserializer.deserialize_identifier(KeyVisitor {
            k1: self.k1,
            k2: self.k2,
        })
    }
}

/// Minimal borrowed WebSocket frame envelope (`{"channel": "...", "data": <raw>}`).
///
/// Allocates zero `serde_json::Value` / `IndexMap` nodes, borrows unescaped `channel` and `data`
/// slices directly from the input buffer, validates JSON syntax, and preserves last-key-wins
/// semantics on duplicate keys.
struct RawEnvelope<'a> {
    channel: Option<Cow<'a, str>>,
    data: Option<&'a RawValue>,
}

impl<'de> Deserialize<'de> for RawEnvelope<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EnvelopeVisitor;
        impl<'de> Visitor<'de> for EnvelopeVisitor {
            type Value = RawEnvelope<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object envelope")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut channel = None;
                let mut data = None;
                while let Some(which) = map.next_key_seed(FieldKeySeed {
                    k1: "channel",
                    k2: Some("data"),
                })? {
                    match which {
                        0 => channel = map.next_value::<OptJsonStr<'de>>()?.0,
                        1 => data = map.next_value::<Option<&'de RawValue>>()?,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(RawEnvelope { channel, data })
            }
        }
        deserializer.deserialize_map(EnvelopeVisitor)
    }
}

/// Extracts up to two top-level string fields from a JSON object with zero `Value` allocation.
struct ExtractTwoStrFields {
    k1: &'static str,
    k2: Option<&'static str>,
}

impl<'de> DeserializeSeed<'de> for ExtractTwoStrFields {
    type Value = (Option<Cow<'de, str>>, Option<Cow<'de, str>>);

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct FieldsVisitor {
            k1: &'static str,
            k2: Option<&'static str>,
        }
        impl<'de> Visitor<'de> for FieldsVisitor {
            type Value = (Option<Cow<'de, str>>, Option<Cow<'de, str>>);

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut v1 = None;
                let mut v2 = None;
                while let Some(which) = map.next_key_seed(FieldKeySeed {
                    k1: self.k1,
                    k2: self.k2,
                })? {
                    match which {
                        0 => v1 = map.next_value::<OptJsonStr<'de>>()?.0,
                        1 => v2 = map.next_value::<OptJsonStr<'de>>()?.0,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok((v1, v2))
            }
        }
        deserializer.deserialize_map(FieldsVisitor {
            k1: self.k1,
            k2: self.k2,
        })
    }
}

/// Extracts a single string property `key` from a JSON object, or returns `None` for any
/// non-object JSON value (used for `webData3.userState.user` and `trades[0].coin`).
struct OptObjectStrField {
    key: &'static str,
}

impl<'de> DeserializeSeed<'de> for OptObjectStrField {
    type Value = Option<Cow<'de, str>>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct ObjFieldVisitor {
            key: &'static str,
        }
        impl<'de> Visitor<'de> for ObjFieldVisitor {
            type Value = Option<Cow<'de, str>>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut found = None;
                while let Some(which) = map.next_key_seed(FieldKeySeed {
                    k1: self.key,
                    k2: None,
                })? {
                    if which == 0 {
                        found = map.next_value::<OptJsonStr<'de>>()?.0;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(found)
            }

            #[inline]
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            #[inline]
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            #[inline]
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            #[inline]
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            #[inline]
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            #[inline]
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            #[inline]
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            #[inline]
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                d.deserialize_any(self)
            }
            #[inline]
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(None)
            }
        }
        deserializer.deserialize_any(ObjFieldVisitor { key: self.key })
    }
}

/// Extracts `data[0].coin` from a `trades` array without allocating a `Vec`.
struct TradesFirstCoin<'a>(Option<Cow<'a, str>>);

impl<'de> Deserialize<'de> for TradesFirstCoin<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TradesVisitor;
        impl<'de> Visitor<'de> for TradesVisitor {
            type Value = TradesFirstCoin<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON array of trades")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let coin = seq
                    .next_element_seed(OptObjectStrField { key: "coin" })?
                    .flatten();
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(TradesFirstCoin(coin))
            }
        }
        deserializer.deserialize_seq(TradesVisitor)
    }
}

/// Extracts `data.userState.user` from a `webData3` object with zero `Value` allocation.
struct WebData3UserKey<'a>(Option<Cow<'a, str>>);

impl<'de> Deserialize<'de> for WebData3UserKey<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct WebData3Visitor;
        impl<'de> Visitor<'de> for WebData3Visitor {
            type Value = WebData3UserKey<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a webData3 JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut user = None;
                while let Some(which) = map.next_key_seed(FieldKeySeed {
                    k1: "userState",
                    k2: None,
                })? {
                    if which == 0 {
                        user = map.next_value_seed(OptObjectStrField { key: "user" })?;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(WebData3UserKey(user))
            }
        }
        deserializer.deserialize_map(WebData3Visitor)
    }
}

#[inline]
fn parse_two_str_fields<'a>(
    data_str: &'a str,
    k1: &'static str,
    k2: Option<&'static str>,
) -> (Option<Cow<'a, str>>, Option<Cow<'a, str>>) {
    let mut de = serde_json::Deserializer::from_str(data_str);
    match (ExtractTwoStrFields { k1, k2 }).deserialize(&mut de) {
        Ok(pair) => pair,
        Err(_) => (None, None),
    }
}

/// Fast prefix peek for compact JSON string fields (e.g. `{"coin":"BTC"`).
/// Caller guarantees `s` is already validated JSON (via `RawValue`).
#[inline]
fn peek_json_str_field<'a>(s: &'a str, prefix: &str) -> Option<(&'a str, &'a str)> {
    let rest = s.strip_prefix(prefix)?;
    let bytes = rest.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\\' {
            return None;
        }
        if b == b'"' {
            return Some((&rest[..i], &rest[i + 1..]));
        }
    }
    None
}

/// Extracts `(primary, secondary)` routing keys directly from a validated raw JSON `data` slice
/// without building any `serde_json::Value` or `IndexMap`.
fn extract_raw_route_keys<'a>(
    kind: RouteKind,
    data_str: &'a str,
) -> (Option<Cow<'a, str>>, Option<Cow<'a, str>>) {
    match kind {
        RouteKind::ByCoin => {
            if let Some((coin, rem)) = peek_json_str_field(data_str, r#"{"coin":""#) {
                let b = rem.as_bytes();
                if COIN_KEY_FINDER.find(b).is_none() && UNICODE_ESC_FINDER.find(b).is_none() {
                    return (Some(Cow::Borrowed(coin)), None);
                }
            }
            let (coin, _) = parse_two_str_fields(data_str, "coin", None);
            (coin, None)
        }
        RouteKind::ByCoinUser => {
            let (coin, user) = parse_two_str_fields(data_str, "coin", Some("user"));
            let Some(coin) = coin else {
                return (None, None);
            };
            (Some(coin), user.map(fold_ascii_lower_cow))
        }
        RouteKind::ByCandle => {
            let (coin, interval) = parse_two_str_fields(data_str, "s", Some("i"));
            let Some(coin) = coin else {
                return (None, None);
            };
            (Some(coin), interval)
        }
        RouteKind::ByTradesCoin => {
            let coin = serde_json::from_str::<TradesFirstCoin<'a>>(data_str)
                .ok()
                .and_then(|t| t.0);
            (coin, None)
        }
        RouteKind::ByUser => {
            if let Some((user, rem)) = peek_json_str_field(data_str, r#"{"user":""#) {
                let b = rem.as_bytes();
                if USER_KEY_FINDER.find(b).is_none() && UNICODE_ESC_FINDER.find(b).is_none() {
                    return (Some(fold_ascii_lower(user)), None);
                }
            }
            let (user, _) = parse_two_str_fields(data_str, "user", None);
            (user.map(fold_ascii_lower_cow), None)
        }
        RouteKind::ByUserDex => {
            if let Some((dex, rem1)) = peek_json_str_field(data_str, r#"{"dex":""#) {
                if let Some((user, rem2)) = peek_json_str_field(rem1, r#","user":""#) {
                    let b = rem2.as_bytes();
                    if DEX_KEY_FINDER.find(b).is_none()
                        && USER_KEY_FINDER.find(b).is_none()
                        && UNICODE_ESC_FINDER.find(b).is_none()
                    {
                        return (Some(fold_ascii_lower(user)), Some(Cow::Borrowed(dex)));
                    }
                }
            } else if let Some((user, rem1)) = peek_json_str_field(data_str, r#"{"user":""#) {
                if let Some((dex, rem2)) = peek_json_str_field(rem1, r#","dex":""#) {
                    let b = rem2.as_bytes();
                    if DEX_KEY_FINDER.find(b).is_none()
                        && USER_KEY_FINDER.find(b).is_none()
                        && UNICODE_ESC_FINDER.find(b).is_none()
                    {
                        return (Some(fold_ascii_lower(user)), Some(Cow::Borrowed(dex)));
                    }
                }
            }
            let (user, dex) = parse_two_str_fields(data_str, "user", Some("dex"));
            let Some(user) = user else {
                return (None, None);
            };
            (Some(fold_ascii_lower_cow(user)), dex)
        }
        RouteKind::ByUserState => {
            let user = serde_json::from_str::<WebData3UserKey<'a>>(data_str)
                .ok()
                .and_then(|w| w.0)
                .map(fold_ascii_lower_cow);
            (user, None)
        }
    }
}

#[inline]
fn parse_raw_data_value(data_str: &str) -> Value {
    if data_str == "null" {
        Value::Null
    } else {
        serde_json::from_str::<Value>(data_str).unwrap_or(Value::Null)
    }
}

// =============================================================================
// Single-pass compact JSON validator + routing-key extractor
// =============================================================================

#[inline(always)]
fn skip_json_ws(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    while i < len && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

/// Scans an unescaped RFC 8259 JSON string starting at the opening `"` at `start_quote`,
/// returning the byte index immediately AFTER the closing `"`.
///
/// Returns `None` on any `\` escape, unescaped control byte `< 0x20`, or unterminated string
/// (causing callers to fall back cleanly to `serde_json::from_str::<RawEnvelope>`).
#[inline(always)]
fn scan_unescaped_json_string(bytes: &[u8], start_quote: usize) -> Option<usize> {
    let len = bytes.len();
    let mut i = start_quote + 1;

    // 8-byte SWAR scan: reject bytes < 0x20, '"' (0x22), and '\\' (0x5C) in parallel.
    while i + 8 <= len {
        let w = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
        let has_ctrl = w.wrapping_sub(0x2020_2020_2020_2020) & !w & 0x8080_8080_8080_8080;
        let q = w ^ 0x2222_2222_2222_2222;
        let has_quote = q.wrapping_sub(0x0101_0101_0101_0101) & !q & 0x8080_8080_8080_8080;
        let bs = w ^ 0x5C5C_5C5C_5C5C_5C5C;
        let has_bs = bs.wrapping_sub(0x0101_0101_0101_0101) & !bs & 0x8080_8080_8080_8080;
        if (has_ctrl | has_quote | has_bs) != 0 {
            break;
        }
        i += 8;
    }

    while i < len {
        let b = bytes[i];
        if b == b'"' {
            return Some(i + 1);
        }
        if b == b'\\' || b < 0x20 {
            return None;
        }
        i += 1;
    }
    None
}

/// Validates a conservative RFC 8259 JSON number (optional `-`, integer without leading zero,
/// optional `.digits`, <= 18 total digits, no `e`/`E` exponent), returning the byte index
/// immediately after the number. Exponents and >18-digit numbers return `None` to fall back
/// to `serde_json` (which handles float overflow checks).
#[inline(always)]
fn scan_simple_json_number(bytes: &[u8], mut i: usize) -> Option<usize> {
    let len = bytes.len();
    if i < len && bytes[i] == b'-' {
        i += 1;
    }
    if i >= len {
        return None;
    }
    let mut digits = 0usize;
    if bytes[i] == b'0' {
        i += 1;
        digits = 1;
        if i < len && bytes[i].is_ascii_digit() {
            return None;
        }
    } else if bytes[i].is_ascii_digit() {
        while i < len && bytes[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    } else {
        return None;
    }
    if i < len && bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < len && bytes[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
        if i == frac_start {
            return None;
        }
    }
    if digits > 18 || (i < len && (bytes[i] == b'e' || bytes[i] == b'E')) {
        return None;
    }
    Some(i)
}

#[inline(always)]
fn classify_route_key(
    route: Option<RouteKind>,
    depth: usize,
    key: &str,
    in_user_state: bool,
    in_trades_first: bool,
) -> u8 {
    let Some(kind) = route else {
        return 0;
    };
    match kind {
        RouteKind::ByCoin => u8::from(depth == 1 && key == "coin"),
        RouteKind::ByUser => u8::from(depth == 1 && key == "user"),
        RouteKind::ByCoinUser => {
            if depth != 1 {
                0
            } else if key == "coin" {
                1
            } else if key == "user" {
                2
            } else {
                0
            }
        }
        RouteKind::ByCandle => {
            if depth != 1 {
                0
            } else if key == "s" {
                1
            } else if key == "i" {
                2
            } else {
                0
            }
        }
        RouteKind::ByUserDex => {
            if depth != 1 {
                0
            } else if key == "user" {
                1
            } else if key == "dex" {
                2
            } else {
                0
            }
        }
        RouteKind::ByUserState => {
            if depth == 1 && key == "userState" {
                3
            } else if depth == 2 && in_user_state && key == "user" {
                1
            } else {
                0
            }
        }
        RouteKind::ByTradesCoin => u8::from(depth == 2 && in_trades_first && key == "coin"),
    }
}

#[inline]
fn finalize_compact_route_keys<'a>(
    route: Option<RouteKind>,
    primary: Option<&'a str>,
    secondary: Option<&'a str>,
) -> (Option<Cow<'a, str>>, Option<Cow<'a, str>>) {
    match route {
        None => (None, None),
        Some(RouteKind::ByCoin | RouteKind::ByTradesCoin) => (primary.map(Cow::Borrowed), None),
        Some(RouteKind::ByUser | RouteKind::ByUserState) => (primary.map(fold_ascii_lower), None),
        Some(RouteKind::ByCoinUser) => match primary {
            Some(coin) => (Some(Cow::Borrowed(coin)), secondary.map(fold_ascii_lower)),
            None => (None, None),
        },
        Some(RouteKind::ByCandle) => match primary {
            Some(coin) => (Some(Cow::Borrowed(coin)), secondary.map(Cow::Borrowed)),
            None => (None, None),
        },
        Some(RouteKind::ByUserDex) => match primary {
            Some(user) => (Some(fold_ascii_lower(user)), secondary.map(Cow::Borrowed)),
            None => (None, None),
        },
    }
}

/// Validates that `body` is a single complete unescaped RFC 8259 JSON value with zero trailing
/// tokens (proving the surrounding `{"channel":"<ch>","data":<body>}` frame has no duplicate or
/// trailing outer keys), while simultaneously extracting `(primary, secondary)` routing keys with
/// exact last-key-wins semantics in one zero-allocation pass.
///
/// Conservatively returns `None` on any `\` escape, `e`/`E` exponent, >18-digit number, nesting
/// deeper than 64, trailing outer tokens, or invalid JSON so the caller falls back to
/// `serde_json::from_str::<RawEnvelope>`.
fn validate_and_extract_compact_data<'a>(
    body: &'a str,
    route: Option<RouteKind>,
) -> Option<(Option<Cow<'a, str>>, Option<Cow<'a, str>>)> {
    const OBJ: u8 = 0;
    const ARR: u8 = 1;

    let bytes = body.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    let mut stack = [0u8; 64];
    let mut depth = 0usize;

    let mut primary: Option<&'a str> = None;
    let mut secondary: Option<&'a str> = None;
    let mut capture: u8 = 0;
    let mut in_user_state = false;
    let mut in_trades_first = false;
    let mut trades_idx = 0usize;

    'value: loop {
        if i < len && bytes[i] <= b' ' {
            i = skip_json_ws(bytes, i);
        }
        if i >= len {
            return None;
        }

        match bytes[i] {
            b'"' => {
                let val_start = i + 1;
                i = scan_unescaped_json_string(bytes, i)?;
                if capture != 0 {
                    let val = &body[val_start..i - 1];
                    match capture {
                        1 => primary = Some(val),
                        2 => secondary = Some(val),
                        3 => primary = None,
                        _ => {}
                    }
                    capture = 0;
                }
            }
            b'{' => {
                i += 1;
                let opened_user_state = capture == 3;
                match capture {
                    1 => primary = None,
                    2 => secondary = None,
                    3 => {
                        primary = None;
                        in_user_state = true;
                    }
                    _ => {}
                }
                capture = 0;
                let opened_trades_first = depth == 1
                    && matches!(route, Some(RouteKind::ByTradesCoin))
                    && stack[0] == ARR
                    && trades_idx == 0;
                if opened_trades_first {
                    in_trades_first = true;
                }
                if i < len && bytes[i] <= b' ' {
                    i = skip_json_ws(bytes, i);
                }
                if i >= len {
                    return None;
                }
                if bytes[i] == b'}' {
                    i += 1;
                    if opened_user_state {
                        in_user_state = false;
                    }
                    if opened_trades_first {
                        in_trades_first = false;
                    }
                } else {
                    if depth >= stack.len() || bytes[i] != b'"' {
                        return None;
                    }
                    stack[depth] = OBJ;
                    depth += 1;
                    let k_start = i + 1;
                    i = scan_unescaped_json_string(bytes, i)?;
                    let key = &body[k_start..i - 1];
                    if i < len && bytes[i] <= b' ' {
                        i = skip_json_ws(bytes, i);
                    }
                    if i >= len || bytes[i] != b':' {
                        return None;
                    }
                    i += 1;
                    capture = classify_route_key(route, depth, key, in_user_state, in_trades_first);
                    continue 'value;
                }
            }
            b'[' => {
                i += 1;
                if capture != 0 {
                    match capture {
                        1 | 3 => primary = None,
                        2 => secondary = None,
                        _ => {}
                    }
                    capture = 0;
                }
                if i < len && bytes[i] <= b' ' {
                    i = skip_json_ws(bytes, i);
                }
                if i >= len {
                    return None;
                }
                if bytes[i] == b']' {
                    i += 1;
                } else {
                    if depth >= stack.len() {
                        return None;
                    }
                    stack[depth] = ARR;
                    depth += 1;
                    continue 'value;
                }
            }
            b'0'..=b'9' | b'-' => {
                i = scan_simple_json_number(bytes, i)?;
                if capture != 0 {
                    match capture {
                        1 | 3 => primary = None,
                        2 => secondary = None,
                        _ => {}
                    }
                    capture = 0;
                }
            }
            b't' => {
                if !bytes[i..].starts_with(b"true") {
                    return None;
                }
                i += 4;
                if capture != 0 {
                    match capture {
                        1 | 3 => primary = None,
                        2 => secondary = None,
                        _ => {}
                    }
                    capture = 0;
                }
            }
            b'f' => {
                if !bytes[i..].starts_with(b"false") {
                    return None;
                }
                i += 5;
                if capture != 0 {
                    match capture {
                        1 | 3 => primary = None,
                        2 => secondary = None,
                        _ => {}
                    }
                    capture = 0;
                }
            }
            b'n' => {
                if !bytes[i..].starts_with(b"null") {
                    return None;
                }
                i += 4;
                if capture != 0 {
                    match capture {
                        1 | 3 => primary = None,
                        2 => secondary = None,
                        _ => {}
                    }
                    capture = 0;
                }
            }
            _ => return None,
        }

        loop {
            if i < len && bytes[i] <= b' ' {
                i = skip_json_ws(bytes, i);
            }
            if depth == 0 {
                if i != len {
                    return None;
                }
                return Some(finalize_compact_route_keys(route, primary, secondary));
            }
            if i >= len {
                return None;
            }
            if stack[depth - 1] == OBJ {
                match bytes[i] {
                    b',' => {
                        i += 1;
                        if i < len && bytes[i] <= b' ' {
                            i = skip_json_ws(bytes, i);
                        }
                        if i >= len || bytes[i] != b'"' {
                            return None;
                        }
                        let k_start = i + 1;
                        i = scan_unescaped_json_string(bytes, i)?;
                        let key = &body[k_start..i - 1];
                        if i < len && bytes[i] <= b' ' {
                            i = skip_json_ws(bytes, i);
                        }
                        if i >= len || bytes[i] != b':' {
                            return None;
                        }
                        i += 1;
                        capture =
                            classify_route_key(route, depth, key, in_user_state, in_trades_first);
                        continue 'value;
                    }
                    b'}' => {
                        i += 1;
                        depth -= 1;
                        if depth == 1 {
                            in_user_state = false;
                            in_trades_first = false;
                        }
                    }
                    _ => return None,
                }
            } else {
                match bytes[i] {
                    b',' => {
                        i += 1;
                        if depth == 1 {
                            trades_idx += 1;
                        }
                        continue 'value;
                    }
                    b']' => {
                        i += 1;
                        depth -= 1;
                    }
                    _ => return None,
                }
            }
        }
    }
}

// =============================================================================
// Explorer duck-channel detection
// =============================================================================

#[inline]
fn is_explorer_block_event(msg: &Value) -> bool {
    let Some(arr) = msg.as_array() else {
        return false;
    };
    let Some(first) = arr.first().and_then(Value::as_object) else {
        return false;
    };
    first.contains_key("blockTime")
        && first.contains_key("hash")
        && first.contains_key("height")
        && first.contains_key("numTxs")
        && first.contains_key("proposer")
}

#[inline]
fn is_explorer_txs_event(msg: &Value) -> bool {
    let Some(arr) = msg.as_array() else {
        return false;
    };
    let Some(first) = arr.first().and_then(Value::as_object) else {
        return false;
    };
    first.contains_key("action")
        && first.contains_key("block")
        && first.contains_key("error")
        && first.contains_key("hash")
        && first.contains_key("time")
        && first.contains_key("user")
}

// =============================================================================
// EventDispatcher
// =============================================================================

/// Unique identifier for a registered listener in [`EventDispatcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ListenerId(pub u64);

/// Callback flavor stored in [`EventDispatcher`].
#[derive(Clone)]
pub enum ListenerCallback {
    /// Receives a parsed `serde_json::Value` (`data` payload).
    Value(SubscriptionListener),
    /// Receives the raw JSON slice of `data` directly (zero-`Value` single-pass deserialization).
    Raw(RawSubscriptionListener),
}

#[derive(Clone)]
struct ListenerEntry {
    id: ListenerId,
    callback: ListenerCallback,
}

/// Copy-on-write listener storage for a single dispatch slot:
/// - `One`: single listener (common case, 0 heap allocations on dispatch).
/// - `Many`: shared immutable slice (`Arc` clone = single atomic increment, 0 Vec copies on dispatch).
#[derive(Clone)]
enum SlotListeners {
    One(ListenerEntry),
    Many(Arc<[ListenerEntry]>),
}

impl SlotListeners {
    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::One(_) => 1,
            Self::Many(slice) => slice.len(),
        }
    }

    /// Returns `(value_listener_count, raw_listener_count)` in this slot.
    #[inline]
    fn count_kinds(&self) -> (usize, usize) {
        match self {
            Self::One(e) => match e.callback {
                ListenerCallback::Value(_) => (1, 0),
                ListenerCallback::Raw(_) => (0, 1),
            },
            Self::Many(slice) => {
                let mut vals = 0usize;
                let mut raws = 0usize;
                for e in slice.iter() {
                    match e.callback {
                        ListenerCallback::Value(_) => vals += 1,
                        ListenerCallback::Raw(_) => raws += 1,
                    }
                }
                (vals, raws)
            }
        }
    }

    #[inline]
    fn contains(&self, id: ListenerId) -> bool {
        match self {
            Self::One(e) => e.id == id,
            Self::Many(slice) => slice.iter().any(|e| e.id == id),
        }
    }

    fn push(&mut self, entry: ListenerEntry) {
        match self {
            Self::One(existing) => {
                let slice: Arc<[ListenerEntry]> = Arc::from([existing.clone(), entry]);
                *self = Self::Many(slice);
            }
            Self::Many(slice) => {
                let mut vec = Vec::with_capacity(slice.len() + 1);
                vec.extend_from_slice(slice);
                vec.push(entry);
                *self = Self::Many(Arc::from(vec));
            }
        }
    }

    /// Removes `id`. Returns `(removed, is_now_empty)`.
    fn remove(&mut self, id: ListenerId) -> (bool, bool) {
        match self {
            Self::One(existing) => {
                if existing.id == id {
                    (true, true)
                } else {
                    (false, false)
                }
            }
            Self::Many(slice) => {
                let Some(pos) = slice.iter().position(|e| e.id == id) else {
                    return (false, false);
                };
                if slice.len() == 2 {
                    let other = slice[if pos == 0 { 1 } else { 0 }].clone();
                    *self = Self::One(other);
                    (true, false)
                } else {
                    let mut vec = Vec::with_capacity(slice.len() - 1);
                    vec.extend_from_slice(&slice[..pos]);
                    vec.extend_from_slice(&slice[pos + 1..]);
                    *self = Self::Many(Arc::from(vec));
                    (true, false)
                }
            }
        }
    }
}

struct ChannelDispatch {
    route: Option<RouteKind>,
    bare: Option<SlotListeners>,
    primary: FxHashMap<String, SlotListeners>,
    compound: FxHashMap<String, FxHashMap<String, SlotListeners>>,
}

impl ChannelDispatch {
    fn new(route: Option<RouteKind>) -> Self {
        Self {
            route,
            bare: None,
            primary: FxHashMap::default(),
            compound: FxHashMap::default(),
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.bare.is_none() && self.primary.is_empty() && self.compound.is_empty()
    }
}

struct DispatcherState {
    channels: FxHashMap<String, ChannelDispatch>,
    total_listeners: usize,
}

/// High-speed per-channel WebSocket event dispatcher with NUL-delimited compound routing
/// and zero-parse unlistened channel pre-filtering.
///
/// Mirrors `HyperliquidEventTarget` in `_events.ts`. All methods are thread-safe (`&self`),
/// deadlock-free under re-entrant listener add/remove, and isolate panicking callbacks.
pub struct EventDispatcher {
    state: RwLock<DispatcherState>,
    next_id: AtomicU64,
    generation: AtomicU64,
}

impl Default for EventDispatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl EventDispatcher {
    /// Creates an empty `EventDispatcher`.
    pub fn new() -> Self {
        Self {
            state: RwLock::new(DispatcherState {
                channels: FxHashMap::default(),
                total_listeners: 0,
            }),
            next_id: AtomicU64::new(1),
            generation: AtomicU64::new(0),
        }
    }

    /// Registers a `Value` `listener` for `event_type` (bare channel `"allMids"`, primary
    /// `"l2Book\0BTC"`, or compound `"candle\0BTC\01m"`). Returns a [`ListenerId`] for removal.
    pub fn add_listener(&self, event_type: &str, listener: SubscriptionListener) -> ListenerId {
        self.add_callback(event_type, ListenerCallback::Value(listener))
    }

    /// Registers a zero-`Value` raw JSON `listener` for `event_type`.
    ///
    /// On [`Self::dispatch_raw_text`], the callback receives the borrowed raw JSON slice of the
    /// `data` field directly without constructing an intermediate `serde_json::Value`.
    pub fn add_raw_listener(
        &self,
        event_type: &str,
        listener: RawSubscriptionListener,
    ) -> ListenerId {
        self.add_callback(event_type, ListenerCallback::Raw(listener))
    }

    /// Registers either a `Value` or `Raw` [`ListenerCallback`] for `event_type`.
    pub fn add_callback(&self, event_type: &str, callback: ListenerCallback) -> ListenerId {
        let id = ListenerId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let entry = ListenerEntry { id, callback };

        let mut state = self.state.write();
        let (channel, rest) = match event_type.split_once(KEY_SEPARATOR) {
            Some((ch, r)) => (ch, Some(r)),
            None => (event_type, None),
        };

        let dispatch = state
            .channels
            .entry(channel.to_owned())
            .or_insert_with(|| ChannelDispatch::new(route_kind(channel)));

        match rest {
            None => match &mut dispatch.bare {
                Some(slot) => slot.push(entry),
                None => dispatch.bare = Some(SlotListeners::One(entry)),
            },
            Some(key_part) => {
                if dispatch.route.is_some_and(RouteKind::has_secondary) {
                    if let Some((primary_key, secondary_key)) = key_part.split_once(KEY_SEPARATOR) {
                        let by_sec = dispatch.compound.entry(primary_key.to_owned()).or_default();
                        match by_sec.get_mut(secondary_key) {
                            Some(slot) => slot.push(entry),
                            None => {
                                by_sec.insert(secondary_key.to_owned(), SlotListeners::One(entry));
                            }
                        }
                    } else {
                        match dispatch.primary.get_mut(key_part) {
                            Some(slot) => slot.push(entry),
                            None => {
                                dispatch
                                    .primary
                                    .insert(key_part.to_owned(), SlotListeners::One(entry));
                            }
                        }
                    }
                } else {
                    match dispatch.primary.get_mut(key_part) {
                        Some(slot) => slot.push(entry),
                        None => {
                            dispatch
                                .primary
                                .insert(key_part.to_owned(), SlotListeners::One(entry));
                        }
                    }
                }
            }
        }

        state.total_listeners += 1;
        self.generation.fetch_add(1, Ordering::Release);
        id
    }

    /// Removes the listener identified by `id` from `event_type`. Returns `true` if removed.
    pub fn remove_listener(&self, event_type: &str, id: ListenerId) -> bool {
        let mut state = self.state.write();
        let (channel, rest) = match event_type.split_once(KEY_SEPARATOR) {
            Some((ch, r)) => (ch, Some(r)),
            None => (event_type, None),
        };

        let Some(dispatch) = state.channels.get_mut(channel) else {
            return false;
        };

        let removed = match rest {
            None => {
                if let Some(slot) = &mut dispatch.bare {
                    let (rem, empty) = slot.remove(id);
                    if empty {
                        dispatch.bare = None;
                    }
                    rem
                } else {
                    false
                }
            }
            Some(key_part) => {
                if dispatch.route.is_some_and(RouteKind::has_secondary) {
                    if let Some((primary_key, secondary_key)) = key_part.split_once(KEY_SEPARATOR) {
                        if let Some(by_sec) = dispatch.compound.get_mut(primary_key) {
                            let rem = if let Some(slot) = by_sec.get_mut(secondary_key) {
                                let (r, empty) = slot.remove(id);
                                if empty {
                                    by_sec.remove(secondary_key);
                                }
                                r
                            } else {
                                false
                            };
                            if by_sec.is_empty() {
                                dispatch.compound.remove(primary_key);
                            }
                            rem
                        } else {
                            false
                        }
                    } else if let Some(slot) = dispatch.primary.get_mut(key_part) {
                        let (r, empty) = slot.remove(id);
                        if empty {
                            dispatch.primary.remove(key_part);
                        }
                        r
                    } else {
                        false
                    }
                } else if let Some(slot) = dispatch.primary.get_mut(key_part) {
                    let (r, empty) = slot.remove(id);
                    if empty {
                        dispatch.primary.remove(key_part);
                    }
                    r
                } else {
                    false
                }
            }
        };

        if removed {
            if dispatch.is_empty() {
                state.channels.remove(channel);
            }
            state.total_listeners -= 1;
            self.generation.fetch_add(1, Ordering::Release);
        }
        removed
    }

    /// Returns `true` if at least one listener is registered on `channel` (bare or routed).
    #[inline]
    pub fn has_channel(&self, channel: &str) -> bool {
        self.state.read().channels.contains_key(channel)
    }

    /// Total number of active listener registrations across all channels.
    #[inline]
    pub fn listener_count(&self) -> usize {
        self.state.read().total_listeners
    }

    /// Checks whether a specific listener `id` is still live on `channel` (used only when
    /// `generation` changed mid-dispatch due to re-entrant listener removal).
    fn is_listener_live(
        &self,
        channel: &str,
        primary: Option<&str>,
        secondary: Option<&str>,
        slot_kind: u8,
        id: ListenerId,
    ) -> bool {
        let state = self.state.read();
        let Some(dispatch) = state.channels.get(channel) else {
            return false;
        };
        match slot_kind {
            0 => primary
                .zip(secondary)
                .and_then(|(p, s)| dispatch.compound.get(p)?.get(s))
                .is_some_and(|slot| slot.contains(id)),
            1 => primary
                .and_then(|p| dispatch.primary.get(p))
                .is_some_and(|slot| slot.contains(id)),
            _ => dispatch.bare.as_ref().is_some_and(|slot| slot.contains(id)),
        }
    }

    /// Parses minimally (only when listened!) and dispatches a raw WebSocket text frame.
    ///
    /// - Unlistened channels are skipped in zero-parse SIMD pre-filter (`peek_raw_channel` +
    ///   `memchr::memmem::Finder`).
    /// - Listened object frames parse ONLY the minimal borrowed envelope (`channel` + `&RawValue`)
    ///   and (when routed) extract ONLY the 1–2 routing keys without allocating any `Value`/`IndexMap`.
    /// - Unsubscribed coins/users return `0` with ZERO full JSON parse!
    /// - `Raw` listeners receive the borrowed `data` slice directly; `Value` is parsed lazily ONLY
    ///   when at least one `Value` listener matches.
    ///
    /// Returns the number of listener invocations performed.
    pub fn dispatch_raw_text(&self, raw: &str) -> usize {
        // Fast path for compact `{"channel":"<name>"...` envelopes: single lock acquisition,
        // zero-parse skip for unlistened channels, and single-pass SWAR JSON validation +
        // routing-key extraction for compact `,"data":<body>}` frames (avoiding `RawEnvelope`'s
        // recursive `serde_json` parse and extra route-key scans).
        if let Some((channel, remainder)) = peek_raw_channel(raw) {
            let gen_before = self.generation.load(Ordering::Acquire);
            let fast_match = {
                let state = self.state.read();
                if let Some(dispatch) = state.channels.get(channel) {
                    if remainder == "}" {
                        Some((
                            "null",
                            None,
                            None,
                            dispatch.bare.clone(),
                            None,
                            None,
                            dispatch.route.is_some(),
                        ))
                    } else if let Some(body) = remainder
                        .strip_prefix(r#","data":"#)
                        .and_then(|s| s.strip_suffix('}'))
                    {
                        let route_for_scan = dispatch
                            .route
                            .filter(|_| !dispatch.primary.is_empty() || !dispatch.compound.is_empty());
                        validate_and_extract_compact_data(body, route_for_scan).map(
                            |(p_cow, s_cow)| {
                                if let Some(kind) = dispatch.route {
                                    let mut compound_slot = None;
                                    let mut primary_slot = None;
                                    if let Some(ref p) = p_cow {
                                        if kind.has_secondary() {
                                            if let Some(ref s) = s_cow {
                                                compound_slot = dispatch
                                                    .compound
                                                    .get(p.as_ref())
                                                    .and_then(|m| m.get(s.as_ref()))
                                                    .cloned();
                                            }
                                        }
                                        primary_slot = dispatch.primary.get(p.as_ref()).cloned();
                                    }
                                    let bare_slot = dispatch.bare.clone();
                                    let slot_listeners =
                                        compound_slot.as_ref().map_or(0, SlotListeners::len)
                                            + primary_slot.as_ref().map_or(0, SlotListeners::len)
                                            + bare_slot.as_ref().map_or(0, SlotListeners::len);
                                    let (p_own, s_own) = if slot_listeners > 1 {
                                        (p_cow.map(Cow::into_owned), s_cow.map(Cow::into_owned))
                                    } else {
                                        (None, None)
                                    };
                                    (body, compound_slot, primary_slot, bare_slot, p_own, s_own, true)
                                } else {
                                    (body, None, None, dispatch.bare.clone(), None, None, false)
                                }
                            },
                        )
                    } else {
                        None
                    }
                } else {
                    drop(state);
                    if remainder_has_no_channel_override(remainder) {
                        return 0;
                    }
                    None
                }
            };
            if let Some((data_str, compound_slot, primary_slot, bare_slot, p_own, s_own, is_routed)) =
                fast_match
            {
                return self.deliver_matched_raw_slots(
                    channel,
                    data_str,
                    gen_before,
                    compound_slot,
                    primary_slot,
                    bare_slot,
                    p_own,
                    s_own,
                    is_routed,
                );
            }
        } else {
            let first_non_ws = raw
                .as_bytes()
                .iter()
                .find(|b| !b.is_ascii_whitespace())
                .copied();
            if first_non_ws == Some(b'[') {
                // Raw JSON array can only match explorer duck-channels.
                let has_explorer = {
                    let state = self.state.read();
                    state.channels.contains_key("explorerBlock_")
                        || state.channels.contains_key("explorerTxs_")
                };
                if !has_explorer {
                    return 0;
                }
                let Ok(msg) = serde_json::from_str::<Value>(raw) else {
                    return 0;
                };
                return self.dispatch_value(msg);
            }
        }

        let Ok(env) = serde_json::from_str::<RawEnvelope<'_>>(raw) else {
            return 0;
        };
        let Some(channel) = env.channel else {
            return 0;
        };
        self.dispatch_raw_channel_data(channel.as_ref(), env.data)
    }

    /// Dispatches a raw borrowed `data` slice for `channel` across matching compound, primary,
    /// and bare slots without building a `serde_json::Value` unless a `Value` listener matches.
    fn dispatch_raw_channel_data(&self, channel: &str, data_raw: Option<&RawValue>) -> usize {
        let gen_before = self.generation.load(Ordering::Acquire);
        let data_str = data_raw.map_or("null", RawValue::get);

        let (compound_slot, primary_slot, bare_slot, primary_owned, secondary_owned, is_routed) = {
            let state = self.state.read();
            let Some(dispatch) = state.channels.get(channel) else {
                return 0;
            };
            if let Some(kind) = dispatch.route {
                let (p_cow, s_cow) = if !dispatch.primary.is_empty() || !dispatch.compound.is_empty()
                {
                    match data_raw {
                        Some(raw_val) => extract_raw_route_keys(kind, raw_val.get()),
                        None => (None, None),
                    }
                } else {
                    (None, None)
                };
                let mut compound_slot = None;
                let mut primary_slot = None;
                if let Some(ref p) = p_cow {
                    if kind.has_secondary() {
                        if let Some(ref s) = s_cow {
                            compound_slot = dispatch
                                .compound
                                .get(p.as_ref())
                                .and_then(|m| m.get(s.as_ref()))
                                .cloned();
                        }
                    }
                    primary_slot = dispatch.primary.get(p.as_ref()).cloned();
                }
                let bare_slot = dispatch.bare.clone();
                let slot_listeners = compound_slot.as_ref().map_or(0, SlotListeners::len)
                    + primary_slot.as_ref().map_or(0, SlotListeners::len)
                    + bare_slot.as_ref().map_or(0, SlotListeners::len);
                let (p_own, s_own) = if slot_listeners > 1 {
                    (p_cow.map(Cow::into_owned), s_cow.map(Cow::into_owned))
                } else {
                    (None, None)
                };
                (compound_slot, primary_slot, bare_slot, p_own, s_own, true)
            } else {
                (None, None, dispatch.bare.clone(), None, None, false)
            }
        };

        self.deliver_matched_raw_slots(
            channel,
            data_str,
            gen_before,
            compound_slot,
            primary_slot,
            bare_slot,
            primary_owned,
            secondary_owned,
            is_routed,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn deliver_matched_raw_slots(
        &self,
        channel: &str,
        data_str: &str,
        gen_before: u64,
        compound_slot: Option<SlotListeners>,
        primary_slot: Option<SlotListeners>,
        bare_slot: Option<SlotListeners>,
        primary_owned: Option<String>,
        secondary_owned: Option<String>,
        is_routed: bool,
    ) -> usize {
        let c_len = compound_slot.as_ref().map_or(0, SlotListeners::len);
        let p_len = primary_slot.as_ref().map_or(0, SlotListeners::len);
        let b_len = bare_slot.as_ref().map_or(0, SlotListeners::len);
        let total = c_len + p_len + b_len;
        if total == 0 {
            return 0;
        }

        // Fast path: exactly one listener across all matched slots — zero clones, zero Value parse
        // when the listener is `Raw`!
        if total == 1 {
            let (entry, was_bare) = match (compound_slot, primary_slot, bare_slot) {
                (Some(SlotListeners::One(e)), _, _) => (e, false),
                (_, Some(SlotListeners::One(e)), _) => (e, false),
                (_, _, Some(SlotListeners::One(e))) => (e, true),
                _ => unreachable!("total == 1 guarantees a single SlotListeners::One"),
            };
            match &entry.callback {
                ListenerCallback::Raw(cb) => invoke_raw_isolated(cb, data_str),
                ListenerCallback::Value(cb) => {
                    invoke_value_isolated(cb, parse_raw_data_value(data_str));
                }
            }
            if is_routed && !was_bare && self.generation.load(Ordering::Acquire) != gen_before {
                let maybe_bare = self
                    .state
                    .read()
                    .channels
                    .get(channel)
                    .and_then(|d| d.bare.clone());
                if let Some(slot) = maybe_bare {
                    let bare_gen = self.generation.load(Ordering::Acquire);
                    let mut parsed_value = None;
                    let mut remaining_values = slot.count_kinds().0;
                    return 1 + self.deliver_slot_from_raw(
                        channel,
                        None,
                        None,
                        2,
                        &slot,
                        data_str,
                        &mut parsed_value,
                        &mut remaining_values,
                        bare_gen,
                    );
                }
            }
            return 1;
        }

        let p_ref = primary_owned.as_deref();
        let s_ref = secondary_owned.as_deref();
        let mut delivered = 0usize;
        let mut parsed_value: Option<Value> = None;
        let mut remaining_values = compound_slot.as_ref().map_or(0, |s| s.count_kinds().0)
            + primary_slot.as_ref().map_or(0, |s| s.count_kinds().0)
            + bare_slot.as_ref().map_or(0, |s| s.count_kinds().0);

        if let Some(slot) = compound_slot {
            delivered += self.deliver_slot_from_raw(
                channel,
                p_ref,
                s_ref,
                0,
                &slot,
                data_str,
                &mut parsed_value,
                &mut remaining_values,
                gen_before,
            );
        }

        if let Some(slot) = primary_slot {
            delivered += self.deliver_slot_from_raw(
                channel,
                p_ref,
                s_ref,
                1,
                &slot,
                data_str,
                &mut parsed_value,
                &mut remaining_values,
                gen_before,
            );
        }

        let effective_bare = if is_routed && self.generation.load(Ordering::Acquire) != gen_before {
            let refreshed = self
                .state
                .read()
                .channels
                .get(channel)
                .and_then(|d| d.bare.clone());
            remaining_values = refreshed.as_ref().map_or(0, |s| s.count_kinds().0);
            refreshed
        } else {
            bare_slot
        };

        if let Some(slot) = effective_bare {
            let bare_gen = if is_routed {
                self.generation.load(Ordering::Acquire)
            } else {
                gen_before
            };
            delivered += self.deliver_slot_from_raw(
                channel,
                None,
                None,
                2,
                &slot,
                data_str,
                &mut parsed_value,
                &mut remaining_values,
                bare_gen,
            );
        }

        delivered
    }

    /// Dispatches an already-parsed JSON frame value.
    ///
    /// Handles standard `{ "channel": ..., "data": ... }` envelopes (including `pong` with
    /// no `"data"` field) and synthetic explorer arrays (`explorerBlock_`, `explorerTxs_`).
    pub fn dispatch_value(&self, mut msg: Value) -> usize {
        if let Some(obj) = msg.as_object_mut() {
            if let Some(Value::String(channel)) = obj.get("channel") {
                let channel = channel.clone();
                let data = obj.remove("data").unwrap_or(Value::Null);
                return self.dispatch_channel_data(&channel, data);
            }
            return 0;
        }
        if is_explorer_block_event(&msg) {
            return self.dispatch_bare_only("explorerBlock_", msg);
        }
        if is_explorer_txs_event(&msg) {
            return self.dispatch_bare_only("explorerTxs_", msg);
        }
        0
    }

    /// Dispatches `data` directly to bare listeners of `channel`.
    fn dispatch_bare_only(&self, channel: &str, data: Value) -> usize {
        let gen_before = self.generation.load(Ordering::Acquire);
        let bare = {
            let state = self.state.read();
            state.channels.get(channel).and_then(|d| d.bare.clone())
        };
        let Some(slot) = bare else {
            return 0;
        };
        let (mut remaining_values, mut remaining_raws) = slot.count_kinds();
        let mut data_opt = Some(data);
        let mut serialized_raw = None;
        self.deliver_slot_from_value(
            channel,
            None,
            None,
            2,
            &slot,
            &mut data_opt,
            &mut serialized_raw,
            &mut remaining_values,
            &mut remaining_raws,
            false,
            gen_before,
        )
    }

    /// Dispatches `data` for `channel` across matching compound, primary, and bare slots.
    ///
    /// Returns the number of listener invocations performed.
    pub fn dispatch_channel_data(&self, channel: &str, data: Value) -> usize {
        let gen_before = self.generation.load(Ordering::Acquire);

        let (compound_slot, primary_slot, bare_slot, primary_owned, secondary_owned, is_routed) = {
            let state = self.state.read();
            let Some(dispatch) = state.channels.get(channel) else {
                return 0;
            };
            if let Some(kind) = dispatch.route {
                let (p_cow, s_cow) = frame_route_keys_cow(kind, &data);
                let mut compound_slot = None;
                let mut primary_slot = None;
                if let Some(ref p) = p_cow {
                    if kind.has_secondary() {
                        if let Some(ref s) = s_cow {
                            compound_slot = dispatch
                                .compound
                                .get(p.as_ref())
                                .and_then(|m| m.get(s.as_ref()))
                                .cloned();
                        }
                    }
                    primary_slot = dispatch.primary.get(p.as_ref()).cloned();
                }
                let bare_slot = dispatch.bare.clone();
                // Only allocate owned key strings when we have > 1 listener or multiple slots
                // that might need re-entrant liveness re-checks.
                let slot_listeners = compound_slot.as_ref().map_or(0, SlotListeners::len)
                    + primary_slot.as_ref().map_or(0, SlotListeners::len)
                    + bare_slot.as_ref().map_or(0, SlotListeners::len);
                let (p_own, s_own) = if slot_listeners > 1 {
                    (p_cow.map(Cow::into_owned), s_cow.map(Cow::into_owned))
                } else {
                    (None, None)
                };
                (compound_slot, primary_slot, bare_slot, p_own, s_own, true)
            } else {
                (None, None, dispatch.bare.clone(), None, None, false)
            }
        };

        // Fast path: exactly one listener across all matched slots — move `data` with zero clones!
        let c_len = compound_slot.as_ref().map_or(0, SlotListeners::len);
        let p_len = primary_slot.as_ref().map_or(0, SlotListeners::len);
        let b_len = bare_slot.as_ref().map_or(0, SlotListeners::len);
        let total = c_len + p_len + b_len;
        if total == 0 {
            return 0;
        }
        if total == 1 {
            let entry = match (compound_slot, primary_slot, bare_slot) {
                (Some(SlotListeners::One(e)), _, _)
                | (_, Some(SlotListeners::One(e)), _)
                | (_, _, Some(SlotListeners::One(e))) => e,
                _ => unreachable!("total == 1 guarantees a single SlotListeners::One"),
            };
            match &entry.callback {
                ListenerCallback::Value(cb) => invoke_value_isolated(cb, data),
                ListenerCallback::Raw(cb) => {
                    let raw = serde_json::to_string(&data).unwrap_or_else(|_| "null".to_owned());
                    invoke_raw_isolated(cb, &raw);
                }
            }
            return 1;
        }

        let p_ref = primary_owned.as_deref();
        let s_ref = secondary_owned.as_deref();
        let mut delivered = 0usize;
        let mut data_opt = Some(data);
        let mut serialized_raw: Option<String> = None;

        let (cv, cr) = compound_slot.as_ref().map_or((0, 0), SlotListeners::count_kinds);
        let (pv, pr) = primary_slot.as_ref().map_or((0, 0), SlotListeners::count_kinds);
        let (bv, br) = bare_slot.as_ref().map_or((0, 0), SlotListeners::count_kinds);
        let mut remaining_values = cv + pv + bv;
        let mut remaining_raws = cr + pr + br;

        if let Some(slot) = compound_slot {
            delivered += self.deliver_slot_from_value(
                channel,
                p_ref,
                s_ref,
                0,
                &slot,
                &mut data_opt,
                &mut serialized_raw,
                &mut remaining_values,
                &mut remaining_raws,
                is_routed,
                gen_before,
            );
        }

        if let Some(slot) = primary_slot {
            delivered += self.deliver_slot_from_value(
                channel,
                p_ref,
                s_ref,
                1,
                &slot,
                &mut data_opt,
                &mut serialized_raw,
                &mut remaining_values,
                &mut remaining_raws,
                is_routed,
                gen_before,
            );
        }

        // Match `_events.ts` line 620: if a routed callback registered/removed a bare listener
        // mid-frame, observe the updated bare slot.
        let effective_bare = if is_routed && self.generation.load(Ordering::Acquire) != gen_before {
            let refreshed = self
                .state
                .read()
                .channels
                .get(channel)
                .and_then(|d| d.bare.clone());
            let (nv, nr) = refreshed.as_ref().map_or((0, 0), SlotListeners::count_kinds);
            remaining_values = nv;
            remaining_raws = nr;
            refreshed
        } else {
            bare_slot
        };

        if let Some(slot) = effective_bare {
            let bare_gen = if is_routed {
                self.generation.load(Ordering::Acquire)
            } else {
                gen_before
            };
            delivered += self.deliver_slot_from_value(
                channel,
                None,
                None,
                2,
                &slot,
                &mut data_opt,
                &mut serialized_raw,
                &mut remaining_values,
                &mut remaining_raws,
                false,
                bare_gen,
            );
        }

        delivered
    }

    #[allow(clippy::too_many_arguments)]
    fn deliver_slot_from_raw(
        &self,
        channel: &str,
        primary: Option<&str>,
        secondary: Option<&str>,
        slot_kind: u8,
        slot: &SlotListeners,
        data_str: &str,
        parsed_value: &mut Option<Value>,
        remaining_values: &mut usize,
        gen_before: u64,
    ) -> usize {
        let mut deliver_one = |entry: &ListenerEntry| -> usize {
            if self.generation.load(Ordering::Acquire) != gen_before
                && !self.is_listener_live(channel, primary, secondary, slot_kind, entry.id)
            {
                if matches!(entry.callback, ListenerCallback::Value(_)) {
                    *remaining_values = remaining_values.saturating_sub(1);
                }
                return 0;
            }
            match &entry.callback {
                ListenerCallback::Raw(cb) => invoke_raw_isolated(cb, data_str),
                ListenerCallback::Value(cb) => {
                    *remaining_values = remaining_values.saturating_sub(1);
                    let payload = if *remaining_values == 0 {
                        parsed_value
                            .take()
                            .unwrap_or_else(|| parse_raw_data_value(data_str))
                    } else {
                        parsed_value
                            .get_or_insert_with(|| parse_raw_data_value(data_str))
                            .clone()
                    };
                    invoke_value_isolated(cb, payload);
                }
            }
            1
        };

        match slot {
            SlotListeners::One(entry) => deliver_one(entry),
            SlotListeners::Many(entries) => {
                let mut delivered = 0usize;
                for entry in entries.iter() {
                    delivered += deliver_one(entry);
                }
                delivered
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn deliver_slot_from_value(
        &self,
        channel: &str,
        primary: Option<&str>,
        secondary: Option<&str>,
        slot_kind: u8,
        slot: &SlotListeners,
        data_opt: &mut Option<Value>,
        serialized_raw: &mut Option<String>,
        remaining_values: &mut usize,
        remaining_raws: &mut usize,
        keep_data_for_reentrant_bare: bool,
        gen_before: u64,
    ) -> usize {
        let mut deliver_one = |entry: &ListenerEntry| -> usize {
            if self.generation.load(Ordering::Acquire) != gen_before
                && !self.is_listener_live(channel, primary, secondary, slot_kind, entry.id)
            {
                match entry.callback {
                    ListenerCallback::Value(_) => {
                        *remaining_values = remaining_values.saturating_sub(1);
                    }
                    ListenerCallback::Raw(_) => {
                        *remaining_raws = remaining_raws.saturating_sub(1);
                    }
                }
                return 0;
            }
            match &entry.callback {
                ListenerCallback::Value(cb) => {
                    *remaining_values = remaining_values.saturating_sub(1);
                    let can_move = *remaining_values == 0 && !keep_data_for_reentrant_bare;
                    if can_move && *remaining_raws > 0 && serialized_raw.is_none() {
                        if let Some(ref d) = *data_opt {
                            *serialized_raw = serde_json::to_string(d).ok();
                        }
                    }
                    let payload = if can_move {
                        data_opt.take().unwrap_or(Value::Null)
                    } else {
                        data_opt.as_ref().cloned().unwrap_or(Value::Null)
                    };
                    invoke_value_isolated(cb, payload);
                }
                ListenerCallback::Raw(cb) => {
                    *remaining_raws = remaining_raws.saturating_sub(1);
                    let raw_str = serialized_raw.get_or_insert_with(|| {
                        data_opt
                            .as_ref()
                            .and_then(|d| serde_json::to_string(d).ok())
                            .unwrap_or_else(|| "null".to_owned())
                    });
                    invoke_raw_isolated(cb, raw_str.as_str());
                }
            }
            1
        };

        match slot {
            SlotListeners::One(entry) => deliver_one(entry),
            SlotListeners::Many(entries) => {
                let mut delivered = 0usize;
                for entry in entries.iter() {
                    delivered += deliver_one(entry);
                }
                delivered
            }
        }
    }
}

/// Invokes a `Value` listener inside `catch_unwind` so a panicking callback cannot starve
/// sibling listeners or crash the WebSocket reader task.
#[inline]
fn invoke_value_isolated(callback: &SubscriptionListener, data: Value) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        (callback)(data);
    }));
}

/// Invokes a `Raw` listener inside `catch_unwind` so a panicking callback cannot starve
/// sibling listeners or crash the WebSocket reader task.
#[inline]
fn invoke_raw_isolated(callback: &RawSubscriptionListener, data_raw: &str) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        (callback)(data_raw);
    }));
}

// =============================================================================
// Identity & Echo Matching utilities (`_id.ts`)
// =============================================================================

/// Returns `true` when `s` is a `0x`-prefixed hexadecimal string (`/0x[0-9a-f]+/i`).
#[inline]
pub fn is_hex_string(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() > 2
        && bytes[0] == b'0'
        && (bytes[1] == b'x' || bytes[1] == b'X')
        && bytes[2..].iter().all(u8::is_ascii_hexdigit)
}

const MAX_ROUTING_DEPTH: usize = 128;

/// Recursively sorts object keys lexicographically and lowercases `0x`-prefixed hex strings.
pub fn normalize_value(value: &Value) -> Value {
    normalize_value_depth(value, 0)
}

fn normalize_value_depth(value: &Value, depth: usize) -> Value {
    if depth >= MAX_ROUTING_DEPTH {
        return value.clone();
    }
    match value {
        Value::String(s) => {
            if is_hex_string(s) && s.bytes().any(|b| b.is_ascii_uppercase()) {
                Value::String(s.to_ascii_lowercase())
            } else {
                Value::String(s.clone())
            }
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| normalize_value_depth(v, depth + 1))
                .collect(),
        ),
        Value::Object(map) => {
            let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
            keys.sort_unstable();
            let mut out = Map::with_capacity(map.len());
            for k in keys {
                out.insert(k.to_owned(), normalize_value_depth(&map[k], depth + 1));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Builds a canonical string ID from an arbitrary JSON payload (sorted keys, lowercase hex).
pub fn request_to_id(value: &Value) -> String {
    serde_json::to_string(&normalize_value(value)).unwrap_or_default()
}

/// Counts leaf primitive values in `v`; higher values represent more specific payloads.
pub fn specificity(v: &Value) -> usize {
    let mut sum = 0usize;
    let mut stack = vec![v];
    while let Some(cur) = stack.pop() {
        match cur {
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
                sum = sum.saturating_add(1);
            }
            Value::Array(arr) => stack.extend(arr.iter()),
            Value::Object(map) => stack.extend(map.values()),
        }
    }
    sum
}

#[inline]
fn json_numbers_equal(a: &serde_json::Number, b: &serde_json::Number) -> bool {
    if a == b {
        return true;
    }
    if let (Some(x), Some(y)) = (a.as_i64(), b.as_i64()) {
        return x == y;
    }
    if let (Some(x), Some(y)) = (a.as_u64(), b.as_u64()) {
        return x == y;
    }
    if a.is_f64() || b.is_f64() {
        if let (Some(fa), Some(fb)) = (a.as_f64(), b.as_f64()) {
            // Only equate int and float representations within JS safe-integer precision.
            if fa == fb && fa.is_finite() && fa.abs() <= 9_007_199_254_740_992.0 {
                return true;
            }
        }
    }
    false
}

/// Structural equality ignoring object key order and folding `0x`-hex string case.
///
/// Matches `normalizedEquals` in `_id.ts` without allocating normalized clones or JSON strings.
pub fn normalized_equals(a: &Value, b: &Value) -> bool {
    let mut stack = vec![(a, b)];
    while let Some((cur_a, cur_b)) = stack.pop() {
        match (cur_a, cur_b) {
            (Value::Null, Value::Null) => {}
            (Value::Bool(x), Value::Bool(y)) if x == y => {}
            (Value::Number(x), Value::Number(y)) if json_numbers_equal(x, y) => {}
            (Value::String(x), Value::String(y))
                if x == y
                    || (is_hex_string(x) && is_hex_string(y) && x.eq_ignore_ascii_case(y)) => {}
            (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
                stack.extend(x.iter().zip(y.iter()));
            }
            (Value::Object(x), Value::Object(y)) if x.len() == y.len() => {
                for (k, va) in x {
                    let Some(vb) = y.get(k) else {
                        return false;
                    };
                    stack.push((va, vb));
                }
            }
            _ => return false,
        }
    }
    true
}

/// Returns `true` if every key/value in `pending` is present in `echo` with a matching value
/// (case-insensitive for `0x` hex strings, exact for other strings and array lengths).
pub fn is_subset(pending: &Value, echo: &Value) -> bool {
    let mut stack = vec![(pending, echo)];
    while let Some((cur_sub, cur_sup)) = stack.pop() {
        match (cur_sub, cur_sup) {
            (Value::Null, Value::Null) => {}
            (Value::Bool(x), Value::Bool(y)) if x == y => {}
            (Value::Number(x), Value::Number(y)) if json_numbers_equal(x, y) => {}
            (Value::String(x), Value::String(y))
                if x == y
                    || (is_hex_string(x) && is_hex_string(y) && x.eq_ignore_ascii_case(y)) => {}
            (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
                stack.extend(x.iter().zip(y.iter()));
            }
            (Value::Object(sub), Value::Object(sup)) => {
                for (k, va) in sub {
                    let Some(vb) = sup.get(k) else {
                        return false;
                    };
                    stack.push((va, vb));
                }
            }
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn all_19_routed_channels_match_spec() {
        // BY_COIN
        for ch in ["activeAssetCtx", "activeSpotAssetCtx", "bbo", "l2Book"] {
            assert_eq!(payload_event_type(ch, &json!({"coin": "BTC"})), format!("{ch}\0BTC"));
            assert_eq!(frame_route_keys(ch, &json!({"coin": "BTC"})), (Some("BTC".into()), None));
        }
        // BY_COIN_USER
        assert_eq!(
            payload_event_type("activeAssetData", &json!({"coin": "ETH", "user": "0xAbC"})),
            "activeAssetData\0ETH\00xabc"
        );
        assert_eq!(
            frame_route_keys("activeAssetData", &json!({"coin": "ETH", "user": "0xABC"})),
            (Some("ETH".into()), Some("0xabc".into()))
        );
        // BY_CANDLE
        assert_eq!(
            payload_event_type("candle", &json!({"coin": "SOL", "interval": "1m"})),
            "candle\0SOL\01m"
        );
        assert_eq!(
            frame_route_keys("candle", &json!({"s": "SOL", "i": "1m"})),
            (Some("SOL".into()), Some("1m".into()))
        );
        // BY_TRADES_COIN
        assert_eq!(
            payload_event_type("trades", &json!({"coin": "BTC"})),
            "trades\0BTC"
        );
        assert_eq!(
            frame_route_keys("trades", &json!([{"coin": "BTC", "px": "1"}])),
            (Some("BTC".into()), None)
        );
        // BY_USER (8)
        for ch in [
            "allDexsClearinghouseState",
            "spotState",
            "userFills",
            "userFundings",
            "userHistoricalOrders",
            "userNonFundingLedgerUpdates",
            "userTwapHistory",
            "userTwapSliceFills",
        ] {
            assert_eq!(
                payload_event_type(ch, &json!({"user": "0xDeAdBeEf"})),
                format!("{ch}\00xdeadbeef")
            );
            assert_eq!(
                frame_route_keys(ch, &json!({"user": "0xDEADBEEF"})),
                (Some("0xdeadbeef".into()), None)
            );
        }
        // BY_USER_DEX (3) - empty string dex is valid!
        for ch in ["clearinghouseState", "openOrders", "twapStates"] {
            assert_eq!(
                payload_event_type(ch, &json!({"user": "0xAB", "dex": ""})),
                format!("{ch}\00xab\0")
            );
            assert_eq!(
                frame_route_keys(ch, &json!({"user": "0xAB", "dex": "xyz"})),
                (Some("0xab".into()), Some("xyz".into()))
            );
        }
        // BY_USER_STATE
        assert_eq!(
            payload_event_type("webData3", &json!({"user": "0xAB"})),
            "webData3\00xab"
        );
        assert_eq!(
            frame_route_keys("webData3", &json!({"userState": {"user": "0xAB"}})),
            (Some("0xab".into()), None)
        );
        // Broadcast channel
        assert_eq!(payload_event_type("allMids", &json!({"type": "allMids"})), "allMids");
        assert_eq!(frame_route_keys("allMids", &json!({"mids": {}})), (None, None));
    }

    #[test]
    fn raw_channel_prefix_filter() {
        assert_eq!(
            extract_raw_channel_prefix(r#"{"channel":"l2Book","data":{"coin":"BTC"}}"#),
            Some("l2Book")
        );
        assert_eq!(
            extract_raw_channel_prefix(r#"{"channel":"pong"}"#),
            Some("pong")
        );
        // Escape inside channel name -> None
        assert_eq!(
            extract_raw_channel_prefix(r#"{"channel":"l2\u0042ook","data":{}}"#),
            None
        );
        // Duplicate "channel" key -> None
        assert_eq!(
            extract_raw_channel_prefix(r#"{"channel":"a","channel":"b","data":{}}"#),
            None
        );
        // Unicode escape in body -> None
        assert_eq!(
            extract_raw_channel_prefix(r#"{"channel":"a","\u0063hannel":"b"}"#),
            None
        );
        // Explorer array -> None
        assert_eq!(extract_raw_channel_prefix(r#"[{"height":1}]"#), None);
    }

    #[test]
    fn dispatcher_routing_and_explorer_duck_channels() {
        let disp = EventDispatcher::new();
        let btc_hits = Arc::new(AtomicUsize::new(0));
        let bare_hits = Arc::new(AtomicUsize::new(0));
        let block_hits = Arc::new(AtomicUsize::new(0));
        let tx_hits = Arc::new(AtomicUsize::new(0));

        let b = btc_hits.clone();
        let id1 = disp.add_listener("l2Book\0BTC", Arc::new(move |_| { b.fetch_add(1, Ordering::Relaxed); }));
        let br = bare_hits.clone();
        disp.add_listener("l2Book", Arc::new(move |_| { br.fetch_add(1, Ordering::Relaxed); }));
        let blk = block_hits.clone();
        disp.add_listener("explorerBlock_", Arc::new(move |_| { blk.fetch_add(1, Ordering::Relaxed); }));
        let tx = tx_hits.clone();
        disp.add_listener("explorerTxs_", Arc::new(move |_| { tx.fetch_add(1, Ordering::Relaxed); }));

        // Unlistened channel skipped without parsing (even malformed body!)
        assert_eq!(disp.dispatch_raw_text(r#"{"channel":"allMids","data":INVALID_JSON"#), 0);

        // BTC hits routed + bare
        assert_eq!(disp.dispatch_raw_text(r#"{"channel":"l2Book","data":{"coin":"BTC"}}"#), 2);
        assert_eq!(btc_hits.load(Ordering::Relaxed), 1);
        assert_eq!(bare_hits.load(Ordering::Relaxed), 1);

        // ETH hits only bare
        assert_eq!(disp.dispatch_raw_text(r#"{"channel":"l2Book","data":{"coin":"ETH"}}"#), 1);
        assert_eq!(btc_hits.load(Ordering::Relaxed), 1);
        assert_eq!(bare_hits.load(Ordering::Relaxed), 2);

        // Explorer block & tx duck channels
        assert_eq!(
            disp.dispatch_raw_text(r#"[{"blockTime":1,"hash":"0x1","height":1,"numTxs":0,"proposer":"0x2"}]"#),
            1
        );
        assert_eq!(block_hits.load(Ordering::Relaxed), 1);

        assert_eq!(
            disp.dispatch_raw_text(r#"[{"action":{"type":"order"},"block":1,"error":null,"hash":"0x1","time":1,"user":"0x2"}]"#),
            1
        );
        assert_eq!(tx_hits.load(Ordering::Relaxed), 1);

        assert!(disp.remove_listener("l2Book\0BTC", id1));
        assert_eq!(disp.dispatch_raw_text(r#"{"channel":"l2Book","data":{"coin":"BTC"}}"#), 1);
    }

    #[test]
    fn identity_and_subset_matching() {
        let a = json!({"user": "0xAbC123", "type": "userFills"});
        let b = json!({"type": "userFills", "user": "0xabc123"});
        assert_eq!(request_to_id(&a), r#"{"type":"userFills","user":"0xabc123"}"#);
        assert_eq!(request_to_id(&a), request_to_id(&b));
        assert!(normalized_equals(&normalize_value(&a), &b));
        assert!(is_subset(&json!({"coin": "BTC"}), &json!({"coin": "BTC", "nSigFigs": null})));
        assert!(!is_subset(&json!({"coin": "BTC", "nSigFigs": 5}), &json!({"coin": "BTC"})));
        assert_eq!(specificity(&json!({"type": "candle", "coin": "ETH", "interval": "1m"})), 3);
    }

    #[test]
    fn raw_listeners_all_7_route_kinds_escapes_duplicates_and_edge_cases() {
        use parking_lot::Mutex;

        let disp = EventDispatcher::new();
        let captured: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let add = |event_type: &str, tag: &str| {
            let cap = captured.clone();
            let t = tag.to_owned();
            disp.add_raw_listener(
                event_type,
                Arc::new(move |raw: &str| {
                    cap.lock().push((t.clone(), raw.to_owned()));
                }),
            )
        };

        add("l2Book\0BTC", "by_coin");
        add("activeAssetData\0ETH\00xabc", "by_coin_user");
        add("candle\0SOL\01m", "by_candle");
        add("trades\0BTC", "by_trades");
        add("spotState\00xdeadbeef", "by_user");
        add("clearinghouseState\00xab\0", "by_user_dex_empty");
        add("clearinghouseState\00xab\0xyz", "by_user_dex_xyz");
        add("clearinghouseState\00xab", "by_user_dex_primary");
        add("webData3\00xab", "by_user_state");
        add("pong", "pong");

        // 1. ByCoin (matched & unmatched)
        assert_eq!(
            disp.dispatch_raw_text(r#"{"channel":"l2Book","data":{"coin":"BTC","time":1}}"#),
            1
        );
        assert_eq!(
            disp.dispatch_raw_text(r#"{"channel":"l2Book","data":{"coin":"ETH","time":2}}"#),
            0
        );
        // Escaped channel + escaped coin + duplicate keys (last-key-wins)
        assert_eq!(
            disp.dispatch_raw_text(r#"{"channel":"l2\u0042ook","data":{"coin":"B\u0054C"}}"#),
            1
        );
        assert_eq!(
            disp.dispatch_raw_text(
                r#"{"channel":"unlistened","channel":"l2Book","data":{"coin":"ETH","coin":"BTC"}}"#
            ),
            1
        );
        assert_eq!(
            disp.dispatch_raw_text(
                r#"{"channel":"unlistened","\u0063hannel":"l2Book","data":{"coin":"BTC"}}"#
            ),
            1
        );

        // 2. ByCoinUser (uppercase hex in frame)
        assert_eq!(
            disp.dispatch_raw_text(
                r#"{"channel":"activeAssetData","data":{"coin":"ETH","user":"0xAbC","markPx":"1"}}"#
            ),
            1
        );
        assert_eq!(
            disp.dispatch_raw_text(
                r#"{"channel":"activeAssetData","data":{"coin":"ETH","user":"0xdef"}}"#
            ),
            0
        );

        // 3. ByCandle
        assert_eq!(
            disp.dispatch_raw_text(r#"{"channel":"candle","data":{"s":"SOL","i":"1m","t":1}}"#),
            1
        );
        assert_eq!(
            disp.dispatch_raw_text(r#"{"channel":"candle","data":{"s":"SOL","i":"5m","t":1}}"#),
            0
        );

        // 4. ByTradesCoin (multi-trade array, empty array, non-object element)
        assert_eq!(
            disp.dispatch_raw_text(
                r#"{"channel":"trades","data":[{"coin":"BTC","px":"1"},{"coin":"ETH","px":"2"}]}"#
            ),
            1
        );
        assert_eq!(disp.dispatch_raw_text(r#"{"channel":"trades","data":[]}"#), 0);
        assert_eq!(disp.dispatch_raw_text(r#"{"channel":"trades","data":[123]}"#), 0);

        // 5. ByUser (uppercase hex in frame)
        assert_eq!(
            disp.dispatch_raw_text(
                r#"{"channel":"spotState","data":{"user":"0xDeAdBeEf","spotState":{}}}"#
            ),
            1
        );

        // 6. ByUserDex (both key orders, empty dex, non-string dex hits primary only)
        assert_eq!(
            disp.dispatch_raw_text(
                r#"{"channel":"clearinghouseState","data":{"dex":"","user":"0xAB"}}"#
            ),
            2
        );
        assert_eq!(
            disp.dispatch_raw_text(
                r#"{"channel":"clearinghouseState","data":{"user":"0xAB","dex":"xyz"}}"#
            ),
            2
        );
        assert_eq!(
            disp.dispatch_raw_text(
                r#"{"channel":"clearinghouseState","data":{"user":"0xAB","dex":123}}"#
            ),
            1
        );

        // 7. ByUserState (valid + null userState)
        assert_eq!(
            disp.dispatch_raw_text(
                r#"{"channel":"webData3","data":{"userState":{"user":"0xAB"}}}"#
            ),
            1
        );
        assert_eq!(
            disp.dispatch_raw_text(r#"{"channel":"webData3","data":{"userState":null}}"#),
            0
        );

        // 8. Missing data (`pong`) & explicit `data: null` & malformed JSON
        assert_eq!(disp.dispatch_raw_text(r#"{"channel":"pong"}"#), 1);
        assert_eq!(disp.dispatch_raw_text(r#"{"channel":"pong","data":null}"#), 1);
        assert_eq!(disp.dispatch_raw_text(r#"{"channel":"l2Book","data":{INVALID}"#), 0);

        let log = captured.lock();
        let tags: Vec<&str> = log.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(
            tags,
            vec![
                "by_coin",
                "by_coin",
                "by_coin",
                "by_coin",
                "by_coin_user",
                "by_candle",
                "by_trades",
                "by_user",
                "by_user_dex_empty",
                "by_user_dex_primary",
                "by_user_dex_xyz",
                "by_user_dex_primary",
                "by_user_dex_primary",
                "by_user_state",
                "pong",
                "pong",
            ]
        );
        assert_eq!(log[14].1, "null");
        assert_eq!(log[15].1, "null");
    }

    #[test]
    fn mixed_raw_value_dispatch_panic_isolation_and_reentrancy() {
        use parking_lot::Mutex;

        let disp = Arc::new(EventDispatcher::new());
        let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        // Register [Value, panicking Raw, Raw] on same slot to verify ordering, lazy Value/String,
        // and panic isolation in BOTH dispatch_raw_text and dispatch_value.
        {
            let ev = events.clone();
            disp.add_listener(
                "l2Book\0BTC",
                Arc::new(move |v| ev.lock().push(format!("val:{}", v["coin"]))),
            );
        }
        disp.add_raw_listener("l2Book\0BTC", Arc::new(|_| panic!("isolated raw panic")));
        {
            let ev = events.clone();
            disp.add_raw_listener(
                "l2Book\0BTC",
                Arc::new(move |s| ev.lock().push(format!("raw:{s}"))),
            );
        }

        // dispatch_raw_text delivers to all 3 (panic isolated)
        assert_eq!(
            disp.dispatch_raw_text(r#"{"channel":"l2Book","data":{"coin":"BTC"}}"#),
            3
        );
        // dispatch_value delivers to all 3 (Value moves after serializing for Raw!)
        assert_eq!(
            disp.dispatch_value(json!({"channel": "l2Book", "data": {"coin": "BTC"}})),
            3
        );
        {
            let log = events.lock();
            assert_eq!(
                *log,
                vec![
                    r#"val:"BTC""#,
                    r#"raw:{"coin":"BTC"}"#,
                    r#"val:"BTC""#,
                    r#"raw:{"coin":"BTC"}"#,
                ]
            );
        }

        // Explorer duck-channel with Raw + Value listeners and leading whitespace
        let exp_raw = Arc::new(AtomicUsize::new(0));
        let er = exp_raw.clone();
        disp.add_raw_listener("explorerBlock_", Arc::new(move |s| {
            assert!(s.contains("blockTime"));
            er.fetch_add(1, Ordering::Relaxed);
        }));
        assert_eq!(
            disp.dispatch_raw_text(
                r#"  [{"blockTime":1,"hash":"0x1","height":1,"numTxs":0,"proposer":"0x2"}]"#
            ),
            1
        );
        assert_eq!(exp_raw.load(Ordering::Relaxed), 1);

        // Re-entrant removal & re-entrant bare addition during dispatch_raw_text
        let disp2 = Arc::new(EventDispatcher::new());
        let l2_called = Arc::new(AtomicUsize::new(0));
        let bare_called = Arc::new(AtomicUsize::new(0));
        let id2_holder: Arc<Mutex<Option<ListenerId>>> = Arc::new(Mutex::new(None));

        {
            let d = disp2.clone();
            let h = id2_holder.clone();
            let bc = bare_called.clone();
            disp2.add_raw_listener(
                "l2Book\0BTC",
                Arc::new(move |_| {
                    if let Some(id2) = *h.lock() {
                        d.remove_listener("l2Book\0BTC", id2);
                    }
                    let bc2 = bc.clone();
                    d.add_raw_listener("l2Book", Arc::new(move |_| {
                        bc2.fetch_add(1, Ordering::Relaxed);
                    }));
                }),
            );
        }
        {
            let c = l2_called.clone();
            let id2 = disp2.add_listener(
                "l2Book\0BTC",
                Arc::new(move |_| {
                    c.fetch_add(1, Ordering::Relaxed);
                }),
            );
            *id2_holder.lock() = Some(id2);
        }

        assert_eq!(
            disp2.dispatch_raw_text(r#"{"channel":"l2Book","data":{"coin":"BTC"}}"#),
            2 // listener 1 + dynamically added bare listener (listener 2 was removed!)
        );
        assert_eq!(l2_called.load(Ordering::Relaxed), 0);
        assert_eq!(bare_called.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn compact_json_validator_and_route_key_extraction_edge_cases() {
        // 1. Direct validator soundness: malformed JSON MUST return None (forcing RawEnvelope fallback).
        for invalid in [
            "",
            "   ",
            "{",
            "}",
            "[",
            "]",
            "{\"a\":1,}",
            "[1,]",
            "{\"a\":1 \"b\":2}",
            "{\"a\" 1}",
            "{1:2}",
            "{\"a\":}",
            "{\"a\":01}",
            "{\"a\":-01}",
            "{\"a\":-}",
            "{\"a\":1.}",
            "{\"a\":truex}",
            "{\"a\":fals}",
            "{\"a\":nul}",
            "{\"a\":\"unterminated}",
            "{\"a\":\"ctrl\nchar\"}",
            "{\"a\":1}{\"b\":2}",
            "{\"coin\":\"BTC\"},\"channel\":\"other\"",
            "{\"coin\":\"BTC\"},\"data\":{\"coin\":\"ETH\"}",
            "{\"coin\":\"BTC\"},\"extra\":1",
            "{\"a\":1}\x0b",
            "{\"a\":\"escaped\\n\"}",
            "{\"a\":1e5}",
            "{\"a\":1234567890123456789}",
        ] {
            assert!(
                validate_and_extract_compact_data(invalid, Some(RouteKind::ByCoin)).is_none(),
                "expected None for {invalid:?}"
            );
        }

        // 2. Deep nesting (> 64) conservatively falls back to RawEnvelope without panicking.
        let deep = format!("{}0{}", "[".repeat(65), "]".repeat(65));
        assert!(validate_and_extract_compact_data(&deep, None).is_none());

        // 3. Exact last-key-wins and depth-isolation semantics across every RouteKind.
        assert_eq!(
            validate_and_extract_compact_data(
                r#"{"coin":"BTC","nested":{"coin":"WRONG"},"coin":"ETH"}"#,
                Some(RouteKind::ByCoin)
            ),
            Some((Some(Cow::Borrowed("ETH")), None))
        );
        assert_eq!(
            validate_and_extract_compact_data(
                r#"{"coin":"BTC","coin":123}"#,
                Some(RouteKind::ByCoin)
            ),
            Some((None, None))
        );
        assert_eq!(
            validate_and_extract_compact_data(
                r#"{"userState":{"nested":{"user":"0xWRONG"},"user":"0xAbC"},"other":{"userState":{"user":"0xBAD"}}}"#,
                Some(RouteKind::ByUserState)
            ),
            Some((Some(Cow::Owned("0xabc".to_owned())), None))
        );
        assert_eq!(
            validate_and_extract_compact_data(
                r#"{"userState":{"user":"0xAbC"},"userState":null}"#,
                Some(RouteKind::ByUserState)
            ),
            Some((None, None))
        );
        assert_eq!(
            validate_and_extract_compact_data(
                r#"[{"coin":"BTC","nested":{"coin":"WRONG"}},{"coin":"ETH"}]"#,
                Some(RouteKind::ByTradesCoin)
            ),
            Some((Some(Cow::Borrowed("BTC")), None))
        );
        assert_eq!(
            validate_and_extract_compact_data(
                r#"[[{"coin":"WRONG"}],{"coin":"WRONG2"}]"#,
                Some(RouteKind::ByTradesCoin)
            ),
            Some((None, None))
        );
        assert_eq!(
            validate_and_extract_compact_data(
                r#"{"dex":"xyz","user":"0xAbC"}"#,
                Some(RouteKind::ByUserDex)
            ),
            Some((
                Some(Cow::Owned("0xabc".to_owned())),
                Some(Cow::Borrowed("xyz"))
            ))
        );
        assert_eq!(
            validate_and_extract_compact_data(r#"{"dex":"xyz"}"#, Some(RouteKind::ByUserDex)),
            Some((None, None))
        );

        // 4. End-to-end dispatch_raw_text preserves fallback behavior for trailing keys, escapes,
        // exponents, deep arrays, and rejects control bytes inside channel name.
        let disp = EventDispatcher::new();
        let btc_hits = Arc::new(AtomicUsize::new(0));
        let eth_hits = Arc::new(AtomicUsize::new(0));
        let b = btc_hits.clone();
        let e = eth_hits.clone();
        disp.add_raw_listener("l2Book\0BTC", Arc::new(move |_| { b.fetch_add(1, Ordering::Relaxed); }));
        disp.add_raw_listener("l2Book\0ETH", Arc::new(move |_| { e.fetch_add(1, Ordering::Relaxed); }));

        // Duplicate outer "data" key falls back to RawEnvelope -> last-key-wins (ETH).
        assert_eq!(
            disp.dispatch_raw_text(r#"{"channel":"l2Book","data":{"coin":"BTC"},"data":{"coin":"ETH"}}"#),
            1
        );
        assert_eq!(btc_hits.load(Ordering::Relaxed), 0);
        assert_eq!(eth_hits.load(Ordering::Relaxed), 1);

        // Extra sibling key after "data" falls back to RawEnvelope -> delivers BTC.
        assert_eq!(
            disp.dispatch_raw_text(r#"{"channel":"l2Book","data":{"coin":"BTC","time":1e3},"extra":1}"#),
            1
        );
        assert_eq!(btc_hits.load(Ordering::Relaxed), 1);

        // Invalid JSON with control byte in channel or body is rejected with 0 deliveries.
        assert_eq!(disp.dispatch_raw_text("{\"channel\":\"l2\nBook\",\"data\":{\"coin\":\"BTC\"}}"), 0);
        assert_eq!(disp.dispatch_raw_text("{\"channel\":\"l2Book\",\"data\":{\"coin\":\"BTC\",\"x\":01}}"), 0);
        assert_eq!(disp.dispatch_raw_text("{\"channel\":\"l2Book\",\"data\":}"), 0);
        assert_eq!(btc_hits.load(Ordering::Relaxed), 1);
    }
}
