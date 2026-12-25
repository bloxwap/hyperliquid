//! Asset symbol / ID / size-decimals converter and tick-size rounding helpers,
//! mirroring `@bloxwap/hyperliquid`'s `SymbolConverter`.

use crate::errors::{HyperliquidError, Result};
use crate::transport::base::{Endpoint, RequestTransport};
use crate::utils::decimal::{
    non_finite_label, strip_trailing_zeros_in_place, to_decimal, DecimalParts,
};
use futures_util::future::join_all;
use parking_lot::{Mutex, RwLock};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::watch;

/// Builder DEX selection strategy for [`SymbolConverter`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DexSelection {
    /// Do not load builder DEX perpetuals.
    #[default]
    None,
    /// Load all builder DEX perpetuals via bulk `allPerpMetas` + `perpDexs`.
    All,
    /// Load only the named builder DEXs via `perpDexs` + per-DEX `meta({ dex })`.
    Named(Vec<String>),
}

/// Options for [`SymbolConverter::round_price`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RoundPriceOptions {
    /// Rounding mode: `false` (default) rounds conservatively (buy down, sell up);
    /// `true` flips both directions (buy up, sell down) for aggressive/taker pricing.
    pub aggressive: bool,
}

/// Order side for [`SymbolConverter::round_price`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

/// Atomic snapshot of all lookup maps published on [`SymbolConverter`].
#[derive(Default)]
struct SymbolSnapshot {
    name_to_asset_id: FxHashMap<String, u64>,
    name_to_sz_decimals: FxHashMap<String, u32>,
    name_to_spot_pair_id: FxHashMap<String, String>,
    spot_pair_id_to_name: FxHashMap<String, String>,
    /// Slugs of outcome markets, which follow the spot (not perp) price rules.
    outcome_names: FxHashSet<String>,
}

/// Cloneable error carrier for deduplicated concurrent `reload()` waiters.
#[derive(Clone)]
enum ClonedError {
    General(String),
    Validation(String),
    Wallet(String),
    Canonicalize(String),
    Format(String),
    ApiRequest {
        message: String,
        response: Value,
    },
    Transport(String),
    HttpRequest {
        message: String,
        status: Option<u16>,
        detail: Option<String>,
        request: Option<Value>,
    },
    HttpRateLimit {
        message: String,
        status: u16,
        retry_after: Option<u64>,
        detail: Option<String>,
        request: Option<Value>,
    },
    WebSocketRequest {
        message: String,
        request: Option<Value>,
    },
    ReconnectingWebSocket {
        code: crate::errors::ReconnectingWebSocketErrorCode,
        message: String,
    },
}

impl ClonedError {
    fn from_err(err: &HyperliquidError) -> Self {
        match err {
            HyperliquidError::General(m) => Self::General(m.clone()),
            HyperliquidError::Validation(m) => Self::Validation(m.clone()),
            HyperliquidError::Wallet(m) => Self::Wallet(m.clone()),
            HyperliquidError::Canonicalize(m) => Self::Canonicalize(m.clone()),
            HyperliquidError::Format(m) => Self::Format(m.clone()),
            HyperliquidError::ApiRequest { message, response } => Self::ApiRequest {
                message: message.clone(),
                response: response.clone(),
            },
            HyperliquidError::Transport(m) => Self::Transport(m.clone()),
            HyperliquidError::HttpRequest {
                message,
                status,
                detail,
                request,
            } => Self::HttpRequest {
                message: message.clone(),
                status: *status,
                detail: detail.clone(),
                request: request.clone(),
            },
            HyperliquidError::HttpRateLimit {
                message,
                status,
                retry_after,
                detail,
                request,
            } => Self::HttpRateLimit {
                message: message.clone(),
                status: *status,
                retry_after: *retry_after,
                detail: detail.clone(),
                request: request.clone(),
            },
            HyperliquidError::WebSocketRequest { message, request } => Self::WebSocketRequest {
                message: message.clone(),
                request: request.clone(),
            },
            HyperliquidError::ReconnectingWebSocket { code, message } => {
                Self::ReconnectingWebSocket {
                    code: *code,
                    message: message.clone(),
                }
            }
            HyperliquidError::Json(e) => Self::General(format!("json error: {e}")),
            HyperliquidError::Io(e) => Self::General(format!("io error: {e}")),
        }
    }

    fn into_err(self) -> HyperliquidError {
        match self {
            Self::General(m) => HyperliquidError::General(m),
            Self::Validation(m) => HyperliquidError::Validation(m),
            Self::Wallet(m) => HyperliquidError::Wallet(m),
            Self::Canonicalize(m) => HyperliquidError::Canonicalize(m),
            Self::Format(m) => HyperliquidError::Format(m),
            Self::ApiRequest { message, response } => {
                HyperliquidError::ApiRequest { message, response }
            }
            Self::Transport(m) => HyperliquidError::Transport(m),
            Self::HttpRequest {
                message,
                status,
                detail,
                request,
            } => HyperliquidError::HttpRequest {
                message,
                status,
                detail,
                request,
            },
            Self::HttpRateLimit {
                message,
                status,
                retry_after,
                detail,
                request,
            } => HyperliquidError::HttpRateLimit {
                message,
                status,
                retry_after,
                detail,
                request,
            },
            Self::WebSocketRequest { message, request } => {
                HyperliquidError::WebSocketRequest { message, request }
            }
            Self::ReconnectingWebSocket { code, message } => {
                HyperliquidError::ReconnectingWebSocket { code, message }
            }
        }
    }
}

type ReloadOutcome = std::result::Result<(), ClonedError>;

struct InflightState {
    next_id: u64,
    current: Option<(u64, watch::Receiver<Option<ReloadOutcome>>)>,
}

/// Ensures the in-flight reload slot is cleared even if the leader future is dropped/cancelled.
struct InflightGuard<'a> {
    inflight: &'a Mutex<InflightState>,
    id: u64,
    cleared: bool,
}

impl<'a> InflightGuard<'a> {
    fn clear_now(&mut self) {
        if !self.cleared {
            let mut state = self.inflight.lock();
            if state.current.as_ref().is_some_and(|(cur_id, _)| *cur_id == self.id) {
                state.current = None;
            }
            self.cleared = true;
        }
    }
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        self.clear_now();
    }
}

/// Utility for converting asset symbols to their Hyperliquid asset IDs, size decimals,
/// spot pair IDs, tick sizes, and side-aware rounded prices.
///
/// Supports main perpetuals, spot pairs, HIP-3 builder DEX perpetuals, and HIP-4 outcome markets.
pub struct SymbolConverter {
    transport: Option<Arc<dyn RequestTransport>>,
    dexs: DexSelection,
    snapshot: RwLock<SymbolSnapshot>,
    inflight: Mutex<InflightState>,
}

impl SymbolConverter {
    /// Creates a new uninitialized `SymbolConverter`. Call [`reload`](Self::reload) to populate
    /// mappings, or use [`create`](Self::create) to construct and load in one step.
    pub fn new(transport: Arc<dyn RequestTransport>, dexs: DexSelection) -> Self {
        Self {
            transport: Some(transport),
            dexs,
            snapshot: RwLock::new(SymbolSnapshot::default()),
            inflight: Mutex::new(InflightState {
                next_id: 0,
                current: None,
            }),
        }
    }

    /// Creates and initializes a `SymbolConverter` by loading metadata from `transport`.
    pub async fn create(transport: Arc<dyn RequestTransport>, dexs: DexSelection) -> Result<Self> {
        let instance = Self::new(transport, dexs);
        instance.reload().await?;
        Ok(instance)
    }

    /// Synchronously constructs a `SymbolConverter` from already-fetched JSON metadata fixtures.
    ///
    /// - `meta`: `meta` response JSON for main perpetuals.
    /// - `spot_meta`: `spotMeta` response JSON for spot markets.
    /// - `outcome_meta`: optional `outcomeMeta` response JSON for HIP-4 outcome markets.
    /// - `builder_metas`: optional `(all_perp_metas, perp_dexs)` pair for HIP-3 builder DEXs
    ///   (also tolerates `(perp_dexs, all_perp_metas)` order).
    pub fn from_raw_metadata(
        meta: &Value,
        spot_meta: &Value,
        outcome_meta: Option<&Value>,
        builder_metas: Option<(&Value, &Value)>,
    ) -> Result<Self> {
        let mut draft = SymbolSnapshot::default();

        let has_explicit_perps = meta
            .get("universe")
            .and_then(Value::as_array)
            .is_some_and(|u| !u.is_empty());

        if let Some((first, second)) = builder_metas {
            let (all_metas, registry) = orient_builder_metas(first, second);
            validate_bulk_metas(all_metas, registry)?;
            if has_explicit_perps {
                process_perps(&mut draft, meta);
            } else if let Some(main_meta) = all_metas.as_array().and_then(|arr| arr.first()) {
                process_perps(&mut draft, main_meta);
            }
            if let (Some(metas_arr), Some(reg_arr)) = (all_metas.as_array(), registry.as_array()) {
                for (index, dex) in reg_arr.iter().enumerate() {
                    if index > 0 && has_non_empty_dex_name(dex) {
                        process_builder_meta(&mut draft, &metas_arr[index], index);
                    }
                }
            }
        } else {
            process_perps(&mut draft, meta);
        }

        process_spot(&mut draft, spot_meta);
        if let Some(outcome_meta) = outcome_meta {
            process_outcome_markets(&mut draft, outcome_meta);
        }

        Ok(Self {
            transport: None,
            dexs: DexSelection::None,
            snapshot: RwLock::new(draft),
            inflight: Mutex::new(InflightState {
                next_id: 0,
                current: None,
            }),
        })
    }

    /// Reload asset mappings from the API.
    ///
    /// Concurrent `reload()` calls are deduplicated into a single in-flight fetch round.
    /// The replacement snapshot is built privately and swapped atomically, so readers never
    /// observe a torn cache and a failed reload preserves the previously published snapshot.
    pub async fn reload(&self) -> Result<()> {
        loop {
            let role = {
                let mut state = self.inflight.lock();
                if let Some((_, ref rx)) = state.current {
                    Err(rx.clone())
                } else {
                    state.next_id = state.next_id.wrapping_add(1);
                    let id = state.next_id;
                    let (tx, rx) = watch::channel(None);
                    state.current = Some((id, rx));
                    Ok((id, tx))
                }
            };

            match role {
                Ok((id, tx)) => {
                    let mut guard = InflightGuard {
                        inflight: &self.inflight,
                        id,
                        cleared: false,
                    };
                    let res = self.reload_inner().await;
                    let outcome: ReloadOutcome = match &res {
                        Ok(()) => Ok(()),
                        Err(e) => Err(ClonedError::from_err(e)),
                    };
                    // Clear the slot before broadcasting so sequential callers after settlement
                    // always start a fresh fetch round.
                    guard.clear_now();
                    let _ = tx.send(Some(outcome));
                    return res;
                }
                Err(mut rx) => match rx.wait_for(|v| v.is_some()).await {
                    Ok(guard) => {
                        let outcome = guard.as_ref().expect("wait_for ensured Some").clone();
                        return outcome.map_err(ClonedError::into_err);
                    }
                    Err(_) => {
                        // Leader was dropped/cancelled before publishing an outcome; retry.
                        continue;
                    }
                },
            }
        }
    }

    async fn reload_inner(&self) -> Result<()> {
        let transport = self.transport.as_ref().ok_or_else(|| {
            HyperliquidError::general("SymbolConverter: cannot reload without a transport")
        })?;

        let bulk = matches!(self.dexs, DexSelection::All);
        let selected_dexs: Option<&[String]> = match &self.dexs {
            DexSelection::Named(list) if !list.is_empty() => Some(list.as_slice()),
            _ => None,
        };
        let need_dexs = bulk || selected_dexs.is_some();

        let perp_payload = if bulk {
            json!({ "type": "allPerpMetas" })
        } else {
            json!({ "type": "meta" })
        };
        let spot_payload = json!({ "type": "spotMeta" });
        let outcome_payload = json!({ "type": "outcomeMeta" });

        let perp_fut = transport.request(Endpoint::Info, &perp_payload, None);
        let spot_fut = transport.request(Endpoint::Info, &spot_payload, None);
        let outcome_fut = transport.request(Endpoint::Info, &outcome_payload, None);

        // Selected DEX requests depend only on `perpDexs`. Start them immediately once `perpDexs`
        // resolves even while spot/outcome/main-perp metadata is still in flight.
        let dex_fut = async {
            if !need_dexs {
                return Ok((None, Vec::new()));
            }
            let registry_payload = json!({ "type": "perpDexs" });
            let registry = transport
                .request(Endpoint::Info, &registry_payload, None)
                .await?;
            let builder_metas = if let Some(selected) = selected_dexs {
                load_builder_dexs(transport.as_ref(), &registry, selected).await
            } else {
                Vec::new()
            };
            Ok((Some(registry), builder_metas))
        };

        let (perp_data, spot_meta_data, outcome_meta_data, (perp_dexs_data, builder_metas)) =
            tokio::try_join!(perp_fut, spot_fut, outcome_fut, dex_fut)?;

        if bulk {
            let registry = perp_dexs_data.as_ref().expect("bulk mode always fetches perpDexs");
            validate_bulk_metas(&perp_data, registry)?;
        }

        let mut draft = SymbolSnapshot::default();

        if bulk {
            let metas_arr = perp_data.as_array().expect("validated bulk array");
            process_perps(&mut draft, &metas_arr[0]);
        } else {
            process_perps(&mut draft, &perp_data);
        }

        process_spot(&mut draft, &spot_meta_data);
        process_outcome_markets(&mut draft, &outcome_meta_data);

        if let Some(ref registry) = perp_dexs_data {
            if bulk {
                let metas_arr = perp_data.as_array().expect("validated bulk array");
                if let Some(reg_arr) = registry.as_array() {
                    for (index, dex) in reg_arr.iter().enumerate() {
                        if index > 0 && has_non_empty_dex_name(dex) {
                            process_builder_meta(&mut draft, &metas_arr[index], index);
                        }
                    }
                }
            } else {
                for (data, index) in builder_metas {
                    process_builder_meta(&mut draft, &data, index);
                }
            }
        }

        // Atomic swap: readers never observe a half-populated snapshot.
        *self.snapshot.write() = draft;
        Ok(())
    }

    // ============================================================
    // Public Lookup API
    // ============================================================

    /// Get asset ID for a symbol:
    /// - Perpetuals: `"BTC"` -> `0`
    /// - Spot: `"HYPE/USDC"` -> `10107`
    /// - Builder DEXs: `"test:ABC"` -> `110000`
    /// - Outcome markets: `"btc-above-61720-yes-jun-08-0600"` -> `100002200`
    #[inline]
    pub fn get_asset_id(&self, name: &str) -> Option<u64> {
        self.snapshot.read().name_to_asset_id.get(name).copied()
    }

    /// Get size decimals (`szDecimals`) for a symbol.
    #[inline]
    pub fn get_sz_decimals(&self, name: &str) -> Option<u32> {
        self.snapshot.read().name_to_sz_decimals.get(name).copied()
    }

    /// Get spot pair ID (e.g. `"@107"` or `"PURR/USDC"`) for a `"BASE/QUOTE"` spot symbol.
    #[inline]
    pub fn get_spot_pair_id(&self, name: &str) -> Option<String> {
        self.snapshot.read().name_to_spot_pair_id.get(name).cloned()
    }

    /// Get `"BASE/QUOTE"` spot symbol for a spot pair ID (e.g. `"@107"` -> `"HYPE/USDC"`).
    #[inline]
    pub fn get_symbol_by_spot_pair_id(&self, pair_id: &str) -> Option<String> {
        self.snapshot
            .read()
            .spot_pair_id_to_name
            .get(pair_id)
            .cloned()
    }

    /// Get the tick size (smallest valid price increment) for a symbol at `price`.
    ///
    /// Returns `Ok(None)` if `name` is unknown (matching `get_sz_decimals`), and
    /// `Err(HyperliquidError::Format)` if `price` is invalid, non-finite, or `<= 0`.
    pub fn get_tick_size(&self, name: &str, price: &str) -> Result<Option<String>> {
        let (sz_decimals, spot_like) = {
            let snap = self.snapshot.read();
            let Some(&sz_decimals) = snap.name_to_sz_decimals.get(name) else {
                return Ok(None);
            };
            let spot_like =
                snap.name_to_spot_pair_id.contains_key(name) || snap.outcome_names.contains(name);
            (sz_decimals, spot_like)
        };

        let d = to_price_decimal(price)?;
        let max_decimals = if spot_like { 8u32 } else { 6u32 }.saturating_sub(sz_decimals);
        let tick_exp = tick_exponent(&d, max_decimals);
        let tick = DecimalParts {
            sign: 1,
            digits: "1".to_owned(),
            exp: tick_exp + 1,
        };
        Ok(Some(tick.try_to_fixed()?))
    }

    /// Convenience wrapper for [`get_tick_size`](Self::get_tick_size) accepting an `f64`.
    pub fn get_tick_size_f64(&self, name: &str, price: f64) -> Result<Option<String>> {
        if !self.snapshot.read().name_to_sz_decimals.contains_key(name) {
            return Ok(None);
        }
        if !price.is_finite() {
            return Err(HyperliquidError::format(format!(
                "Invalid price: {} is not finite",
                non_finite_label(price)
            )));
        }
        let s = if price == 0.0 {
            "0".to_owned()
        } else {
            price.to_string()
        };
        self.get_tick_size(name, &s)
    }

    /// Round `price` to a valid tick for `name`, choosing direction by `side` and `opts.aggressive`.
    ///
    /// - Maker-safe default (`aggressive: false`): buy rounds down, sell rounds up.
    /// - Taker (`aggressive: true`): buy rounds up, sell rounds down.
    ///
    /// Returns `Ok(None)` if `name` is unknown, and `Err(HyperliquidError::Format)` if `price`
    /// is invalid, non-finite, `<= 0`, or rounds down to `0`.
    pub fn round_price(
        &self,
        name: &str,
        side: Side,
        price: &str,
        opts: RoundPriceOptions,
    ) -> Result<Option<String>> {
        let (sz_decimals, spot_like) = {
            let snap = self.snapshot.read();
            let Some(&sz_decimals) = snap.name_to_sz_decimals.get(name) else {
                return Ok(None);
            };
            let spot_like =
                snap.name_to_spot_pair_id.contains_key(name) || snap.outcome_names.contains(name);
            (sz_decimals, spot_like)
        };

        let d = to_price_decimal(price)?;
        let max_decimals = if spot_like { 8u32 } else { 6u32 }.saturating_sub(sz_decimals);
        let tick_exp = tick_exponent(&d, max_decimals);

        let round_up = match side {
            Side::Buy => opts.aggressive,
            Side::Sell => !opts.aggressive,
        };
        let result = round_to_tick(d, tick_exp, round_up);
        if result.digits.is_empty() {
            return Err(HyperliquidError::format(
                "Price is too small and was rounded to 0",
            ));
        }

        Ok(Some(result.try_to_fixed()?))
    }

    /// Convenience wrapper for [`round_price`](Self::round_price) accepting an `f64`.
    pub fn round_price_f64(
        &self,
        name: &str,
        side: Side,
        price: f64,
        opts: RoundPriceOptions,
    ) -> Result<Option<String>> {
        if !self.snapshot.read().name_to_sz_decimals.contains_key(name) {
            return Ok(None);
        }
        if !price.is_finite() {
            return Err(HyperliquidError::format(format!(
                "Invalid price: {} is not finite",
                non_finite_label(price)
            )));
        }
        let s = if price == 0.0 {
            "0".to_owned()
        } else {
            price.to_string()
        };
        self.round_price(name, side, &s, opts)
    }
}

// ============================================================
// Metadata Processing Helpers
// ============================================================

fn orient_builder_metas<'a>(first: &'a Value, second: &'a Value) -> (&'a Value, &'a Value) {
    let first_looks_like_registry = first
        .as_array()
        .and_then(|a| a.first())
        .is_some_and(Value::is_null);
    let second_looks_like_metas = second
        .as_array()
        .and_then(|a| a.first())
        .and_then(|v| v.get("universe"))
        .is_some();
    if first_looks_like_registry && second_looks_like_metas {
        (second, first)
    } else {
        (first, second)
    }
}

#[inline]
fn has_non_empty_dex_name(dex: &Value) -> bool {
    dex.get("name")
        .and_then(Value::as_str)
        .is_some_and(|n| !n.is_empty())
}

fn process_perps(draft: &mut SymbolSnapshot, perp_meta: &Value) {
    let Some(universe) = perp_meta.get("universe").and_then(Value::as_array) else {
        return;
    };
    for (index, asset) in universe.iter().enumerate() {
        let (Some(name), Some(sz_decimals)) = (
            asset.get("name").and_then(Value::as_str),
            asset.get("szDecimals").and_then(Value::as_u64),
        ) else {
            continue;
        };
        let Ok(sz_decimals) = u32::try_from(sz_decimals) else {
            continue;
        };
        draft.name_to_asset_id.insert(name.to_owned(), index as u64);
        draft.name_to_sz_decimals.insert(name.to_owned(), sz_decimals);
    }
}

fn process_spot(draft: &mut SymbolSnapshot, spot_meta: &Value) {
    let mut token_map: FxHashMap<u64, (&str, u32)> = FxHashMap::default();
    if let Some(tokens) = spot_meta.get("tokens").and_then(Value::as_array) {
        for token in tokens {
            let (Some(idx), Some(name), Some(sz_decimals)) = (
                token.get("index").and_then(Value::as_u64),
                token.get("name").and_then(Value::as_str),
                token.get("szDecimals").and_then(Value::as_u64),
            ) else {
                continue;
            };
            let Ok(sz_decimals) = u32::try_from(sz_decimals) else {
                continue;
            };
            token_map.insert(idx, (name, sz_decimals));
        }
    }

    let Some(universe) = spot_meta.get("universe").and_then(Value::as_array) else {
        return;
    };
    for market in universe {
        let (Some(tokens_arr), Some(market_index), Some(market_name)) = (
            market.get("tokens").and_then(Value::as_array),
            market.get("index").and_then(Value::as_u64),
            market.get("name").and_then(Value::as_str),
        ) else {
            continue;
        };
        if tokens_arr.len() < 2 {
            continue;
        }
        let (Some(base_idx), Some(quote_idx)) = (tokens_arr[0].as_u64(), tokens_arr[1].as_u64())
        else {
            continue;
        };
        let (Some(&(base_name, base_sz_decimals)), Some(&(quote_name, _))) =
            (token_map.get(&base_idx), token_map.get(&quote_idx))
        else {
            continue;
        };

        let Some(asset_id) = 10_000u64.checked_add(market_index) else {
            continue;
        };
        let base_quote_key = format!("{base_name}/{quote_name}");
        draft
            .name_to_asset_id
            .insert(base_quote_key.clone(), asset_id);
        draft
            .name_to_sz_decimals
            .insert(base_quote_key.clone(), base_sz_decimals);
        draft
            .name_to_spot_pair_id
            .insert(base_quote_key.clone(), market_name.to_owned());
        draft
            .spot_pair_id_to_name
            .insert(market_name.to_owned(), base_quote_key);
    }
}

async fn load_builder_dexs(
    transport: &dyn RequestTransport,
    perp_dexs_data: &Value,
    selected_dexs: &[String],
) -> Vec<(Value, usize)> {
    let Some(reg_arr) = perp_dexs_data.as_array() else {
        return Vec::new();
    };

    let dexs_to_process: Vec<(&str, usize)> = reg_arr
        .iter()
        .enumerate()
        .filter_map(|(index, dex)| {
            if index == 0 {
                return None;
            }
            let name = dex.get("name").and_then(Value::as_str)?;
            if name.is_empty() || !selected_dexs.iter().any(|s| s == name) {
                return None;
            }
            Some((name, index))
        })
        .collect();

    if dexs_to_process.is_empty() {
        return Vec::new();
    }

    let futs = dexs_to_process.iter().map(|&(dex_name, index)| async move {
        let payload = json!({ "type": "meta", "dex": dex_name });
        transport
            .request(Endpoint::Info, &payload, None)
            .await
            .ok()
            .map(|data| (data, index))
    });

    join_all(futs).await.into_iter().flatten().collect()
}

fn process_builder_meta(draft: &mut SymbolSnapshot, data: &Value, dex_index: usize) {
    let Some(offset) = (dex_index as u64)
        .checked_mul(10_000)
        .and_then(|v| 100_000u64.checked_add(v))
    else {
        return;
    };
    let Some(universe) = data.get("universe").and_then(Value::as_array) else {
        return;
    };
    for (index, asset) in universe.iter().enumerate() {
        let (Some(name), Some(sz_decimals)) = (
            asset.get("name").and_then(Value::as_str),
            asset.get("szDecimals").and_then(Value::as_u64),
        ) else {
            continue;
        };
        let Some(asset_id) = offset.checked_add(index as u64) else {
            continue;
        };
        let Ok(sz_decimals) = u32::try_from(sz_decimals) else {
            continue;
        };
        draft.name_to_asset_id.insert(name.to_owned(), asset_id);
        draft.name_to_sz_decimals.insert(name.to_owned(), sz_decimals);
    }
}

/// Reject mismatched `allPerpMetas` / `perpDexs` arrays instead of publishing wrong asset IDs.
fn validate_bulk_metas(metas: &Value, registry: &Value) -> Result<()> {
    let (Some(metas_arr), Some(reg_arr)) = (metas.as_array(), registry.as_array()) else {
        return Err(HyperliquidError::general(
            "SymbolConverter: allPerpMetas must align with perpDexs by index; retry with fresh metadata.",
        ));
    };
    if reg_arr.is_empty() || metas_arr.len() != reg_arr.len() {
        return Err(HyperliquidError::general(
            "SymbolConverter: allPerpMetas must align with perpDexs by index; retry with fresh metadata.",
        ));
    }

    for (index, (data, dex)) in metas_arr.iter().zip(reg_arr.iter()).enumerate() {
        let Some(universe) = data.get("universe").and_then(Value::as_array) else {
            return Err(HyperliquidError::general(format!(
                "SymbolConverter: perpetual metadata does not match DEX index {index}; retry with fresh metadata."
            )));
        };

        let dex_name: Option<&str> = if dex.is_null() {
            None
        } else {
            dex.get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())
        };

        let invalid = universe.iter().any(|asset| {
            let Some(asset_name) = asset.get("name").and_then(Value::as_str) else {
                return true;
            };
            if index == 0 {
                return asset_name.contains(':');
            }
            if let Some(prefix) = dex_name {
                return !(asset_name.starts_with(prefix)
                    && asset_name.as_bytes().get(prefix.len()) == Some(&b':'));
            }
            false
        });

        if invalid {
            return Err(HyperliquidError::general(format!(
                "SymbolConverter: perpetual metadata does not match DEX index {index}; retry with fresh metadata."
            )));
        }
    }

    Ok(())
}

// ============================================================
// Outcome Markets (HIP-4)
// ============================================================

struct QuestionInfo<'a> {
    name: &'a str,
    description: &'a str,
    named_outcomes: Vec<u64>,
}

fn process_outcome_markets(draft: &mut SymbolSnapshot, outcome_meta: &Value) {
    let questions_arr = outcome_meta
        .get("questions")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let mut questions: Vec<QuestionInfo<'_>> = Vec::with_capacity(questions_arr.len());
    let mut fallback_outcomes: FxHashSet<u64> = FxHashSet::default();

    for q in questions_arr {
        if let Some(fb) = q.get("fallbackOutcome").and_then(Value::as_u64) {
            fallback_outcomes.insert(fb);
        }
        let name = q.get("name").and_then(Value::as_str).unwrap_or("");
        let description = q.get("description").and_then(Value::as_str).unwrap_or("");
        let named_outcomes: Vec<u64> = q
            .get("namedOutcomes")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
            .unwrap_or_default();
        questions.push(QuestionInfo {
            name,
            description,
            named_outcomes,
        });
    }

    let mut question_by_outcome: FxHashMap<u64, usize> = FxHashMap::default();
    for (q_idx, q) in questions.iter().enumerate() {
        for &outcome_id in &q.named_outcomes {
            question_by_outcome.insert(outcome_id, q_idx);
        }
    }

    let Some(outcomes) = outcome_meta.get("outcomes").and_then(Value::as_array) else {
        return;
    };

    for outcome in outcomes {
        let Some(outcome_id) = outcome.get("outcome").and_then(Value::as_u64) else {
            continue;
        };
        if fallback_outcomes.contains(&outcome_id) {
            continue;
        }
        let outcome_name = outcome.get("name").and_then(Value::as_str).unwrap_or("");
        let outcome_desc = outcome
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(side_specs) = outcome.get("sideSpecs").and_then(Value::as_array) else {
            continue;
        };

        let question = question_by_outcome.get(&outcome_id).map(|&i| &questions[i]);

        for (side_idx, side_spec) in side_specs.iter().enumerate() {
            let Some(side_name) = side_spec.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(slug) = outcome_slug(outcome_id, outcome_name, outcome_desc, side_name, question)
            else {
                continue;
            };
            if slug.is_empty() {
                continue;
            }
            let Some(asset_id) = outcome_id
                .checked_mul(10)
                .and_then(|v| 100_000_000u64.checked_add(v))
                .and_then(|v| v.checked_add(side_idx as u64))
            else {
                continue;
            };
            draft.name_to_asset_id.insert(slug.clone(), asset_id);
            draft.name_to_sz_decimals.insert(slug.clone(), 0);
            draft.outcome_names.insert(slug);
        }
    }
}

fn outcome_slug(
    outcome_id: u64,
    outcome_name: &str,
    outcome_desc: &str,
    side: &str,
    question: Option<&QuestionInfo<'_>>,
) -> Option<String> {
    if outcome_desc.contains("class:priceBinary") {
        return recurring_price_slug(outcome_desc, side, 0);
    }
    if let Some(q) = question {
        if q.description.contains("class:priceBucket") {
            let bucket_idx = q
                .named_outcomes
                .iter()
                .position(|&id| id == outcome_id)
                .unwrap_or(usize::MAX);
            return recurring_price_slug(q.description, side, bucket_idx);
        }
        return Some(format!(
            "{}-{}-{}",
            slugify(q.name),
            slugify(outcome_name),
            slugify(side)
        ));
    }
    Some(format!("{}-{}", slugify(outcome_name), slugify(side)))
}

fn recurring_price_slug(spec: &str, side: &str, bucket_index: usize) -> Option<String> {
    let mut fields: FxHashMap<&str, &str> = FxHashMap::default();
    for part in spec.split('|') {
        let (key, val) = part.split_once(':').unwrap_or((part, ""));
        fields.insert(key, val);
    }

    let asset_class = fields.get("class").copied().filter(|s| !s.is_empty())?;
    let underlying = fields.get("underlying").copied().filter(|s| !s.is_empty())?;
    let expiry = fields.get("expiry").copied().filter(|s| !s.is_empty())?;

    // Expiry "YYYYMMDD-HHMM" becomes the slug date "mon-dd-HHMM".
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let month_str = expiry.get(4..6)?;
    let month_idx: usize = month_str.parse::<usize>().ok()?.checked_sub(1)?;
    let month = *MONTHS.get(month_idx)?;
    let day = expiry.get(6..8)?;
    let hhmm = expiry.get(9..13)?;
    let date = format!("{month}-{day}-{hhmm}");

    if asset_class == "priceBinary" {
        let target_price = fields
            .get("targetPrice")
            .copied()
            .filter(|s| !s.is_empty())?;
        return Some(format!("{underlying}-above-{target_price}-{side}-{date}").to_lowercase());
    }

    if asset_class == "priceBucket" {
        let thresholds = fields.get("priceThresholds").copied()?;
        let prices: Vec<&str> = thresholds.split(',').collect();
        if prices.len() != 2 {
            return None;
        }
        let range = match bucket_index {
            0 => format!("below-{}", prices[0]),
            1 => format!("{}-to-{}", prices[0], prices[1]),
            _ => format!("above-{}", prices[1]),
        };
        return Some(format!("{underlying}-price-range-{date}-{range}-{side}").to_lowercase());
    }

    None
}

/// Converts a market or side name to a URL slug, matching JS:
/// `name.toLowerCase().replace(/[^a-z0-9\s-]/g, "").replace(/[\s-]+/g, "-").replace(/^-+|-+$/g, "")`.
fn slugify(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut pending_dash = false;
    for ch in name.to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(ch);
        } else if ch == '-' || ch.is_whitespace() {
            pending_dash = true;
        }
        // All other characters are stripped without inserting a separator.
    }
    out
}

// ============================================================
// Tick Arithmetic Helpers
// ============================================================

fn to_price_decimal(value: &str) -> Result<DecimalParts> {
    let parts = to_decimal(value, "price")?;
    if parts.sign < 0 || parts.digits.is_empty() {
        return Err(HyperliquidError::format(format!(
            "Invalid price: {value} must be greater than 0"
        )));
    }
    Ok(parts)
}

#[inline]
fn tick_exponent(d: &DecimalParts, max_decimals: u32) -> i64 {
    (d.exp - 5).max(-(max_decimals as i64)).min(0)
}

fn round_to_tick(d: DecimalParts, tick_exp: i64, round_up: bool) -> DecimalParts {
    let keep = d.exp.saturating_sub(tick_exp);

    // Already an exact multiple of the tick: rounding is the identity.
    if keep >= d.digits.len() as i64 {
        return d;
    }

    // Every significant digit is finer than the tick: down collapses to zero, up lands on one tick.
    if keep <= 0 {
        return if round_up {
            DecimalParts {
                sign: d.sign,
                digits: "1".to_owned(),
                exp: tick_exp + 1,
            }
        } else {
            DecimalParts {
                sign: d.sign,
                digits: String::new(),
                exp: 0,
            }
        };
    }

    let keep = keep as usize;
    if !round_up {
        let mut digits = d.digits[..keep].to_owned();
        strip_trailing_zeros_in_place(&mut digits);
        return DecimalParts {
            sign: d.sign,
            digits,
            exp: d.exp,
        };
    }

    // Increment d.digits[..keep] by 1; trailing '9's become '0's and strip cleanly.
    let bytes = &d.digits.as_bytes()[..keep];
    let mut idx = keep;
    while idx > 0 && bytes[idx - 1] == b'9' {
        idx -= 1;
    }
    if idx == 0 {
        DecimalParts {
            sign: d.sign,
            digits: "1".to_owned(),
            exp: d.exp + 1,
        }
    } else {
        let mut digits = String::with_capacity(idx);
        digits.push_str(&d.digits[..idx - 1]);
        let target = bytes[idx - 1];
        debug_assert!((b'0'..=b'8').contains(&target));
        digits.push((target + 1) as char);
        DecimalParts {
            sign: d.sign,
            digits,
            exp: d.exp,
        }
    }
}
