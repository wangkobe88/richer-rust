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
//! - `tokenAgeAtHighestPriceSec` = 首次达到买入前最高可靠价时的代币年龄（秒）=
//!   `(highestPriceAt - createdAtMs) / 1000`；由 FA `rsi_factors` 从 TokenState
//!   填充（不扩 490 键集），创建时间缺失 / 无可靠价 / 最高价早于创建 → None
//!   （条件裸比较 fail-closed，防缺证据入场）。
//! - `postPeakBuySharePct` = 最高可靠价之后（与 FA `postPeakBuyBnb` 同重置/窗口
//!   口径）的买入成交额 ÷ 峰后总成交额 × 100（%）；峰后无成交/缺证据 → None
//!   （条件用 `IS NULL OR` 臂 fail-open）。
//! - `postPeakBuyIntensityPct` = 峰后逐秒买入额（有买入的秒）中位数 ÷ 峰值秒总
//!   成交额 × 100（%），即 `postPeakLiqPct` 的买入侧同构口径；无峰后买入秒 /
//!   无峰值秒 → None（条件用 `IS NULL OR` 臂 fail-open）。

/// 派生合成因子键。
pub const TAIL_BUY_SHARE4S_KEY: &str = "tailBuyShare4s";
/// 整个生命周期中累计处于可交易类别集合时长（秒，as-of）。
pub const TRADABLE_TOTAL_SEC_KEY: &str = "tradableTotalSec";
/// 当前连续处于可交易类别集合的时长（秒，as-of；离开集合即清零/为 null；用于
/// 买入腿 12s 可交易进入门槛，等价旧 `tokenLifecycle.minTradableAgeSec` 连续口径）。
pub const TRADABLE_AGE_SEC_KEY: &str = "tradableAgeSec";
/// 当前连续处于非可交易类别集合（跌出可交易类型）的时长（秒，as-of）。
pub const OUT_OF_TRADABLE_SEC_KEY: &str = "outOfTradableSec";
/// 当块主动买盘占比（%）= `100 - curBlockSellSharePct`（[0,100]；卖占比缺失 → None）。
pub const CUR_BLK_BUY_SHARE_PCT_KEY: &str = "curBlkBuySharePct";
/// 当前持仓卡数（卡牌模式；来自引擎/回测卡片账本，不来自 FA 因子表）。
/// 卖腿条件可用它实现「先卖一半留 runner / 小仓全清」等分批卖出逻辑。
pub const TOKEN_CARDS_KEY: &str = "tokenCards";
/// famous 留存比（%）= famousHoldSharePct / famousBuySharePct × 100：
/// famous 当前正净持仓占全体正净持仓比 ÷ famous 历史累计买入额占比 ×100；
/// 买入占比为 0/缺失/非有限或留存比分子缺失 → None（条件用 IS NULL 臂放行）。
pub const FAMOUS_HOLD_BUY_RATIO_PCT_KEY: &str = "famousHoldBuyRatioPct";
/// famous 30s 卖出额 ÷ famous 全史买入额（%）= `recentFamousSell30sBnb / famousLifetimeBuyBnb × 100`。
/// 历史买入额缺失/非有限/≤0 或 30s 卖出缺失/非有限/负 → None（条件用 IS NULL 臂 fail-open）。
pub const FAMOUS_SELL_30_TO_LIFETIME_PCT_KEY: &str = "famousSell30ToLifetimePct";
/// famous 近 60s 卖出额 ÷ famous 全史买入额（%）= `recentFamousSellBnb / famousLifetimeBuyBnb × 100`。
/// 历史买入额缺失/非有限/≤0 或 60s 卖出缺失/非有限/负 → None（条件用 IS NULL 臂 fail-open）。
pub const FAMOUS_SELL_60_TO_LIFETIME_PCT_KEY: &str = "famousSell60ToLifetimePct";
/// 到达买入前最高可靠价时的代币年龄（秒，as-of）= `(highestPriceAt - createdAtMs)/1000`。
/// 创建时间缺失 / 无可靠高点 / 最高点早于创建 → None（条件裸比较 fail-closed）。
pub const TOKEN_AGE_AT_HIGHEST_PRICE_SEC_KEY: &str = "tokenAgeAtHighestPriceSec";
/// 峰后买入额占峰后总成交额比（%）= 峰后买入额 ÷ (峰后买入额 + 峰后卖出额) × 100。
/// 峰后无成交/缺证据 → None（条件用 IS NULL 臂 fail-open）。
pub const POST_PEAK_BUY_SHARE_PCT_KEY: &str = "postPeakBuySharePct";
/// 峰后买入强度（%）= 峰后逐秒买入额（有买入的秒）中位数 ÷ 峰值秒总成交额 × 100。
/// 同 postPeakLiqPct 的买入侧口径；无峰后买入秒/无峰值秒 → None。
pub const POST_PEAK_BUY_INTENSITY_PCT_KEY: &str = "postPeakBuyIntensityPct";

/// 全部派生合成因子键（条件校验 / 未知因子扫描 / 触发键过滤共用单一真相）。
pub const SYNTHETIC_DERIVED_FACTOR_KEYS: [&str; 12] = [
    TAIL_BUY_SHARE4S_KEY,
    TRADABLE_TOTAL_SEC_KEY,
    TRADABLE_AGE_SEC_KEY,
    OUT_OF_TRADABLE_SEC_KEY,
    CUR_BLK_BUY_SHARE_PCT_KEY,
    TOKEN_CARDS_KEY,
    FAMOUS_HOLD_BUY_RATIO_PCT_KEY,
    FAMOUS_SELL_30_TO_LIFETIME_PCT_KEY,
    FAMOUS_SELL_60_TO_LIFETIME_PCT_KEY,
    TOKEN_AGE_AT_HIGHEST_PRICE_SEC_KEY,
    POST_PEAK_BUY_SHARE_PCT_KEY,
    POST_PEAK_BUY_INTENSITY_PCT_KEY,
];

/// 每个派生键依赖的 FA 因子键（回测触发子集因子表必须一并载入）。
pub const TAIL_BUY_SHARE4S_DEPENDENCY_KEYS: [&str; 2] = ["tailBuyBnb4s", "actTotalBnb"];
pub const CUR_BLK_BUY_SHARE_DEPENDENCY_KEYS: [&str; 1] = ["curBlockSellSharePct"];
pub const FAMOUS_HOLD_BUY_RATIO_DEPENDENCY_KEYS: [&str; 2] = ["famousHoldSharePct", "famousBuySharePct"];
pub const FAMOUS_SELL_30_TO_LIFETIME_PCT_DEPENDENCY_KEYS: [&str; 1] = ["famousLifetimeBuyBnb"];
pub const FAMOUS_SELL_60_TO_LIFETIME_PCT_DEPENDENCY_KEYS: [&str; 2] = ["recentFamousSellBnb", "famousLifetimeBuyBnb"];

pub fn is_synthetic_derived_key(key: &str) -> bool {
    SYNTHETIC_DERIVED_FACTOR_KEYS.contains(&key)
}

/// 所有合成因子键（RSI 系列 + ZigZag 结构系列 + 派生系列）。
pub fn is_synthetic_factor_key(key: &str) -> bool {
    crate::rsi::is_synthetic_rsi_key(key)
        || crate::zigzag::is_synthetic_zigzag_key(key)
        || is_synthetic_derived_key(key)
}

/// 派生键依赖的 FA 键；非派生键返回空切片。
pub fn synthetic_dependency_keys(key: &str) -> &'static [&'static str] {
    if key == TAIL_BUY_SHARE4S_KEY {
        &TAIL_BUY_SHARE4S_DEPENDENCY_KEYS
    } else if key == CUR_BLK_BUY_SHARE_PCT_KEY {
        &CUR_BLK_BUY_SHARE_DEPENDENCY_KEYS
    } else if key == FAMOUS_HOLD_BUY_RATIO_PCT_KEY {
        &FAMOUS_HOLD_BUY_RATIO_DEPENDENCY_KEYS
    } else if key == FAMOUS_SELL_30_TO_LIFETIME_PCT_KEY {
        &FAMOUS_SELL_30_TO_LIFETIME_PCT_DEPENDENCY_KEYS
    } else if key == FAMOUS_SELL_60_TO_LIFETIME_PCT_KEY {
        &FAMOUS_SELL_60_TO_LIFETIME_PCT_DEPENDENCY_KEYS
    } else {
        &[]
    }
}

/// `curBlkBuySharePct = 100 - curBlockSellSharePct`（当块主动买盘占比 %）。
/// 卖占比缺失/非有限/越界 → None（null fail-closed，条件用 IS NULL 臂放行）。
pub fn cur_blk_buy_share_pct(sell_share_pct: Option<f64>) -> Option<f64> {
    match sell_share_pct {
        Some(s) if s.is_finite() && (0.0..=100.0).contains(&s) => Some(100.0 - s),
        _ => None,
    }
}

/// `famousHoldBuyRatioPct = famousHoldSharePct / famousBuySharePct × 100`（%）。
/// 分母缺失/非有限/≤0 或分子缺失/非有限 → None。
pub fn famous_hold_buy_ratio_pct(hold_share_pct: Option<f64>, buy_share_pct: Option<f64>) -> Option<f64> {
    match (hold_share_pct, buy_share_pct) {
        (Some(h), Some(b)) if h.is_finite() && b.is_finite() && b > 0.0 => Some(h / b * 100.0),
        _ => None,
    }
}

/// `tailBuyShare4s` 派生公式：`tailBuyBnb4s / actTotalBnb`。
/// 分母缺失 / 非有限 / ≤ 0 或分子缺失 / 非有限 → `None`（null fail-closed，IS NULL 可判）。
/// `famousSell30ToLifetimePct = recentFamousSell30sBnb / famousLifetimeBuyBnb × 100`（%）。
/// 分子缺失/非有限/负或分母缺失/非有限/≤0 → None。
pub fn famous_sell_to_lifetime_pct(
    sell_bnb: Option<f64>,
    lifetime_buy_bnb: Option<f64>,
) -> Option<f64> {
    match (sell_bnb, lifetime_buy_bnb) {
        (Some(s), Some(b))
            if s.is_finite() && b.is_finite() && s >= 0.0 && b > 0.0 =>
        {
            Some(s / b * 100.0)
        }
        _ => None,
    }
}

pub fn famous_sell_30_to_lifetime_pct(
    sell_30s_bnb: Option<f64>,
    lifetime_buy_bnb: Option<f64>,
) -> Option<f64> {
    famous_sell_to_lifetime_pct(sell_30s_bnb, lifetime_buy_bnb)
}

/// `famousSell60ToLifetimePct = recentFamousSellBnb / famousLifetimeBuyBnb × 100`（%）。
/// 分子缺失/非有限/负或分母缺失/非有限/≤0 → None。
pub fn famous_sell_60_to_lifetime_pct(
    sell_60s_bnb: Option<f64>,
    lifetime_buy_bnb: Option<f64>,
) -> Option<f64> {
    famous_sell_to_lifetime_pct(sell_60s_bnb, lifetime_buy_bnb)
}

/// `tokenAgeAtHighestPriceSec` 派生公式：`(highestPriceAtMs - createdAtMs) / 1000`。
/// 任一缺失/非有限，或 created ≤ 0、highest < created → None。
pub fn token_age_at_highest_price_sec(
    created_at_ms: Option<f64>,
    highest_price_at_ms: Option<f64>,
) -> Option<f64> {
    match (created_at_ms, highest_price_at_ms) {
        (Some(c), Some(h))
            if c.is_finite() && h.is_finite() && c > 0.0 && h >= c =>
        {
            Some((h - c) / 1000.0)
        }
        _ => None,
    }
}

/// `postPeakBuySharePct` 派生公式：`buy_bnb / total_bnb × 100`（%）。
/// buy/total 缺失/非有限、buy < 0、total ≤ 0 或 buy > total → None（fail-closed）。
pub fn post_peak_buy_share_pct(
    buy_bnb: Option<f64>,
    total_bnb: Option<f64>,
) -> Option<f64> {
    match (buy_bnb, total_bnb) {
        (Some(b), Some(t))
            if b.is_finite() && t.is_finite() && b >= 0.0 && t > 0.0 && b <= t =>
        {
            Some(((b / t * 100.0) * 100.0).round() / 100.0)
        }
        _ => None,
    }
}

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
    fn derive_famous_hold_buy_ratio() {
        assert_eq!(famous_hold_buy_ratio_pct(Some(5.33), Some(7.83)), Some(5.33 / 7.83 * 100.0));
        assert_eq!(famous_hold_buy_ratio_pct(Some(0.0), Some(9.51)), Some(0.0));
        assert_eq!(famous_hold_buy_ratio_pct(Some(1.0), Some(0.0)), None);
        assert_eq!(famous_hold_buy_ratio_pct(Some(1.0), None), None);
        assert_eq!(famous_hold_buy_ratio_pct(None, Some(5.0)), None);
        assert_eq!(famous_hold_buy_ratio_pct(Some(f64::NAN), Some(5.0)), None);
    }

    #[test]
    fn derive_famous_sell_30_to_lifetime() {
        assert_eq!(famous_sell_30_to_lifetime_pct(Some(0.5), Some(2.0)), Some(25.0));
        assert_eq!(famous_sell_30_to_lifetime_pct(Some(0.0), Some(2.0)), Some(0.0));
        assert_eq!(famous_sell_30_to_lifetime_pct(Some(0.5), Some(0.0)), None);
        assert_eq!(famous_sell_30_to_lifetime_pct(Some(0.5), None), None);
        assert_eq!(famous_sell_30_to_lifetime_pct(None, Some(2.0)), None);
        assert_eq!(famous_sell_30_to_lifetime_pct(Some(-0.1), Some(2.0)), None);
        assert_eq!(famous_sell_30_to_lifetime_pct(Some(f64::NAN), Some(2.0)), None);
    }

    #[test]
    fn derive_token_age_at_highest_price() {
        assert_eq!(
            token_age_at_highest_price_sec(Some(1_000_000.0), Some(1_004_000.0)),
            Some(4.0)
        );
        assert_eq!(
            token_age_at_highest_price_sec(Some(1_000_000.0), Some(1_000_000.0)),
            Some(0.0)
        );
        assert_eq!(token_age_at_highest_price_sec(Some(1_000_000.0), Some(999_000.0)), None);
        assert_eq!(token_age_at_highest_price_sec(Some(0.0), Some(1_000.0)), None);
        assert_eq!(token_age_at_highest_price_sec(None, Some(1_000.0)), None);
        assert_eq!(token_age_at_highest_price_sec(Some(1_000.0), None), None);
        assert_eq!(token_age_at_highest_price_sec(Some(f64::NAN), Some(1_000.0)), None);
        assert_eq!(token_age_at_highest_price_sec(Some(1_000.0), Some(f64::INFINITY)), None);
    }

    #[test]
    fn derive_famous_sell_60_to_lifetime() {
        assert_eq!(famous_sell_60_to_lifetime_pct(Some(0.5), Some(2.0)), Some(25.0));
        assert_eq!(famous_sell_60_to_lifetime_pct(Some(0.0), Some(2.0)), Some(0.0));
        assert_eq!(famous_sell_60_to_lifetime_pct(Some(0.5), Some(0.0)), None);
        assert_eq!(famous_sell_60_to_lifetime_pct(Some(0.5), None), None);
        assert_eq!(famous_sell_60_to_lifetime_pct(None, Some(2.0)), None);
        assert_eq!(famous_sell_60_to_lifetime_pct(Some(-0.1), Some(2.0)), None);
        assert_eq!(famous_sell_60_to_lifetime_pct(Some(f64::NAN), Some(2.0)), None);
    }

    #[test]
    fn synthetic_key_sets() {
        assert!(is_synthetic_derived_key(TAIL_BUY_SHARE4S_KEY));
        assert!(is_synthetic_factor_key(TAIL_BUY_SHARE4S_KEY));
        assert!(is_synthetic_derived_key(TRADABLE_TOTAL_SEC_KEY));
        assert!(is_synthetic_factor_key(TRADABLE_TOTAL_SEC_KEY));
        assert!(synthetic_dependency_keys(TRADABLE_TOTAL_SEC_KEY).is_empty());
        assert!(is_synthetic_derived_key(TRADABLE_AGE_SEC_KEY));
        assert!(is_synthetic_factor_key(TRADABLE_AGE_SEC_KEY));
        assert!(synthetic_dependency_keys(TRADABLE_AGE_SEC_KEY).is_empty());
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
        assert!(is_synthetic_derived_key(CUR_BLK_BUY_SHARE_PCT_KEY));
        assert_eq!(
            synthetic_dependency_keys(CUR_BLK_BUY_SHARE_PCT_KEY),
            &["curBlockSellSharePct"]
        );
        assert!(is_synthetic_derived_key(TOKEN_CARDS_KEY));
        assert!(is_synthetic_factor_key(TOKEN_CARDS_KEY));
        assert!(synthetic_dependency_keys(TOKEN_CARDS_KEY).is_empty());
        assert!(is_synthetic_derived_key(FAMOUS_HOLD_BUY_RATIO_PCT_KEY));
        assert!(is_synthetic_factor_key(FAMOUS_HOLD_BUY_RATIO_PCT_KEY));
        assert_eq!(
            synthetic_dependency_keys(FAMOUS_HOLD_BUY_RATIO_PCT_KEY),
            &["famousHoldSharePct", "famousBuySharePct"]
        );
        assert!(is_synthetic_derived_key(FAMOUS_SELL_30_TO_LIFETIME_PCT_KEY));
        assert!(is_synthetic_factor_key(FAMOUS_SELL_30_TO_LIFETIME_PCT_KEY));
        assert_eq!(
            synthetic_dependency_keys(FAMOUS_SELL_30_TO_LIFETIME_PCT_KEY),
            &["famousLifetimeBuyBnb"]
        );
        assert!(is_synthetic_derived_key(FAMOUS_SELL_60_TO_LIFETIME_PCT_KEY));
        assert!(is_synthetic_factor_key(FAMOUS_SELL_60_TO_LIFETIME_PCT_KEY));
        assert_eq!(
            synthetic_dependency_keys(FAMOUS_SELL_60_TO_LIFETIME_PCT_KEY),
            &["recentFamousSellBnb", "famousLifetimeBuyBnb"]
        );
        assert!(is_synthetic_derived_key(TOKEN_AGE_AT_HIGHEST_PRICE_SEC_KEY));
        assert!(is_synthetic_factor_key(TOKEN_AGE_AT_HIGHEST_PRICE_SEC_KEY));
        assert!(synthetic_dependency_keys(TOKEN_AGE_AT_HIGHEST_PRICE_SEC_KEY).is_empty());
        assert!(is_synthetic_derived_key(POST_PEAK_BUY_SHARE_PCT_KEY));
        assert!(is_synthetic_factor_key(POST_PEAK_BUY_SHARE_PCT_KEY));
        assert!(synthetic_dependency_keys(POST_PEAK_BUY_SHARE_PCT_KEY).is_empty());
        assert!(is_synthetic_derived_key(POST_PEAK_BUY_INTENSITY_PCT_KEY));
        assert!(is_synthetic_factor_key(POST_PEAK_BUY_INTENSITY_PCT_KEY));
        assert!(synthetic_dependency_keys(POST_PEAK_BUY_INTENSITY_PCT_KEY).is_empty());
    }

    #[test]
    fn derive_post_peak_buy_share() {
        assert_eq!(post_peak_buy_share_pct(Some(5.4331), Some(14.1592)), Some(38.37));
        assert_eq!(post_peak_buy_share_pct(Some(1.0), Some(2.0)), Some(50.0));
        assert_eq!(post_peak_buy_share_pct(Some(0.0), Some(2.0)), Some(0.0));
        assert_eq!(post_peak_buy_share_pct(Some(2.0), Some(2.0)), Some(100.0));
        assert_eq!(post_peak_buy_share_pct(Some(1.0), Some(0.0)), None);
        assert_eq!(post_peak_buy_share_pct(Some(3.0), Some(2.0)), None);
        assert_eq!(post_peak_buy_share_pct(Some(-0.1), Some(2.0)), None);
        assert_eq!(post_peak_buy_share_pct(Some(f64::NAN), Some(2.0)), None);
        assert_eq!(post_peak_buy_share_pct(None, Some(2.0)), None);
        assert_eq!(post_peak_buy_share_pct(Some(1.0), None), None);
    }

    #[test]
    fn derive_cur_blk_buy_share() {
        assert_eq!(cur_blk_buy_share_pct(Some(0.0)), Some(100.0));
        assert_eq!(cur_blk_buy_share_pct(Some(45.0)), Some(55.0));
        assert_eq!(cur_blk_buy_share_pct(Some(100.0)), Some(0.0));
        assert_eq!(cur_blk_buy_share_pct(None), None);
        assert_eq!(cur_blk_buy_share_pct(Some(f64::NAN)), None);
        assert_eq!(cur_blk_buy_share_pct(Some(120.0)), None);
    }
}
