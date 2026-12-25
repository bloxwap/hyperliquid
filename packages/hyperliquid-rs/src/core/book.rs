//! Exact 8-decimal fixed-point order book representation, validation, incremental L2 diffs,
//! and speculative level projections.
//!
//! Mirrors `packages/hyperliquid/src/core/book.ts` 1:1.

use crate::api::info::{L2BookResponse, L2Level as InfoL2Level};
use crate::api::subscription::{L2Diff, L2Level as SubL2Level, L2Snapshot};
use crate::errors::{HyperliquidError, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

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

/// Parse an unsigned decimal string matching `/^\d{1,32}(\.\d{1,8})?$/` into exact
/// 8-decimal fixed-point `u128` units (`value * 100_000_000`).
pub fn units(value: &str) -> Result<u128> {
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return Err(HyperliquidError::validation("Invalid book decimal"));
    }

    let mut dot_pos: Option<usize> = None;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'.' {
            if dot_pos.is_some() {
                return Err(HyperliquidError::validation("Invalid book decimal"));
            }
            dot_pos = Some(i);
        } else if !b.is_ascii_digit() {
            return Err(HyperliquidError::validation("Invalid book decimal"));
        }
    }

    let (whole, frac) = match dot_pos {
        Some(pos) => (&value[..pos], &value[pos + 1..]),
        None => (value, ""),
    };

    if whole.is_empty() || whole.len() > 32 {
        return Err(HyperliquidError::validation("Invalid book decimal"));
    }
    if dot_pos.is_some() && (frac.is_empty() || frac.len() > 8) {
        return Err(HyperliquidError::validation("Invalid book decimal"));
    }

    let mut acc: u128 = 0;
    for &b in whole.as_bytes() {
        let d = (b - b'0') as u128;
        acc = acc
            .checked_mul(10)
            .and_then(|v| v.checked_add(d))
            .ok_or_else(|| HyperliquidError::validation("Invalid book decimal"))?;
    }

    for &b in frac.as_bytes() {
        let d = (b - b'0') as u128;
        acc = acc
            .checked_mul(10)
            .and_then(|v| v.checked_add(d))
            .ok_or_else(|| HyperliquidError::validation("Invalid book decimal"))?;
    }

    let pad = 8 - frac.len();
    for _ in 0..pad {
        acc = acc
            .checked_mul(10)
            .ok_or_else(|| HyperliquidError::validation("Invalid book decimal"))?;
    }

    Ok(acc)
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

    let build_side = |index: usize| -> Result<Vec<CoreLevel>> {
        let old = &book.levels[index];
        let mut removed = HashSet::with_capacity(diff.r[index].len());
        for &i in &diff.r[index] {
            if i >= old.len() {
                return Err(HyperliquidError::validation("Missing previous level"));
            }
            removed.insert(i);
        }

        let mut levels: HashMap<u128, CoreLevel> =
            HashMap::with_capacity(old.len() + diff.l[index].len());
        for (i, level) in old.iter().enumerate() {
            if !removed.contains(&i) {
                levels.insert(units(&level.px)?, level.clone());
            }
        }
        for upd in &diff.l[index] {
            levels.insert(
                units(&upd.p)?,
                CoreLevel {
                    px: upd.p.clone(),
                    sz: upd.s.clone(),
                    n: None,
                },
            );
        }

        let mut sorted: Vec<(u128, CoreLevel)> = levels.into_iter().collect();
        if index == 1 {
            sorted.sort_by_key(|(px, _)| *px);
        } else {
            sorted.sort_by(|(a, _), (b, _)| b.cmp(a));
        }
        Ok(sorted.into_iter().map(|(_, level)| level).collect())
    };

    let bids = build_side(0)?;
    let asks = build_side(1)?;
    snapshot(CoreBook {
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
