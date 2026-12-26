//! Exact 8-decimal fixed-point order book representation, validation, incremental L2 diffs,
//! and speculative level projections.
//!
//! Mirrors `packages/hyperliquid/src/core/book.ts` 1:1.

use crate::api::info::{L2BookResponse, L2Level as InfoL2Level};
use crate::api::subscription::{L2Diff, L2Level as SubL2Level, L2Snapshot};
use crate::errors::{HyperliquidError, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Fixed-point scale factor (`10^8` — HyperCore prices and sizes have at most 8 fractional digits).
pub const SCALE: u128 = 100_000_000;

/// Maximum integer timestamp representable losslessly in IEEE-754 `f64` (`2^53 - 1`, matching JS `Number.MAX_SAFE_INTEGER`).
pub(crate) const MAX_SAFE_INT: u64 = (1u64 << 53) - 1;

/// Single price level in a [`CoreBook`].
///
/// Incremental updates omit counts (`n: None`). Never inherit an old count for a changed level.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreLevel {
    pub px: String,
    pub sz: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n: Option<u32>,
}

impl CoreLevel {
    /// Construct a new price level.
    pub fn new(px: impl Into<String>, sz: impl Into<String>, n: Option<u32>) -> Self {
        Self {
            px: px.into(),
            sz: sz.into(),
            n,
        }
    }
}

impl TryFrom<SubL2Level> for CoreLevel {
    type Error = HyperliquidError;

    fn try_from(level: SubL2Level) -> Result<Self> {
        let n = u32::try_from(level.n)
            .map_err(|_| HyperliquidError::validation("Invalid order count"))?;
        Ok(Self {
            px: level.px,
            sz: level.sz,
            n: Some(n),
        })
    }
}

impl TryFrom<InfoL2Level> for CoreLevel {
    type Error = HyperliquidError;

    fn try_from(level: InfoL2Level) -> Result<Self> {
        let n = u32::try_from(level.n)
            .map_err(|_| HyperliquidError::validation("Invalid order count"))?;
        Ok(Self {
            px: level.px,
            sz: level.sz,
            n: Some(n),
        })
    }
}

/// Validated L2 order book snapshot (up to 20 levels per side).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreBook {
    pub coin: String,
    pub time: u64,
    /// `[bids, asks]`: bids strictly descending by price, asks strictly ascending by price.
    pub levels: [Vec<CoreLevel>; 2],
}

impl TryFrom<L2Snapshot> for CoreBook {
    type Error = HyperliquidError;

    fn try_from(snap: L2Snapshot) -> Result<Self> {
        let [raw_bids, raw_asks] = snap.levels;
        let bids = raw_bids
            .into_iter()
            .map(CoreLevel::try_from)
            .collect::<Result<Vec<_>>>()?;
        let asks = raw_asks
            .into_iter()
            .map(CoreLevel::try_from)
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            coin: snap.coin,
            time: snap.time,
            levels: [bids, asks],
        })
    }
}

impl TryFrom<L2BookResponse> for CoreBook {
    type Error = HyperliquidError;

    fn try_from(resp: L2BookResponse) -> Result<Self> {
        let [raw_bids, raw_asks] = resp.levels;
        let bids = raw_bids
            .into_iter()
            .map(CoreLevel::try_from)
            .collect::<Result<Vec<_>>>()?;
        let asks = raw_asks
            .into_iter()
            .map(CoreLevel::try_from)
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            coin: resp.coin,
            time: resp.time,
            levels: [bids, asks],
        })
    }
}

/// Pending mempool/speculative size change at a single price level.
///
/// Positive `size_delta` adds size; negative (prefixed with `"-"`) removes size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingLevel {
    pub coin: String,
    /// `"A"` (ask) or `"B"` (bid).
    pub side: String,
    pub px: String,
    pub size_delta: String,
}

const POW10: [u128; 9] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
];

/// Parse an unsigned decimal string matching `/^\d{1,32}(\.\d{1,8})?$/` into exact
/// 8-decimal fixed-point `u128` units (`value * 100_000_000`).
pub fn units(value: &str) -> Result<u128> {
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return Err(HyperliquidError::validation("Invalid book decimal"));
    }

    let mut acc: u128 = 0;
    let mut whole_len = 0usize;
    let mut frac_len = 0usize;
    let mut seen_dot = false;

    for &b in bytes {
        if b == b'.' {
            if seen_dot || whole_len == 0 {
                return Err(HyperliquidError::validation("Invalid book decimal"));
            }
            seen_dot = true;
        } else if b.is_ascii_digit() {
            if seen_dot {
                frac_len += 1;
                if frac_len > 8 {
                    return Err(HyperliquidError::validation("Invalid book decimal"));
                }
            } else {
                whole_len += 1;
                if whole_len > 32 {
                    return Err(HyperliquidError::validation("Invalid book decimal"));
                }
            }
            let d = (b - b'0') as u128;
            acc = acc
                .checked_mul(10)
                .and_then(|v| v.checked_add(d))
                .ok_or_else(|| HyperliquidError::validation("Invalid book decimal"))?;
        } else {
            return Err(HyperliquidError::validation("Invalid book decimal"));
        }
    }

    if whole_len == 0 || (seen_dot && frac_len == 0) {
        return Err(HyperliquidError::validation("Invalid book decimal"));
    }

    acc.checked_mul(POW10[8 - frac_len])
        .ok_or_else(|| HyperliquidError::validation("Invalid book decimal"))
}

/// Format exact 8-decimal fixed-point `u128` units into a canonical decimal string
/// with no trailing fractional zeros (and no trailing decimal point).
pub fn format_units(x: u128) -> String {
    let whole = x / SCALE;
    let frac = x % SCALE;
    if frac == 0 {
        return whole.to_string();
    }
    let frac_str = format!("{frac:08}");
    let trimmed = frac_str.trim_end_matches('0');
    format!("{whole}.{trimmed}")
}

/// Validate all [`CoreBook`] invariants:
/// - `time <= MAX_SAFE_INT`
/// - `<= 20` levels per side
/// - positive prices and sizes
/// - optional order count `n >= 1`
/// - bids strictly descending, asks strictly ascending
/// - non-crossed (`bid[0].px < ask[0].px`)
pub fn snapshot(book: CoreBook) -> Result<CoreBook> {
    if book.time > MAX_SAFE_INT {
        return Err(HyperliquidError::validation("Invalid book"));
    }

    for side in 0..2 {
        let levels = &book.levels[side];
        if levels.len() > 20 {
            return Err(HyperliquidError::validation("Unexpected depth"));
        }
        let mut previous: Option<u128> = None;
        for level in levels {
            if let Some(n) = level.n {
                if n < 1 {
                    return Err(HyperliquidError::validation("Invalid order count"));
                }
            }
            let px = units(&level.px)?;
            let sz = units(&level.sz)?;
            if px == 0 || sz == 0 {
                return Err(HyperliquidError::validation("Invalid book order"));
            }
            if let Some(prev) = previous {
                let bad = if side == 1 { px <= prev } else { px >= prev };
                if bad {
                    return Err(HyperliquidError::validation("Invalid book order"));
                }
            }
            previous = Some(px);
        }
    }

    let [bids, asks] = &book.levels;
    if !bids.is_empty() && !asks.is_empty() && units(&bids[0].px)? >= units(&asks[0].px)? {
        return Err(HyperliquidError::validation("Crossed book"));
    }

    Ok(book)
}

/// Apply an incremental [`L2Diff`] onto a confirmed [`CoreBook`], returning a newly validated
/// [`CoreBook`] without mutating the input.
pub fn apply_l2_diff(book: &CoreBook, diff: &L2Diff) -> Result<CoreBook> {
    if diff.c != book.coin || diff.t <= book.time {
        return Err(HyperliquidError::validation("Invalid book diff"));
    }

    let build_side = |index: usize| -> Result<Vec<(u128, CoreLevel)>> {
        let old = &book.levels[index];
        let mut removed_mask: u64 = 0;
        let mut removed_vec: Vec<bool> = Vec::new();
        let use_mask = old.len() <= 64;
        if !use_mask && !diff.r[index].is_empty() {
            removed_vec.resize(old.len(), false);
        }
        let mut removed_count = 0usize;
        for &i in &diff.r[index] {
            if i >= old.len() {
                return Err(HyperliquidError::validation("Missing previous level"));
            }
            if use_mask {
                let bit = 1u64 << i;
                if (removed_mask & bit) == 0 {
                    removed_mask |= bit;
                    removed_count += 1;
                }
            } else if !removed_vec[i] {
                removed_vec[i] = true;
                removed_count += 1;
            }
        }

        let mut entries: Vec<(u128, CoreLevel)> =
            Vec::with_capacity(old.len() - removed_count + diff.l[index].len());
        let mut prev_old_px: Option<u128> = None;
        let mut old_strictly_ordered = true;
        for (i, level) in old.iter().enumerate() {
            let is_removed = if use_mask {
                (removed_mask & (1u64 << i)) != 0
            } else {
                !removed_vec.is_empty() && removed_vec[i]
            };
            if is_removed {
                continue;
            }
            let px = units(&level.px)?;
            if let Some(prev) = prev_old_px {
                if (index == 1 && px <= prev) || (index == 0 && px >= prev) {
                    old_strictly_ordered = false;
                }
            }
            prev_old_px = Some(px);
            if old_strictly_ordered {
                entries.push((px, level.clone()));
            } else if let Some(slot) = entries.iter_mut().find(|(p, _)| *p == px) {
                slot.1 = level.clone();
            } else {
                entries.push((px, level.clone()));
            }
        }

        for upd in &diff.l[index] {
            let px = units(&upd.p)?;
            let new_level = CoreLevel {
                px: upd.p.clone(),
                sz: upd.s.clone(),
                n: None,
            };
            if let Some(slot) = entries.iter_mut().find(|(p, _)| *p == px) {
                slot.1 = new_level;
            } else {
                entries.push((px, new_level));
            }
        }

        if index == 1 {
            entries.sort_unstable_by_key(|(px, _)| *px);
        } else {
            entries.sort_unstable_by(|(a, _), (b, _)| b.cmp(a));
        }
        Ok(entries)
    };

    let bids_entries = build_side(0)?;
    let asks_entries = build_side(1)?;

    // Validate all `snapshot()` invariants directly with the already-parsed `u128` prices.
    if diff.t > MAX_SAFE_INT {
        return Err(HyperliquidError::validation("Invalid book"));
    }

    let validate_side = |side: usize, entries: Vec<(u128, CoreLevel)>| -> Result<(Option<u128>, Vec<CoreLevel>)> {
        if entries.len() > 20 {
            return Err(HyperliquidError::validation("Unexpected depth"));
        }
        let mut previous: Option<u128> = None;
        let top_px = entries.first().map(|(px, _)| *px);
        let mut levels = Vec::with_capacity(entries.len());
        for (px, level) in entries {
            if let Some(n) = level.n {
                if n < 1 {
                    return Err(HyperliquidError::validation("Invalid order count"));
                }
            }
            let sz = units(&level.sz)?;
            if px == 0 || sz == 0 {
                return Err(HyperliquidError::validation("Invalid book order"));
            }
            if let Some(prev) = previous {
                let bad = if side == 1 { px <= prev } else { px >= prev };
                if bad {
                    return Err(HyperliquidError::validation("Invalid book order"));
                }
            }
            previous = Some(px);
            levels.push(level);
        }
        Ok((top_px, levels))
    };

    let (best_bid, bids) = validate_side(0, bids_entries)?;
    let (best_ask, asks) = validate_side(1, asks_entries)?;

    if let (Some(bid), Some(ask)) = (best_bid, best_ask) {
        if bid >= ask {
            return Err(HyperliquidError::validation("Crossed book"));
        }
    }

    Ok(CoreBook {
        coin: book.coin.clone(),
        time: diff.t,
        levels: [bids, asks],
    })
}

/// Project pending size deltas onto a confirmed [`CoreBook`].
///
/// Rejects negative resulting sizes with `"Insufficient visible size"`, deletes zero-sized
/// levels, formats modified sizes canonically without `n`, truncates each side to the top 20
/// levels, and validates non-crossed invariants via [`snapshot`].
pub fn project(book: &CoreBook, changes: &[PendingLevel]) -> Result<CoreBook> {
    for delta in changes {
        if delta.coin != book.coin {
            return Err(HyperliquidError::validation("Mismatched pending level coin"));
        }
        if delta.side != "A" && delta.side != "B" {
            return Err(HyperliquidError::validation("Invalid pending level side"));
        }
    }

    let build_side = |index: usize| -> Result<Vec<CoreLevel>> {
        let mut levels: HashMap<u128, CoreLevel> =
            HashMap::with_capacity(book.levels[index].len() + changes.len());
        for level in &book.levels[index] {
            levels.insert(units(&level.px)?, level.clone());
        }

        for delta in changes {
            let side_idx = if delta.side == "A" { 1 } else { 0 };
            if side_idx != index {
                continue;
            }
            let px = units(&delta.px)?;
            let prev_units: i128 = match levels.get(&px) {
                Some(prev) => i128::try_from(units(&prev.sz)?)
                    .map_err(|_| HyperliquidError::validation("Invalid book decimal"))?,
                None => 0,
            };
            let delta_units: i128 = if let Some(rest) = delta.size_delta.strip_prefix('-') {
                let mag = i128::try_from(units(rest)?)
                    .map_err(|_| HyperliquidError::validation("Invalid book decimal"))?;
                -mag
            } else {
                i128::try_from(units(&delta.size_delta)?)
                    .map_err(|_| HyperliquidError::validation("Invalid book decimal"))?
            };
            let sz = prev_units
                .checked_add(delta_units)
                .ok_or_else(|| HyperliquidError::validation("Invalid book decimal"))?;
            if sz < 0 {
                return Err(HyperliquidError::validation("Insufficient visible size"));
            }
            if sz == 0 {
                levels.remove(&px);
            } else {
                levels.insert(
                    px,
                    CoreLevel {
                        px: delta.px.clone(),
                        sz: format_units(sz as u128),
                        n: None,
                    },
                );
            }
        }

        let mut sorted: Vec<(u128, CoreLevel)> = levels.into_iter().collect();
        if index == 1 {
            sorted.sort_by_key(|(px, _)| *px);
        } else {
            sorted.sort_by(|(a, _), (b, _)| b.cmp(a));
        }
        sorted.truncate(20);
        Ok(sorted.into_iter().map(|(_, level)| level).collect())
    };

    let bids = build_side(0)?;
    let asks = build_side(1)?;
    snapshot(CoreBook {
        coin: book.coin.clone(),
        time: book.time,
        levels: [bids, asks],
    })
}
