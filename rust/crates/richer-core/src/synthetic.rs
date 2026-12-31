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
//! - `recentDownLegDropPct` / `recentDownLegSec` / `recentDownLegSpeedPctPerSec` /
//!   `secSinceRecentDownLegTrough`：最近 60s 可靠价序列里「最大跌幅下行腿」的
//!   峰→谷跌幅（%）、耗时（秒）、平均速度（%/秒，负数）与谷底距 now 秒数
//!   （as-of；由 FA `rsi_factors` 从 `_rel_price_trend` 计算填充）。**小反弹不
//!   计入**：谷底即腿终点，谷后反弹既不改写已发生的跌幅/速度、也不清零该腿，
//!   直到峰/谷滑出 60s 窗口。窗内可靠价点 < 2 / now 非法 → 四项均 None（缺证据
//!   fail-closed）；窗内有点但无下跌 → 前三项 0.0、谷龄 None（有证据零值）。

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
/// 最近 `RECENT_DOWN_LEG_WINDOW_MS` 内「最大跌幅下行腿」的峰→谷跌幅（%，负数；
/// 0 = 有证据但窗内无下行腿；缺证据 → None）。
pub const RECENT_DOWN_LEG_DROP_PCT_KEY: &str = "recentDownLegDropPct";
/// 最近下行腿的峰→谷耗时（秒；0 = 无下行腿；缺证据 → None）。
pub const RECENT_DOWN_LEG_SEC_KEY: &str = "recentDownLegSec";
/// 最近下行腿的平均下跌速度（%/秒，= 跌幅% ÷ 耗时秒，负数；小反弹不计入）。
pub const RECENT_DOWN_LEG_SPEED_PCT_PER_SEC_KEY: &str = "recentDownLegSpeedPctPerSec";
/// 最近下行腿谷底距 now 的秒数（as-of；无下行腿 → None；谷后小反弹不改变谷底）。
pub const SEC_SINCE_RECENT_DOWN_LEG_TROUGH_KEY: &str = "secSinceRecentDownLegTrough";
/// 「最近下行腿」回溯窗口（毫秒，as-of）：该窗口内可靠价序列里选最大跌幅的
/// 峰→后续谷对；峰/谷其一滑出窗口，该腿即不再计入。
pub const RECENT_DOWN_LEG_WINDOW_MS: f64 = 60000.0;

// ── 块级「纯卖小额捆绑砸盘」事件（块级别小量捆绑砸盘：多钱包各卖小额、块内几乎
//    无买入混入、块卖总额较大；as-of 最近 30s 内出现即视为庄家跑路信号）──
/// 合格块条件：卖方钱包数 ≥ 该值。
pub const PURE_SELL_BUNDLE_BLOCK_MIN_WALLETS: usize = 10;
/// 合格块条件：各卖方钱包该块卖额（BNB）中位 ≤ 该值（小额）。
pub const PURE_SELL_BUNDLE_BLOCK_MAX_MEDIAN_BNB: f64 = 0.25;
/// 合格块条件：块内买入总额（BNB）≤ 该值（几乎无买入混入）。
pub const PURE_SELL_BUNDLE_BLOCK_MAX_BUY_BNB: f64 = 0.05;
/// 合格块条件：块内卖方合计卖额（BNB）≥ 该值（较大幅度）。
pub const PURE_SELL_BUNDLE_BLOCK_MIN_SELL_BNB: f64 = 0.8;
/// 「纯卖捆绑砸盘块」回溯窗口（毫秒，as-of）：计数落在此窗口内。
pub const PURE_SELL_BUNDLE_BLOCK_WINDOW_MS: f64 = 30000.0;
/// 最近 30s 内合格「纯卖小额捆绑砸盘块」数量（0 = 无；as-of；缺证据 → None）。
pub const PURE_SELL_BUNDLE_BLOCK_COUNT_30S_KEY: &str = "pureSellBundleBlockCount30s";
/// 最近一个合格「纯卖小额捆绑砸盘块」距 now 秒数（as-of；从未出现/已滑出保留窗 → None）。
pub const SEC_SINCE_PURE_SELL_BUNDLE_BLOCK_KEY: &str = "secSincePureSellBundleBlock";

/// 外部机器学习模型（早期买点 XGBoost）推理得分；实验配置 `config.mlModel`
/// 启用模型时，回测/引擎在策略评估前由 `richer_strategy::ml_score::inject` 注入；
/// 未配置模型时该键为 null（引用它的条件 fail-closed 不触发）。
pub const ML_EARLY_SCORE_KEY: &str = "mlEarlyScore";

// ── 下跌腿内「≥4 钱包小额捆绑卖出块」计数（P49 C 口径门控，T547）──
/// 合格块条件：卖方钱包数 ≥ 该值（≥4，含 4）。
pub const DOWN_LEG_SMALL_SELL_BUNDLE_MIN_WALLETS: usize = 4;
/// 合格块条件：各卖方钱包该块卖额（BNB）中位 ≤ 该值（小额中位）。
pub const DOWN_LEG_SMALL_SELL_BUNDLE_MAX_MEDIAN_BNB: f64 = 0.20;
/// 合格块条件：各卖方钱包该块卖额最大值 ≤ 该值（每个钱包都小额）。
pub const DOWN_LEG_SMALL_SELL_BUNDLE_MAX_WALLET_BNB: f64 = 0.25;
/// 合格块条件：块内买入总额（BNB）≤ 该值（允许少量买盘混入）。
pub const DOWN_LEG_SMALL_SELL_BUNDLE_MAX_BUY_BNB: f64 = 0.25;
/// 合格块条件：块内卖方合计卖额（BNB）≥ 该值。
pub const DOWN_LEG_SMALL_SELL_BUNDLE_MIN_SELL_BNB: f64 = 0.30;
/// 下跌腿内合格块达到该次数即视为「多次小额捆绑砸盘」（P49 门控用 `< 3` 拦）。
pub const DOWN_LEG_SMALL_SELL_BUNDLE_BLOCK_MIN_COUNT: f64 = 3.0;
/// 最近 60s 最大跌幅下跌腿（峰→谷区间）内「≥4 钱包小额捆绑卖出块」数量（0=无；
/// 无下跌腿 → 0；缺证据 → None；as-of）。
pub const DOWN_LEG_SMALL_SELL_BUNDLE_BLOCK_COUNT_KEY: &str = "downLegSmallSellBundleBlockCount";

/// 单个块是否构成「纯卖小额捆绑砸盘块」：
/// - 卖方钱包数 ≥ 10（`sell_wallet_bnbs` 只收有限正数，逐钱包该块卖额合计）；
/// - 逐钱包卖额中位数（排序后上中位 `vals[n/2]`）≤ 0.25 BNB（小额）；
/// - 块内买入总额 `buy_bnb` ≤ 0.05 BNB（几乎无买入混入；非有限 → 不合格）；
/// - 卖方合计卖额 ≥ 0.8 BNB（较大幅度）。
pub fn pure_sell_bundle_block_qualifies(sell_wallet_bnbs: &[f64], buy_bnb: f64) -> bool {
    if !buy_bnb.is_finite() || buy_bnb > PURE_SELL_BUNDLE_BLOCK_MAX_BUY_BNB {
        return false;
    }
    let mut vals: Vec<f64> = sell_wallet_bnbs
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    if vals.len() < PURE_SELL_BUNDLE_BLOCK_MIN_WALLETS {
        return false;
    }
    let total: f64 = vals.iter().sum();
    if total < PURE_SELL_BUNDLE_BLOCK_MIN_SELL_BNB {
        return false;
    }
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = vals[vals.len() / 2];
    median <= PURE_SELL_BUNDLE_BLOCK_MAX_MEDIAN_BNB
}

/// 单个块是否构成「下跌腿内 ≥4 钱包小额捆绑卖出块」（P49 C 口径，T547）：
/// - 卖方钱包数 ≥ 4（只收有限正数，逐钱包该块卖额合计）；
/// - 逐钱包卖额中位数（排序后上中位 `vals[n/2]`）≤ 0.20 BNB；
/// - 逐钱包卖额最大值 ≤ 0.25 BNB（每个钱包都是小额）；
/// - 块内买入总额 `buy_bnb` ≤ 0.25 BNB（允许少量买盘混入；非有限 → 不合格）；
/// - 卖方合计卖额 ≥ 0.30 BNB。
pub fn small_sell_bundle_block_qualifies_down_leg<I: IntoIterator<Item = f64>>(
    sell_wallet_bnbs: I,
    buy_bnb: f64,
) -> bool {
    if !buy_bnb.is_finite() || buy_bnb > DOWN_LEG_SMALL_SELL_BUNDLE_MAX_BUY_BNB {
        return false;
    }
    let mut vals: Vec<f64> = sell_wallet_bnbs
        .into_iter()
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    if vals.len() < DOWN_LEG_SMALL_SELL_BUNDLE_MIN_WALLETS {
        return false;
    }
    let total: f64 = vals.iter().sum();
    if total < DOWN_LEG_SMALL_SELL_BUNDLE_MIN_SELL_BNB {
        return false;
    }
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = vals[vals.len() / 2];
    let max = vals[vals.len() - 1];
    median <= DOWN_LEG_SMALL_SELL_BUNDLE_MAX_MEDIAN_BNB
        && max <= DOWN_LEG_SMALL_SELL_BUNDLE_MAX_WALLET_BNB
}

/// 「最近下行腿」四元组。`drop_pct == None` = 缺证据（窗内可靠价点 < 2 或
/// now/window 非法）；`Some(0.0)` = 有证据但窗内无下跌（谷龄 None）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecentDownLegFactors {
    pub drop_pct: Option<f64>,
    pub sec: Option<f64>,
    pub speed_pct_per_sec: Option<f64>,
    pub trough_age_sec: Option<f64>,
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// 最近下行腿（as-of）：只看 `[now_ms - window_ms, now_ms]` 内可靠价点，按时间序
/// 扫描。维护「至今最高价」与其最近一次出现时刻作为腿起点（峰）；对每个更低价
/// 计算峰→谷跌幅 `drop=(p/peak-1)*100` 与耗时 `dt=ts-peak_ts`（同一时刻点
/// `dt<=0` 不计），取跌幅最大（最负）的一对；速度 = 跌幅% ÷ 耗时秒。
///
/// 小反弹不计入：谷底就是腿终点——谷后反弹既不扣减已发生的跌幅、也不增加耗时、
/// 不清零该腿（只要峰/谷仍在窗口内）；若之后创新低，则更新为更大跌幅的腿。
/// 缺证据（窗口内有效点 < 2 / now 非有限 / window ≤ 0）→ 四项 None。
pub fn recent_down_leg_factors(
    pairs: &[(f64, f64)],
    now_ms: f64,
    window_ms: f64,
) -> RecentDownLegFactors {
    match scan_recent_down_leg(pairs, now_ms, window_ms) {
        DownLegScan::Missing => RecentDownLegFactors {
            drop_pct: None,
            sec: None,
            speed_pct_per_sec: None,
            trough_age_sec: None,
        },
        DownLegScan::NoDownLeg => RecentDownLegFactors {
            drop_pct: Some(0.0),
            sec: Some(0.0),
            speed_pct_per_sec: Some(0.0),
            trough_age_sec: None,
        },
        DownLegScan::Found(d) => RecentDownLegFactors {
            drop_pct: Some(round2(d.drop_pct)),
            sec: Some(round2(d.sec)),
            speed_pct_per_sec: Some(round2(d.drop_pct / d.sec)),
            trough_age_sec: Some(round2((now_ms - d.trough_ts) / 1000.0)),
        },
    }
}

struct DownLegPair {
    drop_pct: f64,
    sec: f64,
    peak_ts: f64,
    trough_ts: f64,
}

enum DownLegScan {
    Missing,
    NoDownLeg,
    Found(DownLegPair),
}

fn scan_recent_down_leg(
    pairs: &[(f64, f64)],
    now_ms: f64,
    window_ms: f64,
) -> DownLegScan {
    if !now_ms.is_finite() || !window_ms.is_finite() || window_ms <= 0.0 {
        return DownLegScan::Missing;
    }
    let start = now_ms - window_ms;
    let pts: Vec<(f64, f64)> = pairs
        .iter()
        .copied()
        .filter(|&(ts, p)| {
            ts.is_finite() && p.is_finite() && p > 0.0 && ts >= start && ts <= now_ms
        })
        .collect();
    if pts.len() < 2 {
        return DownLegScan::Missing;
    }
    let mut peak_p = pts[0].1;
    let mut peak_ts = pts[0].0;
    // (drop_pct, sec, peak_ts, trough_ts)
    let mut best: Option<(f64, f64, f64, f64)> = None;
    for &(ts, p) in &pts[1..] {
        if p >= peak_p {
            peak_p = p;
            peak_ts = ts;
            continue;
        }
        let dt_ms = ts - peak_ts;
        if !(dt_ms > 0.0) {
            continue;
        }
        let drop = (p / peak_p - 1.0) * 100.0;
        if best.map_or(true, |b| drop < b.0) {
            best = Some((drop, dt_ms / 1000.0, peak_ts, ts));
        }
    }
    match best {
        Some((drop_pct, sec, peak_ts, trough_ts)) => DownLegScan::Found(DownLegPair {
            drop_pct,
            sec,
            peak_ts,
            trough_ts,
        }),
        None => DownLegScan::NoDownLeg,
    }
}

/// 最近 60s 最大跌幅下跌腿的峰/谷时刻 `(peak_ts, trough_ts)`（ms，as-of）；
/// 缺证据 / 窗内无下跌腿 → None（与 `recent_down_leg_factors` 同一扫描口径）。
pub fn recent_down_leg_span(
    pairs: &[(f64, f64)],
    now_ms: f64,
    window_ms: f64,
) -> Option<(f64, f64)> {
    match scan_recent_down_leg(pairs, now_ms, window_ms) {
        DownLegScan::Found(d) => Some((d.peak_ts, d.trough_ts)),
        _ => None,
    }
}

/// 全部派生合成因子键（条件校验 / 未知因子扫描 / 触发键过滤共用单一真相）。
pub const SYNTHETIC_DERIVED_FACTOR_KEYS: [&str; 13] = [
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
    ML_EARLY_SCORE_KEY,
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

    #[test]
    fn recent_down_leg_basic_peak_to_trough_and_rebound_ignored() {
        // 100@0s → 50@10s（−50%/10s = −5%/s）→ 小反弹 60@12s（不算）→ 保持到 now=20s
        let pairs = [(0.0, 100.0), (10_000.0, 50.0), (12_000.0, 60.0)];
        let f = recent_down_leg_factors(&pairs, 20_000.0, 60_000.0);
        assert_eq!(f.drop_pct, Some(-50.0));
        assert_eq!(f.sec, Some(10.0));
        assert_eq!(f.speed_pct_per_sec, Some(-5.0));
        // 谷底在 now−10s；谷后小反弹（+20%）不改写跌幅/速度，也不清零
        assert_eq!(f.trough_age_sec, Some(10.0));
    }

    #[test]
    fn recent_down_leg_new_low_extends_same_leg() {
        // 100@0s → 60@5s（−40%）→ 小反弹 70@8s → 新低 40@15s（峰→谷 −60%/15s = −4%/s）
        let pairs = [(0.0, 100.0), (5_000.0, 60.0), (8_000.0, 70.0), (15_000.0, 40.0)];
        let f = recent_down_leg_factors(&pairs, 15_000.0, 60_000.0);
        assert_eq!(f.drop_pct, Some(-60.0));
        assert_eq!(f.sec, Some(15.0));
        assert_eq!(f.speed_pct_per_sec, Some(-4.0));
        assert_eq!(f.trough_age_sec, Some(0.0));
    }

    #[test]
    fn recent_down_leg_later_faster_leg_wins_when_larger_drop() {
        // 100@0s → 90@10s（−10%）→ 95@12s（反弹恢复）→ 40@20s（从 95 起 −57.89%/8s，
        // 但从峰 100 起 −60%/20s 跌幅更大 → 取峰→谷腿 −60%/20s）
        let pairs = [(0.0, 100.0), (10_000.0, 90.0), (12_000.0, 95.0), (20_000.0, 40.0)];
        let f = recent_down_leg_factors(&pairs, 20_000.0, 60_000.0);
        assert_eq!(f.drop_pct, Some(-60.0));
        assert_eq!(f.sec, Some(20.0));
        assert_eq!(f.speed_pct_per_sec, Some(-3.0));
    }

    #[test]
    fn recent_down_leg_window_cutoff_and_trough_outside_window() {
        // 峰/谷在窗口之前：now=100s, window=60s → 只取 [40s, 100s] 内点 → 无下跌腿
        let pairs = [(0.0, 100.0), (10_000.0, 50.0), (50_000.0, 50.0), (80_000.0, 55.0)];
        let f = recent_down_leg_factors(&pairs, 100_000.0, 60_000.0);
        assert_eq!(f.drop_pct, Some(0.0));
        assert_eq!(f.sec, Some(0.0));
        assert_eq!(f.speed_pct_per_sec, Some(0.0));
        assert_eq!(f.trough_age_sec, None);
        // 同样的序列在 now=50s 时峰(0s)已被窗口裁掉，只剩 40s 起的平段 → 无腿；
        // now=40s 时峰/谷都在 [−20s, 40s] 内 → −50%/10s
        let f40 = recent_down_leg_factors(&pairs, 40_000.0, 60_000.0);
        assert_eq!(f40.drop_pct, Some(-50.0));
        assert_eq!(f40.trough_age_sec, Some(30.0));
    }

    #[test]
    fn pure_sell_bundle_block_qualifies_thresholds() {
        // 10 钱包各 0.1 → 合计 1.0 ≥0.8，中位 0.1 ≤0.25，买入 0 ≤0.05 → 合格
        let v: Vec<f64> = vec![0.1; 10];
        assert!(pure_sell_bundle_block_qualifies(&v, 0.0));
        assert!(pure_sell_bundle_block_qualifies(&v, 0.05));
        // 买入混入 >0.05 → 不合格
        assert!(!pure_sell_bundle_block_qualifies(&v, 0.051));
        assert!(!pure_sell_bundle_block_qualifies(&v, f64::NAN));
        // 钱包数 <10 → 不合格
        assert!(!pure_sell_bundle_block_qualifies(&vec![0.2; 9], 0.0));
        // 合计 <0.8 → 不合格
        assert!(!pure_sell_bundle_block_qualifies(&vec![0.07; 10], 0.0));
        // 中位 >0.25 → 不合格（10×0.3=3.0）
        assert!(!pure_sell_bundle_block_qualifies(&vec![0.3; 10], 0.0));
        // 含 0/负/非有限项被过滤后不足 10 钱包 → 不合格
        let mut bad = vec![0.1; 9];
        bad.extend([0.0, -1.0, f64::NAN]);
        assert!(!pure_sell_bundle_block_qualifies(&bad, 0.0));
        // 大钱包 + 多个小额钱包：中位按上中位取值
        let v2 = vec![0.02, 0.02, 0.02, 0.02, 0.02, 0.12, 0.13, 0.13, 0.14, 0.18, 0.30];
        assert_eq!(v2.len() / 2, 5);
        assert!(pure_sell_bundle_block_qualifies(&v2, 0.008));
    }

    #[test]
    fn recent_down_leg_monotonic_rise_and_missing_evidence() {
        // 单调上涨 → 有证据零值
        let up = [(0.0, 10.0), (5_000.0, 12.0), (10_000.0, 15.0)];
        let f = recent_down_leg_factors(&up, 10_000.0, 60_000.0);
        assert_eq!(f.drop_pct, Some(0.0));
        assert_eq!(f.trough_age_sec, None);
        // 窗内点数 < 2 → 缺证据四项 None
        let one = [(9_000.0, 10.0)];
        let fe = recent_down_leg_factors(&one, 10_000.0, 60_000.0);
        assert_eq!(fe.drop_pct, None);
        assert_eq!(fe.sec, None);
        assert_eq!(fe.speed_pct_per_sec, None);
        assert_eq!(fe.trough_age_sec, None);
        // now 非有限 / window 非法 → None
        assert_eq!(recent_down_leg_factors(&up, f64::NAN, 60_000.0).drop_pct, None);
        assert_eq!(recent_down_leg_factors(&up, 10_000.0, 0.0).drop_pct, None);
        // 坏点（非有限/≤0 价）被忽略
        let bad = [(0.0, 100.0), (1_000.0, 0.0), (2_000.0, 50.0), (3_000.0, f64::NAN)];
        let fb = recent_down_leg_factors(&bad, 3_000.0, 60_000.0);
        assert_eq!(fb.drop_pct, Some(-50.0));
        assert_eq!(fb.sec, Some(2.0));
    }

    #[test]
    fn small_sell_bundle_block_qualifies_down_leg_thresholds() {
        // ≥4 钱包、各小额、块卖 ≥0.30、块买 ≤0.25 → 合格
        let v = vec![0.10, 0.12, 0.15, 0.18]; // 合计 0.55，中位 0.15，最大 0.18
        assert!(small_sell_bundle_block_qualifies_down_leg(v.clone().into_iter(), 0.0));
        assert!(small_sell_bundle_block_qualifies_down_leg(v.clone().into_iter(), 0.25));
        // 块买 >0.25 → 不合格；非有限 → 不合格
        assert!(!small_sell_bundle_block_qualifies_down_leg(v.clone().into_iter(), 0.251));
        assert!(!small_sell_bundle_block_qualifies_down_leg(v.clone().into_iter(), f64::NAN));
        // 钱包数 <4 → 不合格
        assert!(!small_sell_bundle_block_qualifies_down_leg(vec![0.2; 3].into_iter(), 0.0));
        // 最大单钱包 >0.25 → 不合格（中位仍小）
        assert!(!small_sell_bundle_block_qualifies_down_leg(
            vec![0.1, 0.1, 0.1, 0.30].into_iter(),
            0.0
        ));
        // 中位 >0.20 → 不合格
        assert!(!small_sell_bundle_block_qualifies_down_leg(
            vec![0.21, 0.22, 0.23, 0.24].into_iter(),
            0.0
        ));
        // 合计 <0.30 → 不合格
        assert!(!small_sell_bundle_block_qualifies_down_leg(
            vec![0.05, 0.05, 0.05, 0.05].into_iter(),
            0.0
        ));
        // 0/负/非有限项被过滤；恰好 4 个有效钱包仍合格
        let mut mixed = vec![0.08, 0.09, 0.10, 0.11];
        mixed.extend([0.0, -1.0, f64::NAN]);
        assert!(small_sell_bundle_block_qualifies_down_leg(mixed.into_iter(), 0.2));
    }

    #[test]
    fn recent_down_leg_span_matches_factors() {
        // 100@0s → 50@10s（峰 0s → 谷 10s）→ 反弹 60@12s
        let pairs = [(0.0, 100.0), (10_000.0, 50.0), (12_000.0, 60.0)];
        assert_eq!(recent_down_leg_span(&pairs, 20_000.0, 60_000.0), Some((0.0, 10_000.0)));
        // 无下跌腿 / 缺证据 → None
        let up = [(0.0, 10.0), (5_000.0, 12.0)];
        assert_eq!(recent_down_leg_span(&up, 10_000.0, 60_000.0), None);
        let one = [(9_000.0, 10.0)];
        assert_eq!(recent_down_leg_span(&one, 10_000.0, 60_000.0), None);
        assert_eq!(recent_down_leg_span(&up, f64::NAN, 60_000.0), None);
    }
}
