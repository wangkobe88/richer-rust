//! M1-T4g post-peak liquidity / post-peak buy accumulators + read points
//! (JS L748–760, L2568–2574, L3090–3098, L10472–10480, L11300–11310).

use crate::shared::SharedFaState;
use crate::state::TokenState;
use crate::types::TimeMs;
use crate::util::{js_or_zero, round_fixed};

pub const POST_PEAK_LIQ_MAX_SEC: f64 = 600.0;
pub const POST_PEAK_SMALL_BUY_BNB_LINE: f64 = 0.08;
pub const POST_PEAK_SMALL_BUY_CNT_LINE: f64 = 0.1;

/// JS `postPeakLiqPctOf(secVol)`. `None` represents non-array input.
pub fn post_peak_liq_pct_of(sec_vol: Option<&[Option<f64>]>) -> Option<f64> {
    let sec_vol = sec_vol?;
    let mut peak = 0.0f64;
    let mut peak_idx: Option<usize> = None;
    for (i, v) in sec_vol.iter().enumerate() {
        if let Some(x) = v {
            if *x > peak {
                peak = *x;
                peak_idx = Some(i);
            }
        }
    }
    let peak_idx = match peak_idx {
        Some(i) if peak > 0.0 => i,
        _ => return None,
    };
    let mut after: Vec<f64> = Vec::new();
    for v in sec_vol.iter().skip(peak_idx + 1) {
        if let Some(x) = v {
            if *x > 0.0 {
                after.push(*x);
            }
        }
    }
    if after.is_empty() {
        return None;
    }
    after.sort_by(|a, b| match a.partial_cmp(b) {
        Some(o) => o,
        None => std::cmp::Ordering::Equal,
    });
    let n = after.len();
    let median = if n % 2 == 1 {
        after[(n - 1) / 2]
    } else {
        (after[n / 2 - 1] + after[n / 2]) / 2.0
    };
    Some(round_fixed(median / peak * 100.0, 2))
}

/// JS processTick L2568–2574: per-second volume sparse array (`bnbAmount > 0`
/// on every tick regardless of side/price/reliable). `sec` is floor'd seconds
/// from `firstTickAt`, accepted in closed range [0, 600].
pub fn accumulate_sec_vol(state: &mut TokenState, ts: TimeMs, bnb_amount: f64) {
    if !(bnb_amount > 0.0) {
        return;
    }
    let first_tick_at = state.first_tick_at.unwrap_or(0.0);
    let sec_f = ((ts - first_tick_at) / 1000.0).floor();
    if sec_f >= 0.0 && sec_f <= POST_PEAK_LIQ_MAX_SEC {
        let sec = sec_f as usize;
        if state._sec_vol.len() <= sec {
            state._sec_vol.resize(sec + 1, None);
        }
        let prev = state._sec_vol[sec].map(js_or_zero).unwrap_or(0.0);
        state._sec_vol[sec] = Some(prev + bnb_amount);
    }
}

/// JS processTick L2568–2574 买入侧同构：峰前逐秒买入额稀疏数组（仅 `is_buy`
/// 且 `bnbAmount > 0`；`sec` 同 `accumulate_sec_vol` 从 `firstTickAt` floor）。
/// 供合成因子 `postPeakBuyIntensityPct` 使用（不进入 490 因子表）。
pub fn accumulate_sec_buy_vol(
    state: &mut TokenState,
    ts: TimeMs,
    is_buy: bool,
    bnb_amount: f64,
) {
    if !is_buy || !(bnb_amount > 0.0) {
        return;
    }
    let first_tick_at = state.first_tick_at.unwrap_or(0.0);
    let sec_f = ((ts - first_tick_at) / 1000.0).floor();
    if sec_f >= 0.0 && sec_f <= POST_PEAK_LIQ_MAX_SEC {
        let sec = sec_f as usize;
        if state._sec_buy_vol.len() <= sec {
            state._sec_buy_vol.resize(sec + 1, None);
        }
        let prev = state._sec_buy_vol[sec].map(js_or_zero).unwrap_or(0.0);
        state._sec_buy_vol[sec] = Some(prev + bnb_amount);
    }
}

/// `postPeakBuyIntensityPct`：峰后逐秒买入额（有买入的秒）中位数 ÷ 峰值秒总
/// 成交额 × 100（%）。峰值秒与 `postPeakLiqPct` 同口径（首个最大总成交秒）；
/// 无峰值秒 / 无峰后买入秒 → None（fail-closed）。
pub fn post_peak_buy_intensity_pct_of(
    sec_vol: Option<&[Option<f64>]>,
    sec_buy_vol: Option<&[Option<f64>]>,
) -> Option<f64> {
    let sec_vol = sec_vol?;
    let sec_buy_vol = sec_buy_vol?;
    let mut peak = 0.0f64;
    let mut peak_idx: Option<usize> = None;
    for (i, v) in sec_vol.iter().enumerate() {
        if let Some(x) = v {
            if *x > peak {
                peak = *x;
                peak_idx = Some(i);
            }
        }
    }
    let peak_idx = match peak_idx {
        Some(i) if peak > 0.0 => i,
        _ => return None,
    };
    let mut after: Vec<f64> = Vec::new();
    for v in sec_buy_vol.iter().skip(peak_idx + 1) {
        if let Some(x) = v {
            if *x > 0.0 {
                after.push(*x);
            }
        }
    }
    if after.is_empty() {
        return None;
    }
    after.sort_by(|a, b| match a.partial_cmp(b) {
        Some(o) => o,
        None => std::cmp::Ordering::Equal,
    });
    let n = after.len();
    let median = if n % 2 == 1 {
        after[(n - 1) / 2]
    } else {
        (after[n / 2 - 1] + after[n / 2]) / 2.0
    };
    Some(round_fixed(median / peak * 100.0, 2))
}

/// JS processTick L3090–3098: post-peak buy accumulator. Must run after T4c
/// peak chain (`post_peak_reset` true on strict new reliable peak tick).
/// 同口径另累计峰后总成交额 `_post_peak_total_bnb`（买+卖，供合成因子
/// `postPeakBuySharePct`；不改变既有 postPeak* 因子/状态值）。
pub fn accumulate_post_peak_buy(
    state: &mut TokenState,
    ts: TimeMs,
    is_buy: bool,
    bnb_amount: f64,
    chain_late: bool,
    post_peak_reset: bool,
) {
    if chain_late || post_peak_reset {
        return;
    }
    if !(state._rel_highest_price_bnb > 0.0) {
        return;
    }
    if !(bnb_amount > 0.0) {
        return;
    }
    let first_tick_at = match state.first_tick_at {
        Some(v) => v,
        None => return,
    };
    if ts - first_tick_at <= POST_PEAK_LIQ_MAX_SEC * 1000.0 {
        state._post_peak_total_bnb += bnb_amount;
        if !is_buy {
            return;
        }
        state._post_peak_buy_bnb += bnb_amount;
        state._post_peak_buy_cnt += 1.0;
        if bnb_amount < POST_PEAK_SMALL_BUY_BNB_LINE {
            state._post_peak_small_buy_bnb08 += bnb_amount;
        }
        if bnb_amount < POST_PEAK_SMALL_BUY_CNT_LINE {
            state._post_peak_small_buy_cnt10 += 1.0;
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PostPeakScalars {
    pub buy_bnb: f64,
    pub small_bnb_pct: Option<f64>,
    pub small_cnt_pct: Option<f64>,
}

/// JS L10472–10480 scalars (unconditional on full/slow paths).
pub fn post_peak_scalars(state: &TokenState) -> PostPeakScalars {
    let buy_bnb = round_fixed(js_or_zero(state._post_peak_buy_bnb), 4);
    let buy_cnt = js_or_zero(state._post_peak_buy_cnt);
    let small_bnb_pct = if buy_cnt > 0.0 && state._post_peak_buy_bnb > 0.0 {
        Some(round_fixed(
            state._post_peak_small_buy_bnb08 / state._post_peak_buy_bnb * 100.0,
            2,
        ))
    } else {
        None
    };
    let small_cnt_pct = if buy_cnt > 0.0 {
        Some(round_fixed(
            state._post_peak_small_buy_cnt10 / buy_cnt * 100.0,
            2,
        ))
    } else {
        None
    };
    PostPeakScalars {
        buy_bnb,
        small_bnb_pct,
        small_cnt_pct,
    }
}

/// 峰后 famous / 聪明钱买入累计（同 `_postPeak*` 重置口径：新可靠峰 tick 清空，
/// 其余可靠/非可靠 tick 上的买入按钱包所属 roster 累加；`chain_late` 跳过）。
/// 供合成因子 `famousPostPeakBuyN/Bnb`、`smartPostPeakBuyN/Bnb` 使用。
#[allow(clippy::too_many_arguments)]
pub fn accumulate_post_peak_famous_smart(
    state: &mut TokenState,
    _ts: TimeMs,
    is_buy: bool,
    bnb_amount: f64,
    wallet_addr: Option<&str>,
    post_peak_reset: bool,
    chain_late: bool,
    shared: &SharedFaState,
) {
    if post_peak_reset {
        state._famous_post_peak_buy_n = 0.0;
        state._famous_post_peak_buy_bnb = 0.0;
        state._smart_post_peak_buy_n = 0.0;
        state._smart_post_peak_buy_bnb = 0.0;
        return;
    }
    if chain_late {
        return;
    }
    if !(state._rel_highest_price_bnb > 0.0) {
        return;
    }
    if !is_buy || !(bnb_amount > 0.0) {
        return;
    }
    let Some(w) = wallet_addr else {
        return;
    };
    if w.is_empty() {
        return;
    }
    let is_famous = shared
        .famous_copy_wallets
        .as_ref()
        .map_or(false, |s| !s.is_empty() && s.contains(w));
    if is_famous {
        state._famous_post_peak_buy_n += 1.0;
        state._famous_post_peak_buy_bnb += bnb_amount;
    }
    let is_smart = shared
        .smart_money_wallets
        .as_ref()
        .map_or(false, |s| !s.is_empty() && s.contains(w));
    if is_smart {
        state._smart_post_peak_buy_n += 1.0;
        state._smart_post_peak_buy_bnb += bnb_amount;
    }
}
