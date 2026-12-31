//! 代币生命周期 RSI 指标（固定块 RSI + 动态生命周期 RSI + 量能/背离辅助键）。
//!
//! 设计要点：
//! - 固定块 RSI：以「区块」为时间格，空块用上一收盘价顺延，周期 2/6/20/50
//!   （BSC 约 0.45s/块 → 双块≈0.9s），作为固定时间参考。
//! - 生命周期 RSI：只统计有可靠价格的**交易块**（空块不推进），周期由累计
//!   交易块数 N 推导：`P(N) = clamp(floor(1.5 * sqrt(N)), 2, 50)`；N ≤ P 时
//!   该点位没有 RSI（样本不足，返回 null fail-closed）。平方根增长：前期
//!   样本少时周期短（N=3 → 2、N=16 → 6），后期周期长以平滑噪声（N=178 → 20、
//!   N=400 → 30、N≥1112 → 50 上限），且不会出现周期 ≥ 样本数。
//! - RSI 使用 Wilder 平滑；`avgG == avgL == 0`（全平）定义为 50（中性），
//!   避免旧 `rsi()` 的 `avgL == 0 → 100` 在横盘时给出误导性超买。
//! - 动态 RSI 的「上一个点位」= 上一个已收盘交易块的 RSI（按当时周期计算），
//!   当前点位 = 已收盘交易块 + 当前块最新可靠价按当前周期计算；背离判据
//!   可用 `rsiLife`/`rsiLifePrev` 与 `priceVsPrevBlockClosePct` 直接比较。
//! - 量能收缩 `blockVolShrinkPct` = 最近 3 个已收盘交易块均量 ÷ 之前至多 5 个
//!   已收盘交易块均量 × 100（< 4 个已收盘块时 null）；`blockVolMa3Bnb` /
//!   `blockVolLastBnb` 提供绝对量级。
//!
//! 这些键不进入 FA 全量 490 因子表（键集/哈希被大量 parity fixture 锁定），
//! 而是由 FA 状态按需快照、在买入/卖出条件评估前注入 `FactorResults`（与
//! `tokenType` 同款特殊因子机制）。同一快照另挂 ZigZag 摆动结构合成因子
//! （`crate::zigzag`，阈值 15%），随 RSI 快照一起注入评估前因子表。

use crate::zigzag::ZigzagTracker;

/// 固定块 RSI 周期列表（块数）。
pub const FIXED_RSI_PERIODS: [usize; 4] = [2, 6, 20, 50];
/// 生命周期动态 RSI 周期上下限。
pub const LIFECYCLE_RSI_MIN_PERIOD: usize = 2;
pub const LIFECYCLE_RSI_MAX_PERIOD: usize = 50;

/// 历史收盘序列最多保留条数（固定/动态最长周期 50 + 当前块，留余量）。
const RSI_HISTORY_CAP: usize = 64;

/// 合成因子键（不属 FA 490 键集；条件校验/触发键过滤共用单一真相）。
pub const SYNTHETIC_RSI_FACTOR_KEYS: [&str; 36] = [
    "rsiBlock2",
    "rsiBlock6",
    "rsiBlock20",
    "rsiBlock50",
    "rsiLife",
    "rsiLifePrev",
    "rsiLifeDelta",
    "rsiLifePeriod",
    "rsiLifeBullDiv",
    "rsiLifeBearDiv",
    "priceVsPrevBlockClosePct",
    "blockVolShrinkPct",
    "blockVolMa3Bnb",
    "blockVolLastBnb",
    "rsiSwingBullDiv",
    "rsiSwingBearDiv",
    "curBlkRecoveryRatio",
    "reboundFromBuyLowPct",
    "nearestFallLegMaxDrop3sPct",
    "recentDownLegDropPct",
    "recentDownLegSec",
    "recentDownLegSpeedPctPerSec",
    "secSinceRecentDownLegTrough",
    "pureSellBundleBlockCount30s",
    "secSincePureSellBundleBlock",
    "downLegSmallSellBundleBlockCount",
    "entryRsiLife",
    "entryDrawdownFromHighest",
    "max5sDropPct",
    "tail12NewWallet1d",
    "tail4sNewWallet1d",
    "famousPostPeakBuyN",
    "famousPostPeakBuyBnb",
    "smartPostPeakBuyN",
    "smartPostPeakBuyBnb",
    "tail12NewWalletShareBnbPct",
];

pub fn is_synthetic_rsi_key(key: &str) -> bool {
    SYNTHETIC_RSI_FACTOR_KEYS.contains(&key)
}

/// 生命周期动态 RSI 周期：`clamp(floor(1.5 * sqrt(N)), 2, 50)`。
/// N = 累计有交易块数（含当前块，若当前块已有可靠 tick）。
pub fn lifecycle_rsi_period(traded_blocks: i64) -> usize {
    if traded_blocks <= 0 {
        return LIFECYCLE_RSI_MIN_PERIOD;
    }
    let raw = (1.5 * (traded_blocks as f64).sqrt()).floor();
    let p = if raw.is_finite() { raw as usize } else { LIFECYCLE_RSI_MIN_PERIOD };
    p.clamp(LIFECYCLE_RSI_MIN_PERIOD, LIFECYCLE_RSI_MAX_PERIOD)
}

/// Wilder RSI（新口径）：`closes.len() <= period -> None`；
/// `avgG == 0 && avgL == 0 -> 50`；`avgL == 0 -> 100`；`avgG == 0 -> 0`。
pub fn wilder_rsi(closes: &[f64], period: usize) -> Option<f64> {
    if period == 0 || closes.len() <= period || closes.is_empty() {
        return None;
    }
    let mut avg_g = 0.0f64;
    let mut avg_l = 0.0f64;
    for i in 1..=period {
        let d = closes[i] - closes[i - 1];
        if !d.is_finite() {
            return None;
        }
        if d > 0.0 {
            avg_g += d;
        } else {
            avg_l -= d;
        }
    }
    avg_g /= period as f64;
    avg_l /= period as f64;
    for j in (period + 1)..closes.len() {
        let d = closes[j] - closes[j - 1];
        if !d.is_finite() {
            return None;
        }
        let g = if d > 0.0 { d } else { 0.0 };
        let l = if d < 0.0 { -d } else { 0.0 };
        avg_g = (avg_g * (period as f64 - 1.0) + g) / period as f64;
        avg_l = (avg_l * (period as f64 - 1.0) + l) / period as f64;
    }
    if avg_g == 0.0 && avg_l == 0.0 {
        Some(50.0)
    } else if avg_l == 0.0 {
        Some(100.0)
    } else if avg_g == 0.0 {
        Some(0.0)
    } else {
        Some(100.0 - 100.0 / (1.0 + avg_g / avg_l))
    }
}

fn push_capped(buf: &mut Vec<f64>, value: f64, cap: usize) {
    if buf.len() >= cap {
        let cut = buf.len() + 1 - cap;
        buf.drain(0..cut);
    }
    buf.push(value);
}

fn mean_last(values: &[f64], n: usize) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let take = n.min(values.len());
    let slice = &values[values.len() - take..];
    let sum: f64 = slice.iter().sum();
    if slice.iter().any(|v| !v.is_finite()) {
        return None;
    }
    Some(sum / take as f64)
}

/// 某点位全部 RSI/量能/背离因子快照（None → 条件求值注入 Null fail-closed）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RsiFactorSnapshot {
    pub rsi_block2: Option<f64>,
    pub rsi_block6: Option<f64>,
    pub rsi_block20: Option<f64>,
    pub rsi_block50: Option<f64>,
    pub rsi_life: Option<f64>,
    pub rsi_life_prev: Option<f64>,
    pub rsi_life_delta: Option<f64>,
    pub rsi_life_period: Option<f64>,
    pub rsi_life_bull_div: Option<f64>,
    pub rsi_life_bear_div: Option<f64>,
    pub price_vs_prev_block_close_pct: Option<f64>,
    pub block_vol_shrink_pct: Option<f64>,
    pub block_vol_ma3_bnb: Option<f64>,
    pub block_vol_last_bnb: Option<f64>,
    /// 真双波谷底背离（0/1；无锚/样本不足 → None fail-closed）。
    pub rsi_swing_bull_div: Option<f64>,
    /// 真双波峰顶背离（0/1；无锚/样本不足 → None fail-closed）。
    pub rsi_swing_bear_div: Option<f64>,
    /// 当块下影收回率 ∈ [0,1]：`(close - low)/(high - low)`；块内振幅 <0.5% → 0.5。
    pub cur_blk_recovery_ratio: Option<f64>,
    /// ZigZag（15%）已完成的「High→Low」回调折返次数（Low 确认=自低点反弹 ≥15%）。
    pub zigzag_reversal_count: Option<f64>,
    /// ZigZag（15%）完整折返周期次数（High→Low→后续 High）。
    pub zigzag_cycle_count: Option<f64>,
    /// 上述折返周期中后续 High 创新高的次数。
    pub zigzag_cycle_new_high_count: Option<f64>,
    /// 已完成 High→Low 回调的最大深度（%）。
    pub zigzag_max_pullback_pct: Option<f64>,
    /// 当前价相对「买入后持仓期最低价」的上行幅度（%，正数）：
    /// `(currentPrice - lowestPriceSinceBuy) / lowestPriceSinceBuy * 100`。
    /// 持仓期最低价含买入价（未跌破买入价时恒等于 profitPercent）；
    /// 由 FA `rsi_factors` 从持仓状态填充，非持仓/无有效价 → None（null fail-closed）。
    pub rebound_from_buy_low_pct: Option<f64>,
    /// 买入点位最邻近的下跌腿内任意 ≤3 秒窗的最大跌幅 %（口径=FA `trend_cognition::
    /// nearest_fall_leg_max_drop3s_pct`；上升腿时取上一段已确认下跌腿，下跌腿时取当前
    /// 下跌腿；无下跌腿 → None fail-closed）。由 FA `rsi_factors` 从 `_rel_price_trend`
    /// 摆动结构填充（不扩 490 键集）。
    pub nearest_fall_leg_max_drop3s_pct: Option<f64>,
    /// famous 近 30s 卖出额（BNB，as-of 最近 tick）；由 FA `rsi_factors` 从
    /// `_famous_sell_events` 填充（不扩 490 键集），无数据 → None。
    pub recent_famous_sell_30s_bnb: Option<f64>,
    /// 买入前最高可靠价出现时的代币年龄（秒，as-of）= `(highestPriceAt - createdAtMs)/1000`；
    /// 由 FA `rsi_factors` 从 TokenState 填充（不扩 490 键集），缺时间/无高点 → None。
    pub token_age_at_highest_price_sec: Option<f64>,
    /// 峰后买入额占峰后总成交额比（%）= 峰后买入额 ÷ 峰后总成交额 × 100；
    /// 由 FA `rsi_factors` 从 TokenState 填充（不扩 490 键集），峰后无成交 → None。
    pub post_peak_buy_share_pct: Option<f64>,
    /// 峰后买入强度（%）= 峰后逐秒买入额（有买入秒）中位数 ÷ 峰值秒总成交额 × 100；
    /// 同 postPeakLiqPct 买入侧口径；由 FA `rsi_factors` 填充，缺证据 → None。
    pub post_peak_buy_intensity_pct: Option<f64>,
    /// 最近 60s 可靠价序列「最大跌幅下行腿」的峰→谷跌幅（%，负数；0=无下行腿；
    /// 缺证据 → None）；由 FA `rsi_factors` 从 `_rel_price_trend` 填充（小反弹不计入）。
    pub recent_down_leg_drop_pct: Option<f64>,
    /// 最近下行腿峰→谷耗时（秒；0=无下行腿；缺证据 → None）。
    pub recent_down_leg_sec: Option<f64>,
    /// 最近下行腿平均跌速（%/秒 = 跌幅% ÷ 耗时秒，负数；小反弹不计入）。
    pub recent_down_leg_speed_pct_per_sec: Option<f64>,
    /// 最近下行腿谷底距 now 秒数（as-of；无下行腿/缺证据 → None；小反弹不清零）。
    pub sec_since_recent_down_leg_trough: Option<f64>,
    /// 最近 30s 内「纯卖小额捆绑砸盘块」数量（合格块：卖方钱包 ≥10、逐钱包卖额
    /// 中位 ≤0.25 BNB、块买入 ≤0.05 BNB、块卖方合计 ≥0.8 BNB；0=无；缺证据 → None）。
    pub pure_sell_bundle_block_count_30s: Option<f64>,
    /// 最近一个合格「纯卖小额捆绑砸盘块」距 now 秒数（as-of；从未出现/已滑出保留窗 → None）。
    pub sec_since_pure_sell_bundle_block: Option<f64>,
    /// 最近 60s 最大跌幅下跌腿（峰→谷区间）内「≥4 钱包小额捆绑卖出块」数量（0=无；
    /// 无下跌腿 → 0；缺证据 → None；as-of；P49 C 口径门控用）。
    pub down_leg_small_sell_bundle_block_count: Option<f64>,
    /// 买入成交时刻锁存的 `rsiLife`（低位买入上下文；未持仓/未锁存 → None）。
    pub entry_rsi_life: Option<f64>,
    /// 买入成交时刻锁存的 `drawdownFromHighest`（%，负数；未持仓/未锁存 → None）。
    pub entry_drawdown_from_highest: Option<f64>,
    /// 买入前任意 5 秒窗内最大跌幅（%，as-of，与 FA `max10sDropPct` 同算法仅窗口 5s）：
    /// 每个可靠价 tick 取「前 5 秒内最高可靠价 → 当前价」跌幅，全历史取最大；
    /// 无可靠价 tick → None（条件裸比较 fail-closed）。
    pub max5s_drop_pct: Option<f64>,
    /// 最近 12 笔成交（含买卖）中的去重买方里「系统首次见到 ≤1 天」的钱包数（0=无；as-of）。
    pub tail12_new_wallet_1d: Option<f64>,
    /// 最近 4 秒内买入的去重买方里「系统首次见到 ≤1 天」的钱包数（0=无；as-of）。
    pub tail4s_new_wallet_1d: Option<f64>,
    /// 最近 12 笔成交中 new-wallet（系统首见 ≤1 天）买入 BNB ÷ 全部买方 BNB × 100（%）；无买入→None。
    pub tail12_new_wallet_share_bnb_pct: Option<f64>,
    /// 峰后（最高可靠价之后）famous 买入笔数 / 买入额（BNB）；峰后无买入=0。
    pub famous_post_peak_buy_n: Option<f64>,
    pub famous_post_peak_buy_bnb: Option<f64>,
    /// 峰后（最高可靠价之后）聪明钱买入笔数 / 买入额（BNB）；峰后无买入=0。
    pub smart_post_peak_buy_n: Option<f64>,
    pub smart_post_peak_buy_bnb: Option<f64>,
}

impl RsiFactorSnapshot {
    /// RSI/量能/背离合成键 + ZigZag 结构合成键（与注入顺序一致）。
    pub fn pairs(&self) -> [(&'static str, Option<f64>); 40] {
        [
            ("rsiBlock2", self.rsi_block2),
            ("rsiBlock6", self.rsi_block6),
            ("rsiBlock20", self.rsi_block20),
            ("rsiBlock50", self.rsi_block50),
            ("rsiLife", self.rsi_life),
            ("rsiLifePrev", self.rsi_life_prev),
            ("rsiLifeDelta", self.rsi_life_delta),
            ("rsiLifePeriod", self.rsi_life_period),
            ("rsiLifeBullDiv", self.rsi_life_bull_div),
            ("rsiLifeBearDiv", self.rsi_life_bear_div),
            ("priceVsPrevBlockClosePct", self.price_vs_prev_block_close_pct),
            ("blockVolShrinkPct", self.block_vol_shrink_pct),
            ("blockVolMa3Bnb", self.block_vol_ma3_bnb),
            ("blockVolLastBnb", self.block_vol_last_bnb),
            ("rsiSwingBullDiv", self.rsi_swing_bull_div),
            ("rsiSwingBearDiv", self.rsi_swing_bear_div),
            ("curBlkRecoveryRatio", self.cur_blk_recovery_ratio),
            ("zigzagReversalCount", self.zigzag_reversal_count),
            ("zigzagCycleCount", self.zigzag_cycle_count),
            ("zigzagCycleNewHighCount", self.zigzag_cycle_new_high_count),
            ("zigzagMaxPullbackPct", self.zigzag_max_pullback_pct),
            ("reboundFromBuyLowPct", self.rebound_from_buy_low_pct),
            (
                "nearestFallLegMaxDrop3sPct",
                self.nearest_fall_leg_max_drop3s_pct,
            ),
            ("recentDownLegDropPct", self.recent_down_leg_drop_pct),
            ("recentDownLegSec", self.recent_down_leg_sec),
            (
                "recentDownLegSpeedPctPerSec",
                self.recent_down_leg_speed_pct_per_sec,
            ),
            (
                "secSinceRecentDownLegTrough",
                self.sec_since_recent_down_leg_trough,
            ),
            (
                "pureSellBundleBlockCount30s",
                self.pure_sell_bundle_block_count_30s,
            ),
            (
                "secSincePureSellBundleBlock",
                self.sec_since_pure_sell_bundle_block,
            ),
            (
                "downLegSmallSellBundleBlockCount",
                self.down_leg_small_sell_bundle_block_count,
            ),
            ("entryRsiLife", self.entry_rsi_life),
            ("entryDrawdownFromHighest", self.entry_drawdown_from_highest),
            ("max5sDropPct", self.max5s_drop_pct),
            ("tail12NewWallet1d", self.tail12_new_wallet_1d),
            ("tail4sNewWallet1d", self.tail4s_new_wallet_1d),
            ("famousPostPeakBuyN", self.famous_post_peak_buy_n),
            ("famousPostPeakBuyBnb", self.famous_post_peak_buy_bnb),
            ("smartPostPeakBuyN", self.smart_post_peak_buy_n),
            ("smartPostPeakBuyBnb", self.smart_post_peak_buy_bnb),
            ("tail12NewWalletShareBnbPct", self.tail12_new_wallet_share_bnb_pct),
        ]
    }
}

/// 每代币 RSI 状态：由 FA `process_tick` 的可靠价格分支持续喂入。
/// 单周期增量 Wilder 状态（O(1) 递推，不受 64 块滑窗截断影响）。
#[derive(Debug, Clone, Copy, Default)]
struct WilderAcc {
    avg_g: f64,
    avg_l: f64,
}

fn rsi_from_avgs(avg_g: f64, avg_l: f64) -> f64 {
    if avg_g == 0.0 && avg_l == 0.0 {
        50.0
    } else if avg_l == 0.0 {
        100.0
    } else if avg_g == 0.0 {
        0.0
    } else {
        100.0 - 100.0 / (1.0 + avg_g / avg_l)
    }
}

/// 波段扭转确认阈值（%）：自极值反弹/回落 ≥ 该比例视为该极值已确认。
const SWING_REVERSAL_PCT: f64 = 5.0;
/// 双波谷/波峰背离的块距范围（交易块）。
const SWING_DIV_MIN_GAP_BLOCKS: i64 = 2;
const SWING_DIV_MAX_GAP_BLOCKS: i64 = 25;
const SWING_BULL_DIV_RSI_DELTA: f64 = 3.0;
const SWING_BEAR_DIV_RSI_DELTA: f64 = 4.0;
/// 当块振幅低于该比例时 `curBlkRecoveryRatio` 退化中性 0.5。
const CUR_BLK_MIN_RANGE_RATIO: f64 = 0.005;

#[derive(Debug, Clone, Copy)]
struct SwingTrack {
    seq: i64,
    price: f64,
    rsi20: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
struct SwingAnchor {
    seq: i64,
    price: f64,
    rsi20: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct RsiTracker {
    /// 当前可靠 tick 所在块号（None = 尚无可靠价）。
    cur_block: Option<i64>,
    /// 当前块最新可靠收盘价。
    cur_close: Option<f64>,
    /// 当前块内可靠 tick 最高/最低价（块内下影收回率用）。
    cur_high: Option<f64>,
    cur_low: Option<f64>,
    /// 当前块可靠 tick 成交额累计（BNB）。
    cur_vol_bnb: f64,
    /// 已收盘的「时间块」收盘价序列（空块用前收顺延，固定块 RSI 用）。
    time_closes: Vec<f64>,
    /// 已收盘的「交易块」收盘价序列（空块不推进；量能/前收/波段极值用，容量 64）。
    traded_closes: Vec<f64>,
    /// 已收盘交易块的成交额（与 `traded_closes` 对齐）。
    closed_vols: Vec<f64>,
    /// 累计有交易块数（含当前块）。
    total_traded_blocks: i64,
    /// 已收盘交易块序号（单调递增，不受 64 块截断影响）。
    closed_seq: i64,
    /// 各周期（2..=50）增量 Wilder 状态；索引=周期。
    wild: Vec<Option<WilderAcc>>,
    /// 5% ZigZag 波段极值槽：当前低点/高点候选 + 最近一次已确认波谷/波峰。
    low_track: Option<SwingTrack>,
    last_confirmed_low: Option<SwingAnchor>,
    high_track: Option<SwingTrack>,
    last_confirmed_high: Option<SwingAnchor>,
    /// 15% ZigZag 折返结构（逐笔可靠价；合成因子）。
    zigzag: ZigzagTracker,
}

impl RsiTracker {
    /// 喂入一笔可靠价格 tick（FA priceReliable 分支调用）。
    pub fn on_reliable_tick(
        &mut self,
        price_bnb: f64,
        volume_bnb: f64,
        block_number: Option<i64>,
        ts_ms: f64,
    ) {
        if !price_bnb.is_finite() || price_bnb <= 0.0 {
            return;
        }
        let vol = if volume_bnb.is_finite() && volume_bnb > 0.0 {
            volume_bnb
        } else {
            0.0
        };
        let bn = block_number.unwrap_or_else(|| {
            // 缺 block_number 的测试/异常行：按协议出环节拍 450ms 合成块号，
            // 至少保证同块多笔合并、跨块推进语义可用。
            let ts = if ts_ms.is_finite() { ts_ms } else { 0.0 };
            (ts / 450.0).floor() as i64
        });
        // ZigZag 结构逐笔可靠价推进（逐 tick，不是块收盘；旧块迟到行不喂）。
        let zigzag_feed = match self.cur_block {
            Some(cur) => bn >= cur,
            None => true,
        };
        if zigzag_feed {
            self.zigzag.on_price_tick(price_bnb);
        }
        match self.cur_block {
            None => {
                self.cur_block = Some(bn);
                self.cur_close = Some(price_bnb);
                self.cur_high = Some(price_bnb);
                self.cur_low = Some(price_bnb);
                self.cur_vol_bnb = vol;
                self.total_traded_blocks += 1;
            }
            Some(cur) if bn == cur => {
                self.cur_close = Some(price_bnb);
                self.cur_high = Some(self.cur_high.map_or(price_bnb, |h| h.max(price_bnb)));
                self.cur_low = Some(self.cur_low.map_or(price_bnb, |l| l.min(price_bnb)));
                self.cur_vol_bnb += vol;
            }
            Some(cur) if bn < cur => {
                // 旧块迟到行（可靠路径通常已被 chainLate 拦截）：保持现态不污染序列。
            }
            Some(cur) => {
                let close = self.cur_close.unwrap_or(price_bnb);
                let cur_vol = self.cur_vol_bnb;
                // 1. 关闭交易块（空块不推进交易块序列）+ 增量 Wilder 状态/波段极值推进
                self.close_traded_block(close, cur_vol);
                // 2. 关闭当前交易块对应的那个时间块，并补空时间块（前收顺延）
                push_capped(&mut self.time_closes, close, RSI_HISTORY_CAP);
                let gap = bn.saturating_sub(cur).saturating_sub(1);
                if gap > 0 {
                    let gap_usize = gap as usize;
                    if gap_usize >= RSI_HISTORY_CAP {
                        self.time_closes.clear();
                        self.time_closes.resize(RSI_HISTORY_CAP, close);
                    } else {
                        for _ in 0..gap_usize {
                            push_capped(&mut self.time_closes, close, RSI_HISTORY_CAP);
                        }
                    }
                }
                // 3. 开启新块
                self.cur_block = Some(bn);
                self.cur_close = Some(price_bnb);
                self.cur_high = Some(price_bnb);
                self.cur_low = Some(price_bnb);
                self.cur_vol_bnb = vol;
                self.total_traded_blocks += 1;
            }
        }
    }

    /// 收盘一个交易块：写滑窗缓冲 + 推进 2..=50 各周期增量 Wilder 状态 + 波段极值。
    fn close_traded_block(&mut self, close: f64, vol: f64) {
        push_capped(&mut self.traded_closes, close, RSI_HISTORY_CAP);
        push_capped(&mut self.closed_vols, vol, RSI_HISTORY_CAP);
        self.closed_seq += 1;
        if self.wild.len() != LIFECYCLE_RSI_MAX_PERIOD + 1 {
            self.wild = vec![None; LIFECYCLE_RSI_MAX_PERIOD + 1];
        }
        let len = self.traded_closes.len();
        for p in LIFECYCLE_RSI_MIN_PERIOD..=LIFECYCLE_RSI_MAX_PERIOD {
            let pf = p as f64;
            if len == p + 1 {
                // 首次凑满 p+1 个收盘价：SMA 种子（deltas 1..=p；此时滑窗尚未截断）。
                let mut g = 0.0f64;
                let mut l = 0.0f64;
                for i in 1..=p {
                    let d = self.traded_closes[i] - self.traded_closes[i - 1];
                    if d > 0.0 {
                        g += d;
                    } else {
                        l -= d;
                    }
                }
                self.wild[p] = Some(WilderAcc {
                    avg_g: g / pf,
                    avg_l: l / pf,
                });
            } else if len > p + 1 {
                let d = self.traded_closes[len - 1] - self.traded_closes[len - 2];
                if let Some(acc) = self.wild[p].as_mut() {
                    let g = if d > 0.0 { d } else { 0.0 };
                    let l = if d < 0.0 { -d } else { 0.0 };
                    acc.avg_g = (acc.avg_g * (pf - 1.0) + g) / pf;
                    acc.avg_l = (acc.avg_l * (pf - 1.0) + l) / pf;
                }
            }
        }
        let rsi20 = self.closed_rsi(FIXED_RSI_PERIODS[2]);
        let seq = self.closed_seq;
        self.update_swings(close, seq, rsi20);
    }

    fn update_swings(&mut self, close: f64, seq: i64, rsi20: Option<f64>) {
        // 波谷：跟踪当前最低点；自最低点反弹 ≥5% → 确认该波谷。
        match self.low_track {
            None => {
                self.low_track = Some(SwingTrack { seq, price: close, rsi20 });
            }
            Some(mut t) => {
                if close < t.price {
                    t.price = close;
                    t.seq = seq;
                    t.rsi20 = rsi20;
                    self.low_track = Some(t);
                } else if close >= t.price * (1.0 + SWING_REVERSAL_PCT / 100.0) {
                    self.last_confirmed_low = Some(SwingAnchor {
                        seq: t.seq,
                        price: t.price,
                        rsi20: t.rsi20,
                    });
                    self.low_track = None;
                }
            }
        }
        // 波峰：对称，自最高点回落 ≥5% → 确认该波峰。
        match self.high_track {
            None => {
                self.high_track = Some(SwingTrack { seq, price: close, rsi20 });
            }
            Some(mut t) => {
                if close > t.price {
                    t.price = close;
                    t.seq = seq;
                    t.rsi20 = rsi20;
                    self.high_track = Some(t);
                } else if close <= t.price * (1.0 - SWING_REVERSAL_PCT / 100.0) {
                    self.last_confirmed_high = Some(SwingAnchor {
                        seq: t.seq,
                        price: t.price,
                        rsi20: t.rsi20,
                    });
                    self.high_track = None;
                }
            }
        }
    }

    /// 已收盘交易块序列在周期 `period` 下的 RSI（同周期、无 64 块截断漂移）；
    /// 样本不足（收盘价数 ≤ period）→ None。
    fn closed_rsi(&self, period: usize) -> Option<f64> {
        if period < LIFECYCLE_RSI_MIN_PERIOD || period > LIFECYCLE_RSI_MAX_PERIOD {
            return None;
        }
        if self.traded_closes.len() <= period {
            return None;
        }
        self.wild
            .get(period)
            .and_then(|a| *a)
            .map(|acc| rsi_from_avgs(acc.avg_g, acc.avg_l))
    }

    /// 当前点位 RSI（已收盘序列 + 当前未收盘价 `cur`；None=当前无价 → 只用收盘序列）。
    /// 口径与 `wilder_rsi(traded_closes + cur, period)` 逐位一致，但底层为增量状态。
    fn live_rsi(&self, period: usize, cur: Option<f64>) -> Option<f64> {
        if period < LIFECYCLE_RSI_MIN_PERIOD || period > LIFECYCLE_RSI_MAX_PERIOD {
            return None;
        }
        let len = self.traded_closes.len();
        let c = match cur {
            None => return self.closed_rsi(period),
            Some(c) => c,
        };
        if !c.is_finite() {
            return None;
        }
        let pf = period as f64;
        if len < period {
            return None;
        }
        if len == period {
            // 序列 = closed[0..len] + cur（len+1 点恰好够 1 个周期）：SMA 种子含 cur。
            let mut g = 0.0f64;
            let mut l = 0.0f64;
            for i in 1..len {
                let d = self.traded_closes[i] - self.traded_closes[i - 1];
                if d > 0.0 {
                    g += d;
                } else {
                    l -= d;
                }
            }
            let d = c - self.traded_closes[len - 1];
            if d > 0.0 {
                g += d;
            } else {
                l -= d;
            }
            return Some(rsi_from_avgs(g / pf, l / pf));
        }
        let acc = (*self.wild.get(period)?)?;
        let d = c - self.traded_closes[len - 1];
        let g = if d > 0.0 { d } else { 0.0 };
        let l = if d < 0.0 { -d } else { 0.0 };
        let avg_g = (acc.avg_g * (pf - 1.0) + g) / pf;
        let avg_l = (acc.avg_l * (pf - 1.0) + l) / pf;
        Some(rsi_from_avgs(avg_g, avg_l))
    }

    pub fn current_block(&self) -> Option<i64> {
        self.cur_block
    }

    pub fn current_price(&self) -> Option<f64> {
        self.cur_close
    }

    pub fn traded_block_count(&self) -> i64 {
        self.total_traded_blocks
    }

    fn series_with_current(closed: &[f64], current: Option<f64>) -> Vec<f64> {
        let mut out = Vec::with_capacity(closed.len() + usize::from(current.is_some()));
        out.extend_from_slice(closed);
        if let Some(c) = current {
            out.push(c);
        }
        out
    }

    /// 当前点位快照（条件求值/图表共用）。
    pub fn snapshot(&self) -> RsiFactorSnapshot {
        let cur = self.cur_close;
        let time_series = Self::series_with_current(&self.time_closes, cur);
        let fixed = |p: usize| wilder_rsi(&time_series, p);
        let period = lifecycle_rsi_period(self.total_traded_blocks);
        let rsi_life = self.live_rsi(period, cur);
        // 同周期前值：上一已收盘交易块在**当前周期**下的 RSI（消除周期阶跃伪背离；
        // 同周期下当前价低于上收价时 rsiLife < rsiLifePrev 恒成立）。
        let rsi_life_prev = self.closed_rsi(period);
        let rsi_life_delta = match (rsi_life, rsi_life_prev) {
            (Some(a), Some(b)) => Some(a - b),
            _ => None,
        };
        let prev_close = self.traded_closes.last().copied();
        let price_vs_prev = match (cur, prev_close) {
            (Some(c), Some(p)) if p > 0.0 && c.is_finite() && p.is_finite() => {
                Some((c / p - 1.0) * 100.0)
            }
            _ => None,
        };
        let (bull_div, bear_div) = match (rsi_life, rsi_life_prev, price_vs_prev) {
            (Some(rl), Some(rp), Some(pv)) => (
                Some(if rl > rp && pv < 0.0 { 1.0 } else { 0.0 }),
                Some(if rl < rp && pv > 0.0 { 1.0 } else { 0.0 }),
            ),
            _ => (None, None),
        };
        // 真波段背离（对照两个被 ≥5% 反弹/回落隔开的极值；同周期 RSI20 比较）。
        let cur_seq = self.closed_seq + i64::from(self.cur_block.is_some());
        let rsi20_now = self.live_rsi(FIXED_RSI_PERIODS[2], cur);
        let swing_bull = match (self.last_confirmed_low, cur, rsi20_now, rsi_life) {
            (Some(a), Some(c), Some(r20), Some(rl)) => {
                let gap = cur_seq - a.seq;
                let ok = gap >= SWING_DIV_MIN_GAP_BLOCKS
                    && gap <= SWING_DIV_MAX_GAP_BLOCKS
                    && c >= a.price * 0.92
                    && c <= a.price * 1.03
                    && matches!(a.rsi20, Some(base) if r20 >= base + SWING_BULL_DIV_RSI_DELTA)
                    && rl <= 45.0;
                Some(if ok { 1.0 } else { 0.0 })
            }
            _ => None,
        };
        let swing_bear = match (self.last_confirmed_high, cur, rsi20_now, rsi_life) {
            (Some(a), Some(c), Some(r20), Some(rl)) => {
                let gap = cur_seq - a.seq;
                let ok = gap >= SWING_DIV_MIN_GAP_BLOCKS
                    && gap <= SWING_DIV_MAX_GAP_BLOCKS
                    && c >= a.price * 0.98
                    && matches!(a.rsi20, Some(base) if r20 <= base - SWING_BEAR_DIV_RSI_DELTA)
                    && rl >= 58.0;
                Some(if ok { 1.0 } else { 0.0 })
            }
            _ => None,
        };
        let cur_blk_recovery_ratio = match (self.cur_close, self.cur_high, self.cur_low) {
            (Some(c), Some(h), Some(l)) if l > 0.0 && c.is_finite() && h.is_finite() && l.is_finite() => {
                if (h - l) / l >= CUR_BLK_MIN_RANGE_RATIO {
                    Some(((c - l) / (h - l)).clamp(0.0, 1.0))
                } else {
                    Some(0.5)
                }
            }
            _ => None,
        };
        let block_vol_shrink_pct = if self.closed_vols.len() >= 4 {
            let len = self.closed_vols.len();
            let recent = mean_last(&self.closed_vols, 3);
            let older = &self.closed_vols[..len - 3];
            let base = mean_last(older, 5);
            match (recent, base) {
                (Some(r), Some(b)) if b > 0.0 => Some(r / b * 100.0),
                _ => None,
            }
        } else {
            None
        };
        RsiFactorSnapshot {
            rsi_block2: fixed(FIXED_RSI_PERIODS[0]),
            rsi_block6: fixed(FIXED_RSI_PERIODS[1]),
            rsi_block20: fixed(FIXED_RSI_PERIODS[2]),
            rsi_block50: fixed(FIXED_RSI_PERIODS[3]),
            rsi_life,
            rsi_life_prev,
            rsi_life_delta,
            rsi_life_period: if self.total_traded_blocks > 0 {
                Some(period as f64)
            } else {
                None
            },
            rsi_life_bull_div: bull_div,
            rsi_life_bear_div: bear_div,
            price_vs_prev_block_close_pct: price_vs_prev,
            block_vol_shrink_pct,
            block_vol_ma3_bnb: mean_last(&self.closed_vols, 3),
            block_vol_last_bnb: self.closed_vols.last().copied(),
            rsi_swing_bull_div: swing_bull,
            rsi_swing_bear_div: swing_bear,
            cur_blk_recovery_ratio,
            zigzag_reversal_count: self
                .zigzag
                .seen()
                .then(|| self.zigzag.reversal_count() as f64),
            zigzag_cycle_count: self.zigzag.seen().then(|| self.zigzag.cycle_count() as f64),
            zigzag_cycle_new_high_count: self
                .zigzag
                .seen()
                .then(|| self.zigzag.cycle_new_high_count() as f64),
            zigzag_max_pullback_pct: self
                .zigzag
                .seen()
                .then(|| self.zigzag.max_pullback_pct()),
            rebound_from_buy_low_pct: None,
            nearest_fall_leg_max_drop3s_pct: None,
            recent_famous_sell_30s_bnb: None,
            token_age_at_highest_price_sec: None,
            post_peak_buy_share_pct: None,
            post_peak_buy_intensity_pct: None,
            recent_down_leg_drop_pct: None,
            recent_down_leg_sec: None,
            recent_down_leg_speed_pct_per_sec: None,
            sec_since_recent_down_leg_trough: None,
            pure_sell_bundle_block_count_30s: None,
            sec_since_pure_sell_bundle_block: None,
            down_leg_small_sell_bundle_block_count: None,
            entry_rsi_life: None,
            entry_drawdown_from_highest: None,
            max5s_drop_pct: None,
            tail12_new_wallet_1d: None,
            tail4s_new_wallet_1d: None,
            famous_post_peak_buy_n: None,
            famous_post_peak_buy_bnb: None,
            smart_post_peak_buy_n: None,
            smart_post_peak_buy_bnb: None,
            tail12_new_wallet_share_bnb_pct: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn period_formula_matches_design_anchors() {
        assert_eq!(lifecycle_rsi_period(0), 2);
        assert_eq!(lifecycle_rsi_period(1), 2);
        assert_eq!(lifecycle_rsi_period(3), 2); // 1.5*sqrt(3)=2.59 -> 2 (3>2 有效)
        assert_eq!(lifecycle_rsi_period(4), 3);
        assert_eq!(lifecycle_rsi_period(16), 6);
        assert_eq!(lifecycle_rsi_period(100), 15);
        assert_eq!(lifecycle_rsi_period(178), 20);
        assert_eq!(lifecycle_rsi_period(400), 30);
        assert_eq!(lifecycle_rsi_period(1112), 50);
        assert_eq!(lifecycle_rsi_period(100_000), 50);
    }

    #[test]
    fn wilder_rsi_basic_and_flat_neutral() {
        // 连续上涨无下跌 -> 100
        assert_eq!(wilder_rsi(&[1.0, 2.0, 3.0, 4.0], 2), Some(100.0));
        // 连续下跌无上涨 -> 0
        assert_eq!(wilder_rsi(&[4.0, 3.0, 2.0, 1.0], 2), Some(0.0));
        // 全平 -> 50（新口径，区别于旧 rsi 的 100）
        assert_eq!(wilder_rsi(&[5.0, 5.0, 5.0, 5.0], 2), Some(50.0));
        // 样本不足 fail-closed
        assert_eq!(wilder_rsi(&[1.0, 2.0], 2), None);
        // 经典序列手算：period=2，涨2、跌1：avgG=1, avgL=0.5 -> 100-100/(1+2)=66.666...
        let v = wilder_rsi(&[10.0, 12.0, 11.0], 2).unwrap();
        assert!((v - 200.0 / 3.0).abs() < 1e-12);
    }

    /// 独立全长重算参考（无 64 块截断），用于对拍增量 Wilder 状态机。
    fn full_history_rsi(closes: &[f64], period: usize) -> Option<f64> {
        wilder_rsi(closes, period)
    }

    #[test]
    fn incremental_wilder_matches_full_history_wilder_rsi() {
        // 确定性伪随机游走 200 个交易块（远超 64 块滑窗容量）。
        let mut t = RsiTracker::default();
        let mut p: f64 = 10.0;
        let mut closes: Vec<f64> = Vec::new();
        let mut cur: f64 = 0.0;
        for i in 0..200i64 {
            // 确定性锯齿+趋势
            let step = if i % 7 < 3 { 1.0 + ((i * 13) % 5) as f64 * 0.1 } else { -1.0 - ((i * 7) % 4) as f64 * 0.1 };
            p = (p * (1.0 + step / 100.0)).max(0.01);
            cur = p;
            let bn = 1000 + i;
            if i == 0 {
                t.on_reliable_tick(p, 1.0, Some(bn), i as f64 * 450.0);
            } else {
                // 新块 → 上一块收盘进入 closes
                closes.push(t.current_price().unwrap());
                t.on_reliable_tick(p, 1.0, Some(bn), i as f64 * 450.0);
            }
            let snap = t.snapshot();
            for &per in &[2usize, 6, 20, 50] {
                // closed_rsi 与全长 wilder_rsi(closes, per) 一致
                let expect_closed = full_history_rsi(&closes, per);
                let got_closed = t.closed_rsi(per);
                match (expect_closed, got_closed) {
                    (None, None) => {}
                    (Some(a), Some(b)) => {
                        assert!((a - b).abs() < 1e-9, "closed period={per} i={i} expect={a} got={b}");
                    }
                    other => panic!("closed period={per} i={i} mismatch {other:?}"),
                }
            }
            // rsi_life = wilder_rsi(closes + cur, P(N)) —— 含当前未收盘价
            let period = lifecycle_rsi_period(t.traded_block_count());
            let mut series = closes.clone();
            series.push(cur);
            let expect_life = full_history_rsi(&series, period);
            match (expect_life, snap.rsi_life) {
                (None, None) => {}
                (Some(a), Some(b)) => {
                    assert!((a - b).abs() < 1e-9, "life i={i} expect={a} got={b}");
                }
                other => panic!("life i={i} mismatch {other:?}"),
            }
            // 同周期前值 = closed_rsi(period)
            match (t.closed_rsi(period), snap.rsi_life_prev) {
                (None, None) => {}
                (Some(a), Some(b)) => assert!((a - b).abs() < 1e-12),
                other => panic!("prev i={i} mismatch {other:?}"),
            }
        }
    }

    #[test]
    fn same_period_prev_kills_fake_single_block_divergence() {
        // 数学不变量：同周期下当前价低于上收价时 rsi_life < rsi_life_prev 恒成立，
        // 「价跌 RSI 升」伪背离不再出现（旧口径因周期阶跃/64 块截断偶发触发）。
        let mut t = RsiTracker::default();
        let mut p: f64 = 5.0;
        let mut saw_down_tick = 0usize;
        let mut saw_strict_down = 0usize;
        for i in 0..120i64 {
            let trend = if i % 11 < 6 { 0.8 } else { -0.9 };
            let noise = (((i * 37) % 9) as f64 - 4.0) * 0.05;
            p = (p * (1.0 + (trend + noise) / 100.0)).max(0.001);
            t.on_reliable_tick(p, 1.0, Some(5000 + i), i as f64 * 450.0);
            let snap = t.snapshot();
            if let (Some(pv), Some(rl), Some(rp)) =
                (snap.price_vs_prev_block_close_pct, snap.rsi_life, snap.rsi_life_prev)
            {
                if pv < 0.0 {
                    saw_down_tick += 1;
                    assert!(rl <= rp, "i={i} pv={pv} rl={rl} rp={rp}");
                    if rl < rp {
                        saw_strict_down += 1;
                    }
                    assert_eq!(snap.rsi_life_bull_div, Some(0.0));
                } else if pv > 0.0 {
                    assert!(rl >= rp, "i={i} pv={pv} rl={rl} rp={rp}");
                    assert_eq!(snap.rsi_life_bear_div, Some(0.0));
                }
            }
        }
        assert!(saw_down_tick > 10);
        assert!(saw_strict_down > 5, "strict={saw_strict_down}");
    }

    #[test]
    fn cur_blk_recovery_ratio_tracks_intrablock_range() {
        let mut t = RsiTracker::default();
        t.on_reliable_tick(10.0, 1.0, Some(1), 0.0);
        t.on_reliable_tick(8.0, 1.0, Some(1), 100.0);
        t.on_reliable_tick(9.0, 1.0, Some(1), 200.0);
        let snap = t.snapshot();
        // high=10 low=8 close=9 → 0.5；振幅 25% ≥ 0.5%
        assert!((snap.cur_blk_recovery_ratio.unwrap() - 0.5).abs() < 1e-12);
        // 下一块：振幅 < 0.5% → 退化中性 0.5
        t.on_reliable_tick(9.0, 1.0, Some(2), 450.0);
        t.on_reliable_tick(9.01, 1.0, Some(2), 500.0);
        let snap2 = t.snapshot();
        assert_eq!(snap2.cur_blk_recovery_ratio, Some(0.5));
        // 收在块内低位 → 0
        t.on_reliable_tick(9.0, 1.0, Some(3), 900.0);
        t.on_reliable_tick(10.0, 1.0, Some(3), 950.0);
        t.on_reliable_tick(9.0, 1.0, Some(3), 1000.0);
        let snap3 = t.snapshot();
        assert_eq!(snap3.cur_blk_recovery_ratio, Some(0.0));
    }

    #[test]
    fn swing_anchors_confirm_and_swing_bull_div_requires_two_troughs() {
        // 先 25 块稳定/微升（攒够 rsi20 平滑窗口），再砸出一个波谷 → 反弹 ≥5% 确认波谷
        // → 二次回探前低附近但跌速放缓（RSI20 高于前波谷）→ rsiSwingBullDiv=1。
        let mut t = RsiTracker::default();
        let mut bn = 1i64;
        let feed = |t: &mut RsiTracker, price: f64, bn: &mut i64| {
            t.on_reliable_tick(price, 1.0, Some(*bn), *bn as f64 * 450.0);
            *bn += 1;
        };
        for i in 0..24 {
            feed(&mut t, 100.0 + (i as f64) * 0.2, &mut bn);
        }
        // 第一次急跌波谷：98 → 90 → 82
        feed(&mut t, 99.0, &mut bn);
        feed(&mut t, 92.0, &mut bn);
        feed(&mut t, 84.0, &mut bn);
        // 反弹 ≥5% 确认波谷 84（→ 89 ≥ 84*1.05=88.2；块 89 在其后被收盘时确认）
        feed(&mut t, 86.0, &mut bn);
        feed(&mut t, 89.0, &mut bn);
        feed(&mut t, 87.0, &mut bn);
        assert!(t.last_confirmed_low.is_some(), "应已确认波谷");
        // 二次回探：缓跌回 84 附近（跌速明显放缓 → RSI20 更高）
        feed(&mut t, 86.0, &mut bn);
        feed(&mut t, 85.0, &mut bn);
        // 当前块内收 84.5（前低附近，同块不推进新块）
        t.on_reliable_tick(84.5, 1.0, Some(bn), bn as f64 * 450.0);
        let snap = t.snapshot();
        let anchor = t.last_confirmed_low.unwrap();
        let rsi20_now = t.live_rsi(20, Some(84.5)).unwrap();
        let base = anchor.rsi20.expect("anchor rsi20");
        assert!(
            rsi20_now >= base + SWING_BULL_DIV_RSI_DELTA,
            "rsi20_now={rsi20_now} base={base}"
        );
        assert!(snap.rsi_life.unwrap() <= 45.0, "rsi_life={:?}", snap.rsi_life);
        assert_eq!(snap.rsi_swing_bull_div, Some(1.0));
        assert_eq!(snap.rsi_swing_bear_div, Some(0.0));
    }

    #[test]
    fn tracker_blocks_empty_gap_and_traded_series_differ() {
        let mut t = RsiTracker::default();
        t.on_reliable_tick(10.0, 1.0, Some(100), 0.0);
        t.on_reliable_tick(11.0, 1.0, Some(100), 100.0); // 同块更新 close=11
        t.on_reliable_tick(12.0, 2.0, Some(101), 450.0); // 关闭块100(11)，开101
        t.on_reliable_tick(13.0, 1.0, Some(105), 2250.0); // 关闭块101(12)，补空块102-104
        let snap = t.snapshot();
        // 时间块序列（含当前块105）：closed [11,12,12,12,12] + current 13
        let time_series = [11.0, 12.0, 12.0, 12.0, 12.0, 13.0];
        assert!((snap.rsi_block2.unwrap() - wilder_rsi(&time_series, 2).unwrap()).abs() < 1e-12);
        // 交易块序列：closed [11,12] + current 13
        assert_eq!(t.traded_block_count(), 3);
        assert_eq!(snap.rsi_life_period, Some(2.0));
        let life_series = [11.0, 12.0, 13.0];
        assert!((snap.rsi_life.unwrap() - wilder_rsi(&life_series, 2).unwrap()).abs() < 1e-12);
        // 上一收盘点位（块101 关闭时 total=2 => period=2, series [11,12] len2 not>2 -> None）
        assert_eq!(snap.rsi_life_prev, None);
        // 当前价 13 vs 上收盘 12 -> +8.333%
        assert!((snap.price_vs_prev_block_close_pct.unwrap() - (13.0f64 / 12.0 - 1.0) * 100.0).abs() < 1e-9);
        // 已收盘块成交量 [2.0, 2.0]（块100 两笔各 1 + 块101 一笔 2）-> 不足4块 => shrink null
        assert_eq!(snap.block_vol_shrink_pct, None);
        assert!((snap.block_vol_ma3_bnb.unwrap() - 2.0).abs() < 1e-12);
        assert!((snap.block_vol_last_bnb.unwrap() - 2.0).abs() < 1e-12);
    }

    #[test]
    fn tracker_prev_rsi_and_divergence_and_volume_shrink() {
        let mut t = RsiTracker::default();
        // 6 个交易块：先涨后小幅回落；量：前5块高，后3块低 → shrink
        let prices = [10.0, 12.0, 14.0, 13.0, 12.0, 11.5, 11.0];
        let vols = [1.0, 1.0, 1.0, 1.0, 1.0, 0.3, 0.3, 0.3];
        for (i, ((p, v), bn)) in prices.iter().zip(vols.iter()).zip(100..).enumerate() {
            t.on_reliable_tick(*p, *v, Some(bn), i as f64 * 450.0);
        }
        let snap = t.snapshot();
        // 块6收盘后 total=6, period=floor(1.5*sqrt(6))=3; closed 7? wait active block is 106 (7th)
        // 已收盘交易块 = 前 6 个价格 10..11.5；当前价 11.0，周期 P(7)=3
        assert_eq!(t.traded_block_count(), 7);
        assert_eq!(snap.rsi_life_period, Some(3.0));
        assert!(snap.rsi_life.is_some());
        assert!(snap.rsi_life_prev.is_some());
        // 当前价 11.0 < 上收盘 11.5，RSI 下降 => 非看涨背离
        assert_eq!(snap.rsi_life_bull_div, Some(0.0));
        // 已收盘 vols: 前6个? block6 closed on block7 open: volumes 1,1,1,1,1,0.3? Let's compute: block1 vol1... block5 vol1, block6 vol0.3 closed on open block7
        // closed = 6 vols [1,1,1,1,1,0.3]; recent last3=[1,1,0.3] avg0.7667; older [1,1,1] avg1 => 76.67%
        let shrink = snap.block_vol_shrink_pct.unwrap();
        assert!((shrink - ((1.0 + 1.0 + 0.3) / 3.0) * 100.0).abs() < 1e-9);
    }
}
