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
//! `tokenType` 同款特殊因子机制）。

/// 固定块 RSI 周期列表（块数）。
pub const FIXED_RSI_PERIODS: [usize; 4] = [2, 6, 20, 50];
/// 生命周期动态 RSI 周期上下限。
pub const LIFECYCLE_RSI_MIN_PERIOD: usize = 2;
pub const LIFECYCLE_RSI_MAX_PERIOD: usize = 50;

/// 历史收盘序列最多保留条数（固定/动态最长周期 50 + 当前块，留余量）。
const RSI_HISTORY_CAP: usize = 64;

/// 合成因子键（不属 FA 490 键集；条件校验/触发键过滤共用单一真相）。
pub const SYNTHETIC_RSI_FACTOR_KEYS: [&str; 14] = [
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
}

impl RsiFactorSnapshot {
    /// 与 `SYNTHETIC_RSI_FACTOR_KEYS` 同序的键值对。
    pub fn pairs(&self) -> [(&'static str, Option<f64>); 14] {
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
        ]
    }
}

/// 每代币 RSI 状态：由 FA `process_tick` 的可靠价格分支持续喂入。
#[derive(Debug, Clone, Default)]
pub struct RsiTracker {
    /// 当前可靠 tick 所在块号（None = 尚无可靠价）。
    cur_block: Option<i64>,
    /// 当前块最新可靠收盘价。
    cur_close: Option<f64>,
    /// 当前块可靠 tick 成交额累计（BNB）。
    cur_vol_bnb: f64,
    /// 已收盘的「时间块」收盘价序列（空块用前收顺延，固定块 RSI 用）。
    time_closes: Vec<f64>,
    /// 已收盘的「交易块」收盘价序列（空块不推进，生命周期 RSI 用）。
    traded_closes: Vec<f64>,
    /// 已收盘交易块的成交额（与 `traded_closes` 对齐）。
    closed_vols: Vec<f64>,
    /// 累计有交易块数（含当前块）。
    total_traded_blocks: i64,
    /// 上一个已收盘交易块按当时动态周期算出的 RSI（背离/斜率基准）。
    last_closed_life_rsi: Option<f64>,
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
        match self.cur_block {
            None => {
                self.cur_block = Some(bn);
                self.cur_close = Some(price_bnb);
                self.cur_vol_bnb = vol;
                self.total_traded_blocks += 1;
            }
            Some(cur) if bn == cur => {
                self.cur_close = Some(price_bnb);
                self.cur_vol_bnb += vol;
            }
            Some(cur) if bn < cur => {
                // 旧块迟到行（可靠路径通常已被 chainLate 拦截）：保持现态不污染序列。
            }
            Some(cur) => {
                let close = self.cur_close.unwrap_or(price_bnb);
                let cur_vol = self.cur_vol_bnb;
                // 1. 关闭交易块（空块不推进交易块序列）
                push_capped(&mut self.traded_closes, close, RSI_HISTORY_CAP);
                push_capped(&mut self.closed_vols, cur_vol, RSI_HISTORY_CAP);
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
                // 3. 记录上一交易块收盘时刻的生命周期 RSI（按当时累计交易块数/周期）
                let period = lifecycle_rsi_period(self.total_traded_blocks);
                let prev = if self.traded_closes.len() > period {
                    wilder_rsi(&self.traded_closes, period)
                } else {
                    None
                };
                self.last_closed_life_rsi = prev;
                // 4. 开启新块
                self.cur_block = Some(bn);
                self.cur_close = Some(price_bnb);
                self.cur_vol_bnb = vol;
                self.total_traded_blocks += 1;
            }
        }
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
        let traded_series = Self::series_with_current(&self.traded_closes, cur);
        let period = lifecycle_rsi_period(self.total_traded_blocks);
        let rsi_life = if traded_series.len() > period {
            wilder_rsi(&traded_series, period)
        } else {
            None
        };
        let rsi_life_prev = self.last_closed_life_rsi;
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
