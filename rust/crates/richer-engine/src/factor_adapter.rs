//! Unique FA `FactorMap` → strategy `FactorResults` adapter
//! (abstract-engine-mechanisms.md §10.1 / §15.1, point-type-routing §7.4).
//!
//! Every buy fire frame, FP-retry frame and premise confirm/scan frame converts
//! exactly once; 29 point-type classification, snapshot, unified gate layer,
//! FP/AF/cheat/BP and `trendFactors` all share the same `FactorResults`.
//!
//! Mapping semantics:
//! - `Number(f64)` → `JsValue::Number` (NaN / ±Inf preserved, `-0` preserved)
//! - `Str` / `StrOwned` → `JsValue::String`
//! - `Bool` → `JsValue::Bool`
//! - `Null` → `JsValue::Null`
//! - `Undefined` → `JsValue::Undefined`
//! - missing keys are NOT inserted
//! - key order = `FactorMap` insertion order (`FactorObject::from_entries`)
//!
//! No `FactorMap` / JSON reconstruction inside consumers; zero DB/clock.

use std::borrow::Cow;

use richer_fa::types::{FactorMap, FactorValue};
use richer_strategy::{FactorObject, FactorResults, JsValue};

/// Stable adapter entrypoint: convert a FA `FactorMap` into the strategy
/// `FactorResults` object (insertion order preserved, no key reordering).
pub fn adapter_for_frame(map: &FactorMap) -> FactorResults {
    adapter_for_frame_with_token_type(map, None)
}

/// Same as `adapter_for_frame`, with an optional synthetic `tokenType` entry
/// appended (positional parity with `FactorResults::with_token_type`, but in
/// one pass without cloning the converted entries).
pub fn adapter_for_frame_with_token_type(
    map: &FactorMap,
    token_type: Option<&str>,
) -> FactorResults {
    let mut entries: Vec<(Cow<'static, str>, JsValue)> =
        Vec::with_capacity(map.fields.len() + usize::from(token_type.is_some()));
    for (key, value) in map.fields.iter() {
        let converted = match value {
            FactorValue::Number(n) => JsValue::Number(*n),
            FactorValue::Bool(b) => JsValue::Bool(*b),
            FactorValue::Str(s) => JsValue::String((*s).to_string()),
            FactorValue::StrOwned(s) => JsValue::String(s.clone()),
            FactorValue::Null => JsValue::Null,
            FactorValue::Undefined => JsValue::Undefined,
        };
        // FactorMap keys are static `Cow::Borrowed` literals for every literal
        // factor key: reuse them without allocating a String per key.
        let k: Cow<'static, str> = match key {
            Cow::Borrowed(s) => Cow::Borrowed(*s),
            Cow::Owned(s) => Cow::Owned(s.clone()),
        };
        entries.push((k, converted));
    }
    if let Some(tt) = token_type {
        entries.push((
            Cow::Borrowed("tokenType"),
            JsValue::String(tt.to_string()),
        ));
    }
    FactorResults::Object(FactorObject::from_cow_entries(entries))
}

fn factor_results_number(fr: &FactorResults, key: &str) -> Option<f64> {
    match fr {
        FactorResults::Object(obj) => match obj.get_str(key) {
            Some(JsValue::Number(n)) if n.is_finite() => Some(*n),
            _ => None,
        },
        _ => None,
    }
}

/// 从 `FactorResults` 派生 `tailBuyShare4s = tailBuyBnb4s / actTotalBnb`。
fn derived_tail_buy_share_from_fr(fr: &FactorResults) -> Option<f64> {
    richer_core::synthetic::tail_buy_share_4s(
        factor_results_number(fr, "tailBuyBnb4s"),
        factor_results_number(fr, "actTotalBnb"),
    )
}

/// 从 `FactorResults` 派生 `famousHoldBuyRatioPct = famousHoldSharePct / famousBuySharePct × 100`。
fn derived_famous_hold_buy_ratio_from_fr(fr: &FactorResults) -> Option<f64> {
    richer_core::synthetic::famous_hold_buy_ratio_pct(
        factor_results_number(fr, "famousHoldSharePct"),
        factor_results_number(fr, "famousBuySharePct"),
    )
}

/// 从 `FactorResults` + RSI 快照派生 `famousSell30ToLifetimePct = famous 近30s卖出 / famousLifetimeBuyBnb × 100`。
fn derived_famous_sell_30_to_lifetime_from_fr(
    fr: &FactorResults,
    snapshot: Option<&richer_core::rsi::RsiFactorSnapshot>,
) -> Option<f64> {
    let sell30 = snapshot.and_then(|s| s.recent_famous_sell_30s_bnb);
    richer_core::synthetic::famous_sell_30_to_lifetime_pct(
        sell30,
        factor_results_number(fr, "famousLifetimeBuyBnb"),
    )
}

/// 从 `FactorResults` 派生 `famousSell60ToLifetimePct = recentFamousSellBnb / famousLifetimeBuyBnb × 100`。
fn derived_famous_sell_60_to_lifetime_from_fr(fr: &FactorResults) -> Option<f64> {
    richer_core::synthetic::famous_sell_60_to_lifetime_pct(
        factor_results_number(fr, "recentFamousSellBnb"),
        factor_results_number(fr, "famousLifetimeBuyBnb"),
    )
}

/// 从 RSI 快照派生 `tokenAgeAtHighestPriceSec`（到达买入前最高价时的代币年龄秒数）。
fn derived_token_age_at_highest_price_from_snapshot(
    snapshot: Option<&richer_core::rsi::RsiFactorSnapshot>,
) -> Option<f64> {
    snapshot.and_then(|s| s.token_age_at_highest_price_sec)
}

/// 从 RSI 快照派生 `postPeakBuySharePct`（峰后买入额占峰后总成交额比 %）。
fn derived_post_peak_buy_share_from_snapshot(
    snapshot: Option<&richer_core::rsi::RsiFactorSnapshot>,
) -> Option<f64> {
    snapshot.and_then(|s| s.post_peak_buy_share_pct)
}

/// 从 RSI 快照派生 `postPeakBuyIntensityPct`（峰后买入强度 %，postPeakLiqPct 买入侧）。
fn derived_post_peak_buy_intensity_from_snapshot(
    snapshot: Option<&richer_core::rsi::RsiFactorSnapshot>,
) -> Option<f64> {
    snapshot.and_then(|s| s.post_peak_buy_intensity_pct)
}

/// 给 `FactorResults` 附加 RSI 合成因子 + 派生合成因子 `tailBuyShare4s`
/// （None 快照 = 只注入派生键；派生键始终注入，缺分母时为 Null 供 IS NULL 判）。
pub fn with_rsi_factors(
    fr: FactorResults,
    snapshot: Option<&richer_core::rsi::RsiFactorSnapshot>,
) -> FactorResults {
    let tail_share = derived_tail_buy_share_from_fr(&fr);
    let cur_blk_buy_share = richer_core::synthetic::cur_blk_buy_share_pct(factor_results_number(
        &fr,
        "curBlockSellSharePct",
    ));
    let famous_hold_buy_ratio = derived_famous_hold_buy_ratio_from_fr(&fr);
    let famous_sell_30_to_lifetime = derived_famous_sell_30_to_lifetime_from_fr(&fr, snapshot);
    let famous_sell_60_to_lifetime = derived_famous_sell_60_to_lifetime_from_fr(&fr);
    let token_age_at_highest_price = derived_token_age_at_highest_price_from_snapshot(snapshot);
    let post_peak_buy_share = derived_post_peak_buy_share_from_snapshot(snapshot);
    let post_peak_buy_intensity = derived_post_peak_buy_intensity_from_snapshot(snapshot);
    let mut pairs: Vec<(&'static str, Option<f64>)> = Vec::with_capacity(23);
    if let Some(snapshot) = snapshot {
        pairs.extend(snapshot.pairs());
    }
    pairs.push((
        richer_core::synthetic::TAIL_BUY_SHARE4S_KEY,
        tail_share,
    ));
    pairs.push((
        richer_core::synthetic::CUR_BLK_BUY_SHARE_PCT_KEY,
        cur_blk_buy_share,
    ));
    pairs.push((
        richer_core::synthetic::FAMOUS_HOLD_BUY_RATIO_PCT_KEY,
        famous_hold_buy_ratio,
    ));
    pairs.push((
        richer_core::synthetic::FAMOUS_SELL_30_TO_LIFETIME_PCT_KEY,
        famous_sell_30_to_lifetime,
    ));
    pairs.push((
        richer_core::synthetic::FAMOUS_SELL_60_TO_LIFETIME_PCT_KEY,
        famous_sell_60_to_lifetime,
    ));
    pairs.push((
        richer_core::synthetic::TOKEN_AGE_AT_HIGHEST_PRICE_SEC_KEY,
        token_age_at_highest_price,
    ));
    pairs.push((
        richer_core::synthetic::POST_PEAK_BUY_SHARE_PCT_KEY,
        post_peak_buy_share,
    ));
    pairs.push((
        richer_core::synthetic::POST_PEAK_BUY_INTENSITY_PCT_KEY,
        post_peak_buy_intensity,
    ));
    fr.with_extra_numbers(pairs)
}

/// 给因子 JsVal 对象附加 RSI 合成因子 + 派生合成因子 `tailBuyShare4s`
/// （live 条件/门层/信号 metadata 共用；非 Object 输入保持原值）。
pub fn inject_rsi_into_jsval(
    factors: &richer_strategy::strategy::value::JsVal,
    snapshot: Option<&richer_core::rsi::RsiFactorSnapshot>,
) -> richer_strategy::strategy::value::JsVal {
    use richer_strategy::strategy::value::JsVal;
    let JsVal::Object(arc) = factors else {
        return factors.clone();
    };
    let mut entries = arc.as_ref().clone();
    let upsert = |entries: &mut Vec<(String, JsVal)>, key: &str, val: JsVal| {
        if let Some(pos) = entries.iter().position(|(k, _)| k == key) {
            entries[pos].1 = val;
        } else {
            entries.push((key.to_string(), val));
        }
    };
    if let Some(snapshot) = snapshot {
        for (k, v) in snapshot.pairs() {
            let val = match v {
                Some(n) => JsVal::Number(n),
                None => JsVal::Null,
            };
            upsert(&mut entries, k, val);
        }
    }
    let num = |entries: &[(String, JsVal)], key: &str| -> Option<f64> {
        entries.iter().find(|(k, _)| k == key).and_then(|(_, v)| match v {
            JsVal::Number(n) if n.is_finite() => Some(*n),
            _ => None,
        })
    };
    let tail_share = richer_core::synthetic::tail_buy_share_4s(
        num(&entries, "tailBuyBnb4s"),
        num(&entries, "actTotalBnb"),
    );
    let val = match tail_share {
        Some(n) => JsVal::Number(n),
        None => JsVal::Null,
    };
    upsert(
        &mut entries,
        richer_core::synthetic::TAIL_BUY_SHARE4S_KEY,
        val,
    );
    let cur_blk_buy_share =
        richer_core::synthetic::cur_blk_buy_share_pct(num(&entries, "curBlockSellSharePct"));
    let val = match cur_blk_buy_share {
        Some(n) => JsVal::Number(n),
        None => JsVal::Null,
    };
    upsert(
        &mut entries,
        richer_core::synthetic::CUR_BLK_BUY_SHARE_PCT_KEY,
        val,
    );
    let famous_hold_buy_ratio = richer_core::synthetic::famous_hold_buy_ratio_pct(
        num(&entries, "famousHoldSharePct"),
        num(&entries, "famousBuySharePct"),
    );
    let val = match famous_hold_buy_ratio {
        Some(n) => JsVal::Number(n),
        None => JsVal::Null,
    };
    upsert(
        &mut entries,
        richer_core::synthetic::FAMOUS_HOLD_BUY_RATIO_PCT_KEY,
        val,
    );
    let famous_sell_30_to_lifetime = richer_core::synthetic::famous_sell_30_to_lifetime_pct(
        snapshot.and_then(|s| s.recent_famous_sell_30s_bnb),
        num(&entries, "famousLifetimeBuyBnb"),
    );
    let val = match famous_sell_30_to_lifetime {
        Some(n) => JsVal::Number(n),
        None => JsVal::Null,
    };
    upsert(
        &mut entries,
        richer_core::synthetic::FAMOUS_SELL_30_TO_LIFETIME_PCT_KEY,
        val,
    );
    let famous_sell_60_to_lifetime = richer_core::synthetic::famous_sell_60_to_lifetime_pct(
        num(&entries, "recentFamousSellBnb"),
        num(&entries, "famousLifetimeBuyBnb"),
    );
    let val = match famous_sell_60_to_lifetime {
        Some(n) => JsVal::Number(n),
        None => JsVal::Null,
    };
    upsert(
        &mut entries,
        richer_core::synthetic::FAMOUS_SELL_60_TO_LIFETIME_PCT_KEY,
        val,
    );
    let token_age_at_highest_price = derived_token_age_at_highest_price_from_snapshot(snapshot);
    let val = match token_age_at_highest_price {
        Some(n) => JsVal::Number(n),
        None => JsVal::Null,
    };
    upsert(
        &mut entries,
        richer_core::synthetic::TOKEN_AGE_AT_HIGHEST_PRICE_SEC_KEY,
        val,
    );
    let post_peak_buy_share = derived_post_peak_buy_share_from_snapshot(snapshot);
    let val = match post_peak_buy_share {
        Some(n) => JsVal::Number(n),
        None => JsVal::Null,
    };
    upsert(
        &mut entries,
        richer_core::synthetic::POST_PEAK_BUY_SHARE_PCT_KEY,
        val,
    );
    let post_peak_buy_intensity = derived_post_peak_buy_intensity_from_snapshot(snapshot);
    let val = match post_peak_buy_intensity {
        Some(n) => JsVal::Number(n),
        None => JsVal::Null,
    };
    upsert(
        &mut entries,
        richer_core::synthetic::POST_PEAK_BUY_INTENSITY_PCT_KEY,
        val,
    );
    JsVal::Object(std::sync::Arc::new(entries))
}

/// 给因子 JsVal 对象同时附加 RSI 合成因子与 `tokenType`（信号 metadata/条件共用）。
pub fn inject_synthetic_into_jsval(
    factors: &richer_strategy::strategy::value::JsVal,
    token_type: Option<&str>,
    snapshot: Option<&richer_core::rsi::RsiFactorSnapshot>,
) -> richer_strategy::strategy::value::JsVal {
    use richer_strategy::strategy::value::JsVal;
    let with_rsi = inject_rsi_into_jsval(factors, snapshot);
    let Some(tt) = token_type else {
        return with_rsi;
    };
    let JsVal::Object(arc) = &with_rsi else {
        return with_rsi;
    };
    let mut entries = arc.as_ref().clone();
    let val = JsVal::String(tt.to_string());
    if let Some(pos) = entries.iter().position(|(key, _)| key == "tokenType") {
        entries[pos].1 = val;
    } else {
        entries.push(("tokenType".to_string(), val));
    }
    JsVal::Object(std::sync::Arc::new(entries))
}

/// 给因子 JsVal 对象附加 `tradableTotalSec`（评估时刻该 token 整个生命周期中累计
/// 处于可交易类别集合的时长，秒，as-of；来自生命周期 tracker，不来自 FA 因子表）。
/// `None`（从未进入可交易类别 / 未记录）→ 写 `Null`，条件串用 `IS NULL OR` 判。
pub fn inject_tradable_total_sec(
    factors: &richer_strategy::strategy::value::JsVal,
    age_sec: Option<f64>,
) -> richer_strategy::strategy::value::JsVal {
    use richer_strategy::strategy::value::JsVal;
    let JsVal::Object(arc) = factors else {
        return factors.clone();
    };
    let mut entries = arc.as_ref().clone();
    let val = match age_sec {
        Some(n) if n.is_finite() => JsVal::Number(n),
        _ => JsVal::Null,
    };
    let key = richer_core::synthetic::TRADABLE_TOTAL_SEC_KEY;
    if let Some(pos) = entries.iter().position(|(k, _)| k == key) {
        entries[pos].1 = val;
    } else {
        entries.push((key.to_string(), val));
    }
    JsVal::Object(std::sync::Arc::new(entries))
}

/// 给因子 JsVal 对象附加 `tradableAgeSec`（评估时刻该 token 当前连续处于可交易
/// 类别集合的时长，秒，as-of；不在可交易集合/未记录 → Null，条件裸比较恒 false）。
pub fn inject_tradable_age_sec(
    factors: &richer_strategy::strategy::value::JsVal,
    age_sec: Option<f64>,
) -> richer_strategy::strategy::value::JsVal {
    use richer_strategy::strategy::value::JsVal;
    let JsVal::Object(arc) = factors else {
        return factors.clone();
    };
    let mut entries = arc.as_ref().clone();
    let val = match age_sec {
        Some(n) if n.is_finite() => JsVal::Number(n),
        _ => JsVal::Null,
    };
    let key = richer_core::synthetic::TRADABLE_AGE_SEC_KEY;
    if let Some(pos) = entries.iter().position(|(k, _)| k == key) {
        entries[pos].1 = val;
    } else {
        entries.push((key.to_string(), val));
    }
    JsVal::Object(std::sync::Arc::new(entries))
}

/// 给因子 JsVal 对象附加 `outOfTradableSec`（评估时刻该 token 当前连续跌出可交易类别
/// 集合的时长，秒，as-of；仅离开可交易集合后存在；当前可交易/从未进入/未记录 → Null）。
pub fn inject_out_of_tradable_sec(
    factors: &richer_strategy::strategy::value::JsVal,
    out_sec: Option<f64>,
) -> richer_strategy::strategy::value::JsVal {
    use richer_strategy::strategy::value::JsVal;
    let JsVal::Object(arc) = factors else {
        return factors.clone();
    };
    let mut entries = arc.as_ref().clone();
    let val = match out_sec {
        Some(n) if n.is_finite() => JsVal::Number(n),
        _ => JsVal::Null,
    };
    let key = richer_core::synthetic::OUT_OF_TRADABLE_SEC_KEY;
    if let Some(pos) = entries.iter().position(|(k, _)| k == key) {
        entries[pos].1 = val;
    } else {
        entries.push((key.to_string(), val));
    }
    JsVal::Object(std::sync::Arc::new(entries))
}

/// 给因子 JsVal 对象附加 `tokenCards`（当前持仓卡数；来自引擎/回测卡片账本）。
/// `None` → 写 Null（卖腿条件需自行处理 null）。
pub fn inject_token_cards(
    factors: &richer_strategy::strategy::value::JsVal,
    cards: Option<f64>,
) -> richer_strategy::strategy::value::JsVal {
    use richer_strategy::strategy::value::JsVal;
    let JsVal::Object(arc) = factors else {
        return factors.clone();
    };
    let mut entries = arc.as_ref().clone();
    let val = match cards {
        Some(n) if n.is_finite() => JsVal::Number(n),
        _ => JsVal::Null,
    };
    let key = richer_core::synthetic::TOKEN_CARDS_KEY;
    if let Some(pos) = entries.iter().position(|(k, _)| k == key) {
        entries[pos].1 = val;
    } else {
        entries.push((key.to_string(), val));
    }
    JsVal::Object(std::sync::Arc::new(entries))
}

/// Counter proving "exactly one conversion per evaluation frame".
///
/// `begin_frame` starts a frame; `adapter_for_frame_counted` records one
/// conversion in the current frame (or in an implicit frame when none was
/// opened). `assert_one_per_frame` / `frame_conversion_counts` let callers
/// check the invariant per frame.
#[derive(Debug, Default, Clone)]
pub struct ConversionCounter {
    current_frame: Option<Vec<u64>>,
    completed_frames: Vec<Vec<u64>>,
    total_conversions: u64,
    frames_started: u64,
}

impl ConversionCounter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start a new evaluation frame (new conversion counter slot).
    pub fn begin_frame(&mut self) {
        if let Some(prev) = self.current_frame.take() {
            self.completed_frames.push(prev);
        }
        self.current_frame = Some(Vec::new());
        self.frames_started += 1;
    }

    /// Record a conversion in the current frame (starts an implicit frame if none).
    pub fn record_conversion(&mut self) -> usize {
        if self.current_frame.is_none() {
            self.begin_frame();
        }
        self.total_conversions += 1;
        match &mut self.current_frame {
            Some(slot) => {
                slot.push(1);
                slot.iter().sum::<u64>() as usize
            }
            None => 1,
        }
    }

    pub fn current_frame_conversions(&self) -> u64 {
        match &self.current_frame {
            Some(slots) => slots.iter().sum(),
            None => 0,
        }
    }

    /// Finish the current frame and return its per-conversion slots.
    pub fn end_frame(&mut self) -> Vec<u64> {
        match self.current_frame.take() {
            Some(slots) => {
                self.completed_frames.push(slots.clone());
                slots
            }
            None => Vec::new(),
        }
    }

    pub fn total_conversions(&self) -> u64 {
        self.total_conversions
    }

    /// Number of tracked frames (current + completed).
    pub fn frame_count(&self) -> usize {
        self.completed_frames.len() + usize::from(self.current_frame.is_some())
    }

    /// Completed frame conversion counts (in completion order).
    pub fn completed_frame_counts(&self) -> Vec<u64> {
        self.completed_frames
            .iter()
            .map(|slots| slots.iter().sum())
            .collect()
    }

    /// Invariant check: every completed frame converted exactly once.
    pub fn assert_one_per_frame(&self) -> Result<(), String> {
        for (idx, slots) in self.completed_frames.iter().enumerate() {
            let count: u64 = slots.iter().sum();
            if count != 1 {
                return Err(format!(
                    "frame #{idx} converted {count} times (expected exactly 1)"
                ));
            }
        }
        // Also validate the currently open frame (not yet `end_frame`d).
        if let Some(slots) = &self.current_frame {
            let count: u64 = slots.iter().sum();
            if count != 1 {
                return Err(format!(
                    "open frame converted {count} times (expected exactly 1)"
                ));
            }
        }
        Ok(())
    }
}

/// Conversion recorded against the counter.
pub fn adapter_for_frame_counted(
    map: &FactorMap,
    counter: &mut ConversionCounter,
) -> FactorResults {
    counter.record_conversion();
    adapter_for_frame(map)
}

/// One evaluation frame: the single shared `FactorResults` for a fire / retry /
/// premise-confirm tick. Consumers borrow `&FactorResults`; they never rebuild
/// from the FA map.
#[derive(Debug, Clone)]
pub struct EvalFrame {
    factors: FactorResults,
    token_address: Option<String>,
}

impl EvalFrame {
    /// Build a frame from the FA fire `FactorMap` (records one conversion).
    pub fn from_fa_fire_map(map: &FactorMap, counter: &mut ConversionCounter) -> Self {
        let factors = adapter_for_frame_counted(map, counter);
        Self {
            factors,
            token_address: None,
        }
    }

    /// Build a frame from a FA fire map attributed to a token.
    pub fn from_fa_fire_map_for_token(
        map: &FactorMap,
        token_address: impl Into<String>,
        counter: &mut ConversionCounter,
    ) -> Self {
        let mut frame = Self::from_fa_fire_map(map, counter);
        frame.token_address = Some(token_address.into());
        frame
    }

    pub fn factors(&self) -> &FactorResults {
        &self.factors
    }

    pub fn into_factors(self) -> FactorResults {
        self.factors
    }

    pub fn token_address(&self) -> Option<&str> {
        self.token_address.as_deref()
    }
}

/// Inspect a converted `FactorResults` entry by key (test / metadata helper).
pub fn factor_results_get<'a>(results: &'a FactorResults, key: &str) -> Option<&'a JsValue> {
    match results {
        FactorResults::Object(obj) => obj.get_str(key),
        FactorResults::Map(entries) => entries
            .iter()
            .find(|(k, _)| matches!(k, JsValue::String(s) if s == key))
            .map(|(_, v)| v),
        _ => None,
    }
}

/// Ordered key list of a converted object (for key-order parity assertions).
pub fn factor_results_keys(results: &FactorResults) -> Vec<String> {
    match results {
        FactorResults::Object(obj) => obj.iter().map(|(k, _)| k.to_string()).collect(),
        FactorResults::Map(entries) => entries
            .iter()
            .map(|(k, _)| match k {
                JsValue::String(s) => s.clone(),
                other => format!("{other:?}"),
            })
            .collect(),
        _ => Vec::new(),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_with_token_type_matches_reference_with_token_type() {
        let mut map = FactorMap::new();
        map.insert_number("a", 1.5);
        map.insert_number("b", 0.0);
        let base = adapter_for_frame(&map);
        let with_tt = adapter_for_frame_with_token_type(&map, Some("regular"));
        let reference = base.with_token_type("regular");
        assert_eq!(with_tt, reference);
        let none = adapter_for_frame_with_token_type(&map, None);
        assert_eq!(none, base);
        // no tokenType key when None
        assert!(matches!(none, FactorResults::Object(_)));
        if let FactorResults::Object(o) = &none {
            assert!(o.get_str("tokenType").is_none());
        }
    }

    #[test]
    fn inject_token_cards_sets_replaces_and_nulls() {
        use richer_strategy::strategy::value::JsVal;
        let base = JsVal::Object(std::sync::Arc::new(vec![(
            "a".to_string(),
            JsVal::Number(1.0),
        )]));
        let get = |v: &JsVal| -> Option<JsVal> {
            match v {
                JsVal::Object(arc) => arc
                    .iter()
                    .find(|(k, _)| k == richer_core::synthetic::TOKEN_CARDS_KEY)
                    .map(|(_, v)| v.clone()),
                _ => None,
            }
        };
        let out = inject_token_cards(&base, Some(8.0));
        assert!(matches!(get(&out), Some(JsVal::Number(n)) if (n - 8.0).abs() < 1e-12));
        let out4 = inject_token_cards(&out, Some(4.0));
        assert!(matches!(get(&out4), Some(JsVal::Number(n)) if (n - 4.0).abs() < 1e-12));
        assert_eq!(out4.prop("a").js_to_number(), 1.0);
        let none = inject_token_cards(&out4, None);
        assert!(matches!(get(&none), Some(JsVal::Null)));
    }

    #[test]
    fn inject_famous_sell_60_to_lifetime_in_both_paths() {
        use richer_strategy::strategy::value::JsVal;
        let base = FactorResults::from_object_pairs([
            ("recentFamousSellBnb", JsValue::Number(0.5)),
            ("famousLifetimeBuyBnb", JsValue::Number(2.0)),
        ]);
        let key = richer_core::synthetic::FAMOUS_SELL_60_TO_LIFETIME_PCT_KEY;
        let fr = with_rsi_factors(base, None);
        assert!(matches!(factor_results_get(&fr, key), Some(JsValue::Number(n)) if (*n - 25.0).abs() < 1e-12));
        let js = JsVal::Object(std::sync::Arc::new(vec![
            ("recentFamousSellBnb".to_string(), JsVal::Number(0.5)),
            ("famousLifetimeBuyBnb".to_string(), JsVal::Number(2.0)),
        ]));
        let out = inject_rsi_into_jsval(&js, None);
        match &out {
            JsVal::Object(arc) => {
                let get = arc.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
                assert!(matches!(get, Some(JsVal::Number(n)) if (n - 25.0).abs() < 1e-12));
            }
            _ => panic!("expected object"),
        }
        // 分母缺失 → Null
        let js_bad = JsVal::Object(std::sync::Arc::new(vec![
            ("recentFamousSellBnb".to_string(), JsVal::Number(0.5)),
        ]));
        let out_bad = inject_rsi_into_jsval(&js_bad, None);
        match &out_bad {
            JsVal::Object(arc) => {
                let get = arc.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
                assert!(matches!(get, Some(JsVal::Null)));
            }
            _ => panic!("expected object"),
        }
    }

    #[test]
    fn inject_post_peak_buy_factors_in_both_paths() {
        use richer_core::rsi::RsiFactorSnapshot;
        use richer_strategy::strategy::value::JsVal;
        let snap = RsiFactorSnapshot {
            post_peak_buy_share_pct: Some(38.37),
            post_peak_buy_intensity_pct: Some(7.91),
            ..Default::default()
        };
        let keys = [
            (richer_core::synthetic::POST_PEAK_BUY_SHARE_PCT_KEY, 38.37),
            (richer_core::synthetic::POST_PEAK_BUY_INTENSITY_PCT_KEY, 7.91),
        ];
        let base = FactorResults::from_object_pairs([("tokenAgeSec", JsValue::Number(56.1))]);
        let fr = with_rsi_factors(base, Some(&snap));
        for (key, want) in keys {
            assert!(matches!(factor_results_get(&fr, key), Some(JsValue::Number(n)) if (*n - want).abs() < 1e-12));
        }
        let js = JsVal::Object(std::sync::Arc::new(vec![(
            "tokenAgeSec".to_string(),
            JsVal::Number(56.1),
        )]));
        let out = inject_rsi_into_jsval(&js, Some(&snap));
        if let JsVal::Object(arc) = &out {
            for (key, want) in keys {
                let get = arc.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
                assert!(matches!(get, Some(JsVal::Number(n)) if (n - want).abs() < 1e-12));
            }
        } else {
            assert!(false, "expected object");
        }
        // 缺快照 → Null（裸比较 fail-closed / IS NULL 可判）
        let out_none = inject_rsi_into_jsval(&js, None);
        if let JsVal::Object(arc) = &out_none {
            for (key, _) in keys {
                let get = arc.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
                assert!(matches!(get, Some(JsVal::Null)));
            }
        } else {
            assert!(false, "expected object");
        }
    }

    #[test]
    fn inject_recent_down_leg_factors_in_both_paths() {
        use richer_core::rsi::RsiFactorSnapshot;
        use richer_strategy::strategy::value::JsVal;
        let snap = RsiFactorSnapshot {
            recent_down_leg_drop_pct: Some(-64.27),
            recent_down_leg_sec: Some(30.0),
            recent_down_leg_speed_pct_per_sec: Some(-2.14),
            sec_since_recent_down_leg_trough: Some(1.91),
            pure_sell_bundle_block_count_30s: Some(1.0),
            sec_since_pure_sell_bundle_block: Some(25.2),
            down_leg_small_sell_bundle_block_count: Some(3.0),
            ..Default::default()
        };
        let keys = [
            (richer_core::synthetic::RECENT_DOWN_LEG_DROP_PCT_KEY, -64.27),
            (richer_core::synthetic::RECENT_DOWN_LEG_SEC_KEY, 30.0),
            (richer_core::synthetic::RECENT_DOWN_LEG_SPEED_PCT_PER_SEC_KEY, -2.14),
            (richer_core::synthetic::SEC_SINCE_RECENT_DOWN_LEG_TROUGH_KEY, 1.91),
            (richer_core::synthetic::PURE_SELL_BUNDLE_BLOCK_COUNT_30S_KEY, 1.0),
            (richer_core::synthetic::SEC_SINCE_PURE_SELL_BUNDLE_BLOCK_KEY, 25.2),
            (richer_core::synthetic::DOWN_LEG_SMALL_SELL_BUNDLE_BLOCK_COUNT_KEY, 3.0),
        ];
        let base = FactorResults::from_object_pairs([("tokenAgeSec", JsValue::Number(56.1))]);
        let fr = with_rsi_factors(base, Some(&snap));
        for (key, want) in keys {
            assert!(
                matches!(factor_results_get(&fr, key), Some(JsValue::Number(n)) if (*n - want).abs() < 1e-12),
                "FactorResults missing/wrong {key}"
            );
        }
        let js = JsVal::Object(std::sync::Arc::new(vec![(
            "tokenAgeSec".to_string(),
            JsVal::Number(56.1),
        )]));
        let out = inject_rsi_into_jsval(&js, Some(&snap));
        if let JsVal::Object(arc) = &out {
            for (key, want) in keys {
                let get = arc.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
                assert!(matches!(get, Some(JsVal::Number(n)) if (n - want).abs() < 1e-12));
            }
        } else {
            assert!(false, "expected object");
        }
        // 缺快照 → 键缺席或 Null（与其余 RSI 快照键同款：缺快照不注入数字）
        let out_none = inject_rsi_into_jsval(&js, None);
        if let JsVal::Object(arc) = &out_none {
            for (key, _) in keys {
                let get = arc.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
                assert!(get.is_none() || matches!(get, Some(JsVal::Null)));
            }
        } else {
            assert!(false, "expected object");
        }
    }

    #[test]
    fn inject_token_age_at_highest_price_in_both_paths() {
        use richer_core::rsi::RsiFactorSnapshot;
        use richer_strategy::strategy::value::JsVal;
        let snap = RsiFactorSnapshot {
            token_age_at_highest_price_sec: Some(4.0),
            ..Default::default()
        };
        let key = richer_core::synthetic::TOKEN_AGE_AT_HIGHEST_PRICE_SEC_KEY;
        let base = FactorResults::from_object_pairs([("tokenAgeSec", JsValue::Number(56.1))]);
        let fr = with_rsi_factors(base, Some(&snap));
        assert!(matches!(factor_results_get(&fr, key), Some(JsValue::Number(n)) if (*n - 4.0).abs() < 1e-12));
        let js = JsVal::Object(std::sync::Arc::new(vec![(
            "tokenAgeSec".to_string(),
            JsVal::Number(56.1),
        )]));
        let out = inject_rsi_into_jsval(&js, Some(&snap));
        match &out {
            JsVal::Object(arc) => {
                let get = arc.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
                assert!(matches!(get, Some(JsVal::Number(n)) if (n - 4.0).abs() < 1e-12));
            }
            _ => panic!("expected object"),
        }
        // 缺快照 → Null（裸比较 fail-closed）
        let out_none = inject_rsi_into_jsval(&js, None);
        match &out_none {
            JsVal::Object(arc) => {
                let get = arc.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
                assert!(matches!(get, Some(JsVal::Null)));
            }
            _ => panic!("expected object"),
        }
    }
}
