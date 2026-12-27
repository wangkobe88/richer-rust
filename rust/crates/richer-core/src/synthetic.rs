//! 合成派生因子（不进入 FA 490 因子表）。
//!
//! 与 RSI 合成键同款机制：在条件评估前注入 `FactorResults` / factors JsVal，
//! 不写回 FA 全量因子表（490 键集/哈希被大量 parity fixture 锁定）。
//!
//! - `tailBuyShare4s` = `tailBuyBnb4s / actTotalBnb`（买点前 4s 买单额 ÷ 近 10s
//!   买+卖总成交额，0–1 比例）；`actTotalBnb` 缺失或 ≤ 0 → `None`（缺证据 null，
//!   条件串用 `IS NULL OR` 放行臂 fail-open）。
//! - `tradableTotalSec` = 买入评估时刻该 token 在整个生命周期中累计处于可交易类别
//!   集合（策略包买腿 tokenType 引用集合）的时长（秒，as-of；离开集合不清零，重新
//!   进入继续累加）；从未进入 / 未记录 → `None`（null，门条件用 `IS NULL OR` 臂
//!   fail-open）。由引擎/回测评估前从生命周期 tracker 注入（不来自 FA 因子表），
//!   供强制因子门等使用。
//! - `outOfTradableSec` = 当前连续处于非可交易类别集合（跌出可交易类型）的时长
//!   （秒，as-of）；仅在离开可交易集合后存在，重新进入可交易集合清零；当前可交易 /
//!   从未进入过可交易类别 / 未记录 → `None`（null，条件裸比较恒 false，不误触发）。
//!   由引擎/回测评估前从生命周期 tracker 注入（不来自 FA 因子表）。

/// 派生合成因子键。
pub const TAIL_BUY_SHARE4S_KEY: &str = "tailBuyShare4s";
/// 整个生命周期中累计处于可交易类别集合时长（秒，as-of）。
pub const TRADABLE_TOTAL_SEC_KEY: &str = "tradableTotalSec";
/// 当前连续处于非可交易类别集合（跌出可交易类型）的时长（秒，as-of）。
pub const OUT_OF_TRADABLE_SEC_KEY: &str = "outOfTradableSec";

/// 全部派生合成因子键（条件校验 / 未知因子扫描 / 触发键过滤共用单一真相）。
pub const SYNTHETIC_DERIVED_FACTOR_KEYS: [&str; 3] = [
    TAIL_BUY_SHARE4S_KEY,
    TRADABLE_TOTAL_SEC_KEY,
    OUT_OF_TRADABLE_SEC_KEY,
];

/// 每个派生键依赖的 FA 因子键（回测触发子集因子表必须一并载入）。
pub const TAIL_BUY_SHARE4S_DEPENDENCY_KEYS: [&str; 2] = ["tailBuyBnb4s", "actTotalBnb"];

pub fn is_synthetic_derived_key(key: &str) -> bool {
    SYNTHETIC_DERIVED_FACTOR_KEYS.contains(&key)
}

/// 所有合成因子键（RSI 系列 + 派生系列）。
pub fn is_synthetic_factor_key(key: &str) -> bool {
    crate::rsi::is_synthetic_rsi_key(key) || is_synthetic_derived_key(key)
}

/// 派生键依赖的 FA 键；非派生键返回空切片。
pub fn synthetic_dependency_keys(key: &str) -> &'static [&'static str] {
    if key == TAIL_BUY_SHARE4S_KEY {
        &TAIL_BUY_SHARE4S_DEPENDENCY_KEYS
    } else {
        &[]
    }
}

/// `tailBuyShare4s` 派生公式：`tailBuyBnb4s / actTotalBnb`。
/// 分母缺失 / 非有限 / ≤ 0 或分子缺失 / 非有限 → `None`（null fail-closed，IS NULL 可判）。
pub fn tail_buy_share_4s(tail_buy_bnb4s: Option<f64>, act_total_bnb: Option<f64>) -> Option<f64> {
    match (tail_buy_bnb4s, act_total_bnb) {
        (Some(num), Some(den)) if num.is_finite() && den.is_finite() && den > 0.0 => {
            Some(num / den)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_tail_buy_share() {
        assert_eq!(tail_buy_share_4s(Some(0.5), Some(5.0)), Some(0.1));
        assert_eq!(tail_buy_share_4s(Some(0.0099), Some(1.0)), Some(0.0099));
        assert_eq!(tail_buy_share_4s(Some(0.0), Some(2.0)), Some(0.0));
        assert_eq!(tail_buy_share_4s(Some(0.0), Some(0.0)), None);
        assert_eq!(tail_buy_share_4s(Some(0.1), None), None);
        assert_eq!(tail_buy_share_4s(None, Some(1.0)), None);
        assert_eq!(tail_buy_share_4s(Some(f64::NAN), Some(1.0)), None);
        assert_eq!(tail_buy_share_4s(Some(0.1), Some(-1.0)), None);
    }

    #[test]
    fn synthetic_key_sets() {
        assert!(is_synthetic_derived_key(TAIL_BUY_SHARE4S_KEY));
        assert!(is_synthetic_factor_key(TAIL_BUY_SHARE4S_KEY));
        assert!(is_synthetic_derived_key(TRADABLE_TOTAL_SEC_KEY));
        assert!(is_synthetic_factor_key(TRADABLE_TOTAL_SEC_KEY));
        assert!(synthetic_dependency_keys(TRADABLE_TOTAL_SEC_KEY).is_empty());
        assert!(is_synthetic_derived_key(OUT_OF_TRADABLE_SEC_KEY));
        assert!(is_synthetic_factor_key(OUT_OF_TRADABLE_SEC_KEY));
        assert!(synthetic_dependency_keys(OUT_OF_TRADABLE_SEC_KEY).is_empty());
        assert!(is_synthetic_factor_key("rsiLife"));
        assert!(!is_synthetic_factor_key("tailBuyBnb4s"));
        assert_eq!(
            synthetic_dependency_keys(TAIL_BUY_SHARE4S_KEY),
            &["tailBuyBnb4s", "actTotalBnb"]
        );
        assert!(synthetic_dependency_keys("rsiLife").is_empty());
    }
}
