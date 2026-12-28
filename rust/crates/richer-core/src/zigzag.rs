//! 生命周期 ZigZag 摆动结构（合成因子，阈值固定 15%）。
//!
//! 用途（T479 zigzag 候选）：给「下跌后小反弹」类买腿提供「此前是否已经出现过
//! 一次像样的回调折返」的结构判据——而不是在首波直拉后的第一次回落就买。
//!
//! 算法与 `fa_pure_monitors::detect_swings_core` 同口径（逐笔可靠价、反转阈值
//! 15%）：摆动点 High 在自高点回落 ≥15% 时确认，Low 在自低点反弹 ≥15% 时确认。
//! 在此基础上统计（只计已确认摆动点，未确认的当前 ext 不计）：
//! - `reversalCount`：Low 且其前有 High 的对数（一次「≥15% 回调 + ≥15% 反弹确认」）；
//! - `cycleCount`：High → Low → 后续 High 的三点折返次数
//!   （回调折返后价格又完成一次 ≥15% 的反向回落 → 一个完整 zigzag 折返周期）；
//! - `cycleNewHighCount`：上述 cycle 中后续 High 高于前一个 High 的次数（折返创新高）；
//! - `maxPullbackPct`：所有上述 High→Low 回调的最大深度（%）。
//!
//! 本结构不进入 FA 490 基线因子键集，作为合成因子挂在 `RsiFactorSnapshot` 上
//! （与 RSI/量能/背离同路注入评估前 `FactorResults`）。

/// ZigZag 反转确认阈值（%）。
pub const ZIGZAG_THRESHOLD_PCT: f64 = 15.0;

/// 合成因子键（条件校验 / 未知因子扫描 / 触发键过滤共用单一真相）。
pub const SYNTHETIC_ZIGZAG_FACTOR_KEYS: [&str; 4] = [
    "zigzagReversalCount",
    "zigzagCycleCount",
    "zigzagCycleNewHighCount",
    "zigzagMaxPullbackPct",
];

pub fn is_synthetic_zigzag_key(key: &str) -> bool {
    SYNTHETIC_ZIGZAG_FACTOR_KEYS.contains(&key)
}

/// 每代币 ZigZag 结构状态：由 FA `process_tick` 可靠价格分支逐 tick 喂入。
#[derive(Debug, Clone, Default)]
pub struct ZigzagTracker {
    seen_ticks: u64,
    /// 0=初始方向未定（仿 detect_swings_core），1=上涨腿，-1=下跌腿。
    dir: i8,
    ext_price: f64,
    run_max_price: f64,
    run_min_price: f64,
    /// 最近一个已确认 High（摆动高点）价格。
    last_high_price: Option<f64>,
    /// 已确认 Low 来自哪个 High（等待后续 High 完成 cycle）。
    pending_low_from_high: Option<f64>,
    reversal_count: u64,
    cycle_count: u64,
    cycle_new_high_count: u64,
    max_pullback_pct: f64,
}

impl ZigzagTracker {
    /// 喂入一笔可靠价格 tick（与 `detect_swings_core` 同表达式序）。
    pub fn on_price_tick(&mut self, price: f64) {
        if !price.is_finite() || price <= 0.0 {
            return;
        }
        if self.seen_ticks == 0 {
            self.seen_ticks = 1;
            self.dir = 0;
            self.ext_price = price;
            self.run_max_price = price;
            self.run_min_price = price;
            return;
        }
        self.seen_ticks += 1;
        let thr = ZIGZAG_THRESHOLD_PCT;
        if self.dir == 0 {
            if price >= self.run_max_price {
                self.run_max_price = price;
                self.ext_price = price;
            } else if price <= self.run_min_price {
                self.run_min_price = price;
                self.ext_price = price;
            } else {
                let from_max = (price / self.run_max_price - 1.0) * 100.0;
                let from_min = (price / self.run_min_price - 1.0) * 100.0;
                if from_max <= -thr {
                    self.push_high(self.run_max_price);
                    self.dir = -1;
                    self.ext_price = price;
                } else if from_min >= thr {
                    self.push_low(self.run_min_price);
                    self.dir = 1;
                    self.ext_price = price;
                }
            }
        } else if self.dir == 1 {
            if price >= self.ext_price {
                self.ext_price = price;
            } else if (price / self.ext_price - 1.0) * 100.0 <= -thr {
                self.push_high(self.ext_price);
                self.dir = -1;
                self.ext_price = price;
            }
        } else {
            if price <= self.ext_price {
                self.ext_price = price;
            } else if (price / self.ext_price - 1.0) * 100.0 >= thr {
                self.push_low(self.ext_price);
                self.dir = 1;
                self.ext_price = price;
            }
        }
    }

    fn push_high(&mut self, price: f64) {
        if let Some(prev_high) = self.pending_low_from_high.take() {
            self.cycle_count += 1;
            if price > prev_high {
                self.cycle_new_high_count += 1;
            }
        }
        self.last_high_price = Some(price);
    }

    fn push_low(&mut self, price: f64) {
        if let Some(high) = self.last_high_price {
            if high > 0.0 {
                self.reversal_count += 1;
                let depth = (1.0 - price / high) * 100.0;
                if depth.is_finite() && depth > self.max_pullback_pct {
                    self.max_pullback_pct = depth;
                }
                self.pending_low_from_high = Some(high);
            }
        }
    }

    pub fn seen(&self) -> bool {
        self.seen_ticks > 0
    }
    pub fn reversal_count(&self) -> u64 {
        self.reversal_count
    }
    pub fn cycle_count(&self) -> u64 {
        self.cycle_count
    }
    pub fn cycle_new_high_count(&self) -> u64 {
        self.cycle_new_high_count
    }
    pub fn max_pullback_pct(&self) -> f64 {
        self.max_pullback_pct
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(t: &mut ZigzagTracker, prices: &[f64]) {
        for &p in prices {
            t.on_price_tick(p);
        }
    }

    #[test]
    fn empty_and_below_threshold() {
        let mut t = ZigzagTracker::default();
        assert!(!t.seen());
        feed(&mut t, &[10.0, 10.5, 11.0, 10.2, 11.2]);
        assert!(t.seen());
        assert_eq!(t.reversal_count(), 0);
        assert_eq!(t.cycle_count(), 0);
        assert_eq!(t.cycle_new_high_count(), 0);
        assert_eq!(t.max_pullback_pct(), 0.0);
    }

    #[test]
    fn full_zigzag_cycle_and_new_high() {
        // 10 → 20 (+100%) → 16 (-20%，确认 High=20) → 21 (+31.25%，确认 Low=16)
        // → 18.5 (-11.9% 不触发) → 17.5 (-16.7%，确认 High=21 > 前高 20)
        // ⇒ reversal 1, cycle 1, newHigh 1, maxPullback 20%
        let mut t = ZigzagTracker::default();
        feed(&mut t, &[10.0, 20.0, 16.0, 21.0, 18.5, 17.5]);
        assert_eq!(t.reversal_count(), 1);
        assert_eq!(t.cycle_count(), 1);
        assert_eq!(t.cycle_new_high_count(), 1);
        assert!((t.max_pullback_pct() - 20.0).abs() < 1e-9); // 20 → 16
    }

    #[test]
    fn pullback_not_followed_by_new_high() {
        // 10 → 20 → 16（确认 High=20）→ 19.5（确认 Low=16）→ 15.5（-20.5%，确认 High=19.5）
        // 再跌到 13（确认 High) → 15.2（+16.9%，确认 Low=13）
        // ⇒ reversal 2, cycle 1, newHigh 0, maxPullback = max(20%, 33.33%) = 33.33%
        let mut t = ZigzagTracker::default();
        feed(&mut t, &[10.0, 20.0, 16.0, 19.5, 15.5, 13.0, 15.2]);
        assert_eq!(t.reversal_count(), 2);
        assert_eq!(t.cycle_count(), 1);
        assert_eq!(t.cycle_new_high_count(), 0);
        assert!((t.max_pullback_pct() - (1.0 - 13.0 / 19.5) * 100.0).abs() < 1e-9);
    }

    #[test]
    fn matches_detect_swings_core_on_live_case_shape() {
        // 模拟 b172bd46 SI 买点前路径（阈值 15%）：
        // 0s 1.047e-8 拉升至 12s 2.604e-8 → 13s 2.287e-8 (-12.2%，<15 不确认)
        // → 25s 3.939e-8 (+276%，在 32s 2.616e-8 时确认 High=3.939e-8)
        // → 32-34s 反抽 2.773e-8 (自低点 +6%，未确认 Low) ⇒ 0 折返 0 cycle
        let mut t = ZigzagTracker::default();
        feed(
            &mut t,
            &[
                1.047e-8, 1.5e-8, 2.1e-8, 2.604e-8, 2.287e-8, 2.9e-8, 3.85e-8, 3.939e-8,
                2.616e-8, 2.773e-8,
            ],
        );
        assert_eq!(t.reversal_count(), 0);
        assert_eq!(t.cycle_count(), 0);
        assert_eq!(t.cycle_new_high_count(), 0);
        assert_eq!(t.max_pullback_pct(), 0.0);
    }
}
