//! trading-standard-rsi-v1 策略包结构校验（零 DB / 零网络）：
//! 五类别 × 上升/下跌 × 企稳/小反弹 四维 20 买腿；上升腿 fallLegSec<=0/NULL cards=8；
//! 下跌腿 cards=3（企稳 fallLegSec>=5 / 小反弹 fallLegSec>0）；
//! 企稳支 vs 小反弹支按 reboundFromPostPeakLowPct 互斥拆分；
//! 所有买腿保留 uniqueTraderCount / tailBuy* / fallLegMaxDrop3sPct / dipTriggerDropPct / max10sDropPct 过滤。

use std::path::PathBuf;

use richer_strategy::strategy::constants::FactorKeySets;
use richer_strategy::strategy::validate::validate_pack;
use richer_strategy::JsVal;

const P20_C_GATE_CLAUSE: &str =
    " AND (downLegSmallSellBundleBlockCount IS NULL OR downLegSmallSellBundleBlockCount < 3)";
const P20_C_GATE_DESC_SUFFIX: &str =
    "；另加 C 口径门控：下跌腿内 ≥4 钱包小额捆绑卖出块 <3 次（downLegSmallSellBundleBlockCount，T547/T548）。";

const HIGH_MC_AGE_SUFFIX: &str = " AND (marketCap IS NULL OR marketCap < 25 OR tokenAgeSec > 150)";
/// v63 起主包/r4 P47 追加的回撤/急跌过滤尾子句（T554）。
const P47_V63_CLAUSE: &str = " AND mcapFromPeakPct >= 30 AND max5sDropPct >= 20 AND max5sDropPct <= 50";
const P47_V63_DESC_SUFFIX: &str = "；另加回撤/急跌过滤（T554）：距峰回撤 mcapFromPeakPct ≥ 30%（回撤太小不买）、5 秒最大跌幅 max5sDropPct ∈ [20, 50]%（<20% 跌幅太小不行，>50% 跌幅过大属庄家作恶）。";

/// v60 起主包 P20 追加 C 口径门控（条件末子句 + 描述尾句）；
/// 与历史候选包（v55 基线快照）逐字对比前先剥掉这两处。
fn strip_p20_c_gate_from_leg(mut leg: serde_json::Value) -> serde_json::Value {
    if let Some(c) = leg["condition"].as_str() {
        let c = c.strip_suffix(P47_V63_CLAUSE).unwrap_or(c);
        if let Some(stripped) = c.strip_suffix(HIGH_MC_AGE_SUFFIX) {
            leg["condition"] = serde_json::Value::String(stripped.to_string());
        } else if c != leg["condition"].as_str().unwrap() {
            leg["condition"] = serde_json::Value::String(c.to_string());
        }
    }
    if leg["priority"].as_i64() == Some(20) {
        if let Some(c) = leg["condition"].as_str() {
            if let Some(stripped) = c.strip_suffix(P20_C_GATE_CLAUSE) {
                leg["condition"] = serde_json::Value::String(stripped.to_string());
            }
        }
        if let Some(d) = leg["description"].as_str() {
            if let Some(stripped) = d.strip_suffix(P20_C_GATE_DESC_SUFFIX) {
                // v60 把原描述末尾的「。」替换为「；另加 C 口径门控…。」，剥回时补回「。」
                leg["description"] = serde_json::Value::String(format!("{stripped}。"));
            }
        }
    }
    if leg["priority"].as_i64() == Some(47) {
        if let Some(d) = leg["description"].as_str() {
            if let Some(stripped) = d.strip_suffix(P47_V63_DESC_SUFFIX) {
                leg["description"] = serde_json::Value::String(format!("{stripped}。"));
            }
        }
    }
    leg
}

fn strip_p20_c_gate_from_legs(v: &serde_json::Value) -> serde_json::Value {
    let mut out = v.clone();
    if let Some(legs) = out["definition"]["buyLegs"].as_array_mut() {
        for l in legs.iter_mut() {
            let stripped = strip_p20_c_gate_from_leg(l.clone());
            *l = stripped;
        }
    }
    out
}

const REVERSAL_NOISE_GUARD_CLAUSE: &str = " AND ((entryRsiLife IS NULL OR entryRsiLife > 35 OR entryDrawdownFromHighest IS NULL OR entryDrawdownFromHighest > -30) OR (priceVsPrevBlockClosePct <= -0.5 AND curBlockTotalBnb >= 0.02)))";

/// v61 起主包/r4 的 RSI 反转 B/C 卖腿追加低位买入噪声触发护栏（条件末子句）；
/// 与历史候选包卖腿对比前先剥掉该子句。
fn strip_reversal_noise_guard_from_sell_legs(v: &serde_json::Value) -> serde_json::Value {
    let mut out = v.clone();
    if let Some(arr) = out.as_array_mut() {
        for leg in arr.iter_mut() {
            let id = leg["id"].as_str().unwrap_or("").to_string();
            if id == "rsiExhaustReversal" || id == "rsiExhaustLateReversal" {
                if let Some(c) = leg["condition"].as_str() {
                    if let Some(stripped) = c.strip_suffix(REVERSAL_NOISE_GUARD_CLAUSE) {
                        leg["condition"] = serde_json::Value::String(format!("{stripped})"));
                    }
                }
            }
            let id2 = leg["id"].as_str().unwrap_or("").to_string();
            if id2 == "rsiExhaustStall" || id2 == "rsiExhaustReversal" || id2 == "rsiExhaustLateReversal" {
                if let Some(c) = leg["condition"].as_str().map(|s| s.to_string()) {
                    for x in [8usize, 6, 15] {
                        let prefix = format!(
                            "(((entryMarketCap >= 25 AND reboundFromBuyLowPct >= {x}) OR ((entryMarketCap IS NULL OR entryMarketCap < 25) AND profitPercent >= {x})) AND "
                        );
                        if let Some(rest) = c.strip_prefix(&prefix) {
                            leg["condition"] = serde_json::Value::String(format!("(profitPercent >= {x} AND {rest}"));
                        }
                    }
                }
            }
        }
    }
    out
}

#[test]
fn rsi_pack_v8_validates_and_carries_filters() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read rsi pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse rsi pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let ks = FactorKeySets::baseline();
    let res = validate_pack(&def, &ks);
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);

    let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs array");
    // 2026-12-29 v51：20 条通用买腿按 4 个分支合并为 OR-tokenType 腿（10 买腿）；v53：+P47 前期点位 → 11 买腿；v54：+P48 冷门币 H3 → 12 买腿；
    // 2026-12-30 v58：+P49 低位买盘承接（patternType low_rsi_absorption）→ 13 买腿
    assert_eq!(legs.len(), 13, "4 分支通用腿 + early-mm P40 + hl2v2 P42/43/44 + hot-pullback P45 + bpull3 P46 + 前期点位 P47 + 冷门币 P48 + 低位买盘承接 P49 = 13 买腿");
    let prios: Vec<i64> = legs.iter().map(|l| l["priority"].as_i64().unwrap()).collect();
    assert_eq!(prios, vec![20, 25, 30, 35, 40, 42, 43, 44, 45, 46, 47, 48, 49]);
    let branch_prefix = "(tokenType == \"strong_market_maker\" OR (tokenType == \"market_maker_late\" AND marketCap < 25) OR tokenType == \"market_maker_regular\" OR tokenType == \"suspected_market_maker\" OR tokenType == \"popular\") AND tradableAgeSec >= 12 AND ";
    assert!(
        legs[0]["condition"]
            .as_str()
            .unwrap()
            .ends_with(&format!("{P20_C_GATE_CLAUSE}{HIGH_MC_AGE_SUFFIX}")),
        "v62 P20 条件须以 C 口径门控子句 + 高市值年龄门槛子句结尾: {}",
        legs[0]["condition"]
    );
    for l in legs {
        let cond = l["condition"].as_str().unwrap();
        if l["priority"].as_i64() == Some(47) {
            assert!(
                cond.ends_with(&format!("{HIGH_MC_AGE_SUFFIX}{P47_V63_CLAUSE}")),
                "v63 P47 须以高市值年龄门槛 + 回撤/急跌过滤尾子句结尾: {cond}"
            );
        } else {
            assert!(
                cond.ends_with(HIGH_MC_AGE_SUFFIX),
                "v62 全部买腿须以高市值 tokenAgeSec > 150 子句结尾: {}",
                l["condition"]
            );
        }
    }
    let shapes = [(8, true, true), (8, true, false), (3, false, true), (3, false, false)];
    for (i, (cards, is_rise, is_stab)) in shapes.into_iter().enumerate() {
        let l = &legs[i];
        let c = l["condition"].as_str().expect("condition");
        assert!(c.starts_with(branch_prefix), "v51 通用合并腿前缀: {c}");
        assert_eq!(l["cards"].as_i64().unwrap(), cards, "通用合并腿 cards");
        assert_eq!(l["signalGate"], serde_json::json!({"maxTriggers": 3, "triggerCooldownSec": 3}));
        assert!(l.get("maxExecutions").is_none(), "通用合并腿不设 maxExecutions");
        assert!(!c.contains("tokenType == \"strong_market_maker\" AND "), "不得残留单类型前缀: {c}");
        for need in [
            "famousBuySharePct >= 3",
            "(uniqueTraderCount >= 21)",
            "(tailBuyBnb4s >= 0.0099)",
            "(tailBuyShare4s IS NULL OR ((actTotalBnb >= 5 OR actTotalBnb15s >= 6) AND tailBuyShare4s >= 0.08) OR ((actTotalBnb < 5 AND (actTotalBnb15s < 6 OR actTotalBnb15s IS NULL)) AND tailBuyShare4s >= 0.02))",
            "(fallLegMaxDrop3sPct IS NULL OR fallLegMaxDrop3sPct <= 26.23)",
            "(dipTriggerDropPct >= -23.68)",
            "(max10sDropPct < 65)",
            "idleSecSinceLastSubstantialTick < 1.9",
            "(famousSell30ToLifetimePct IS NULL OR famousSell30ToLifetimePct < 40)",
            "tokenAgeAtHighestPriceSec >= 10",
        ] {
            assert!(c.contains(need), "v51 合并腿 P{} 缺子句 {need}: {c}", l["priority"]);
        }
        if is_stab {
            assert!(c.contains("sellStreakBlocks <= 1 AND reboundFromPostPeakLowPct < 5"), "企稳支: {c}");
            assert!(c.contains("chg5Pct <= 0 AND chg5Pct > -25"), "企稳支: {c}");
            assert!(c.contains("(rsiLife <= 35 OR (rsiLife <= 48 AND (currentVsLaunchPct <= 60 OR tradedBlkCount <= 8)))"), "企稳支 RSI: {c}");
            assert!(!c.contains("reboundFromPostPeakLowPct >= 5"), "企稳支不带小反弹下界: {c}");
            assert!(!c.contains("rsiLife > rsiLifePrev"), "企稳支不要求 RSI 回升: {c}");
        } else {
            assert!(c.contains("reboundFromPostPeakLowPct >= 5 AND reboundFromPostPeakLowPct <= 15"), "小反弹支: {c}");
            assert!(c.contains("priceVsPrevBlockClosePct > 0 AND priceVsPrevBlockClosePct <= 2.5"), "小反弹支: {c}");
            assert!(c.contains("rsiLife > rsiLifePrev"), "小反弹支: {c}");
            assert!(!c.contains("sellStreakBlocks <= 1"), "小反弹支不带连续卖块守卫: {c}");
            assert!(c.contains("curBlockBuyBnb >= 0.05"), "小反弹支须带 curBlockBuyBnb >= 0.05: {c}");
        }
        if is_rise {
            assert!(c.contains("(fallLegSec <= 0 OR fallLegSec IS NULL)"), "上升腿 fallLegSec 守卫: {c}");
            assert!(!c.contains("smartCopyWalletCircPct"), "上升腿不加 smartCopy 过滤: {c}");
        } else {
            assert!(!c.contains("(fallLegSec <= 0 OR fallLegSec IS NULL)"), "下跌腿不含上升守卫: {c}");
            if is_stab {
                assert!(c.contains("(fallLegSec >= 5)"), "企稳下跌腿排除刚开跌短腿: {c}");
            } else {
                assert!(c.contains("fallLegSec > 0"), "小反弹下跌腿 fallLegSec 守卫: {c}");
            }
            assert!(!c.contains("smartCopyWalletCircPct"), "下跌腿不挂 smartCopy 过滤: {c}");
        }
    }
    // ── v55（2026-12-29 T529 全量 13 窗 opt55 落主包）：P30 尾加块均量绝对门槛 ──
    let p30_c = legs[2]["condition"].as_str().expect("P30 condition");
    assert!(
        p30_c.ends_with(&format!(" AND (blockVolMa3Bnb IS NULL OR blockVolMa3Bnb < 0.14){HIGH_MC_AGE_SUFFIX}")),
        "v55 P30 尾部须带 blockVolMa3Bnb 坏点位过滤（v62 后接年龄门槛）: {p30_c}"
    );
    // ── v38 新增买腿契约（2026-12-27 用户裁定落定两个买入臂）──
    let new_legs = &legs[4..];
    let new_prios: Vec<i64> = new_legs.iter().map(|l| l["priority"].as_i64().unwrap()).collect();
    assert_eq!(new_prios, vec![40, 42, 43, 44, 45, 46, 47, 48, 49]);
    // P40 early-mm：market_maker_early 早期首波浅洗翻阳确认（cards 4 / maxExec 1 / signalGate 2,3）
    let em = &new_legs[0];
    let em_c = em["condition"].as_str().expect("early-mm condition");
    assert_eq!(em["cards"], serde_json::json!(4));
    assert_eq!(em["maxExecutions"], serde_json::json!(1));
    assert_eq!(em["signalGate"], serde_json::json!({"maxTriggers": 2, "triggerCooldownSec": 3}));
    assert!(em_c.starts_with("tokenType == \"market_maker_early\" AND tradableAgeSec >= 4 AND tradableAgeSec <= 45 AND tradedBlkCount >= 8 AND tradedBlkCount <= 28"), "early-mm 前缀/时间窗: {em_c}");
    for need in [
        "currentVsLaunchPct >= 20 AND currentVsLaunchPct <= 130",
        "marketCap >= 5.5 AND marketCap <= 12.5",
        "athVsLaunchPct >= 45",
        "mcapFromPeakPct >= 10 AND mcapFromPeakPct <= 30",
        "max10sDropPct < 45",
        "rsiLife >= 32 AND rsiLife <= 54 AND rsiLife > rsiLifePrev",
        "sellStreakBlocks <= 1",
        "curBlockSellSharePct <= 45",
        "curBlockSellBundleDump == 0",
        "priceVsPrevBlockClosePct > 0 AND priceVsPrevBlockClosePct <= 4.0",
        "(curBlkRecoveryRatio >= 0.55 OR curBlockSellSharePct <= 15)",
        "tailBuyBnb4s >= 0.03",
        "tailBuyShare4s IS NULL OR ((actTotalBnb >= 5 OR actTotalBnb15s >= 6) AND tailBuyShare4s >= 0.08) OR ((actTotalBnb < 5 AND (actTotalBnb15s < 6 OR actTotalBnb15s IS NULL)) AND tailBuyShare4s >= 0.02)",
        "lifetimeBuyVolumeBnb >= 2.5",
        "uniqueTraderCount >= 14",
        "holdersExDust >= 10",
        "maxBlockBuyCircPct <= 62.8",
        "famousBuySharePct >= 3",
    ] {
        assert!(em_c.contains(need), "early-mm 缺子句 {need}: {em_c}");
    }
    assert!(em_c.ends_with(HIGH_MC_AGE_SUFFIX), "v62 early-mm 须带高市值年龄门槛尾子句: {em_c}");
    assert!(!em_c.contains(" age ") && !em_c.contains("age >= ") && !em_c.contains("age <= "), "early-mm 不得带分钟 age 子句（preFilter 旧坑）: {em_c}");
    // P42/43/44 hl2v2：深回撤二波 higher-low（secSinceLastExit IS NULL / maxExecutions 1 / cards 6）
    let hl_prefixes = [
        "tokenType == \"market_maker_late\" AND secSinceLastExit IS NULL AND marketCap < 25 AND ",
        "tokenType == \"popular\" AND secSinceLastExit IS NULL AND famousBuySharePct >= 3 AND ",
        "tokenType == \"suspected_market_maker\" AND secSinceLastExit IS NULL AND actTotalBnb30s >= 2.4 AND bundle2WalletBnbSharePct >= 50 AND firstBlockBuySupplyPct < 25 AND ",
    ];
    for (idx, l) in new_legs[1..4].iter().enumerate() {
        let c = l["condition"].as_str().expect("hl2v2 condition");
        assert_eq!(l["cards"], serde_json::json!(6));
        assert_eq!(l["maxExecutions"], serde_json::json!(1));
        assert_eq!(l["signalGate"], serde_json::json!({"maxTriggers": 3, "triggerCooldownSec": 3}));
        assert!(c.starts_with(hl_prefixes[idx]), "hl2v2 腿[{idx}] 前缀: {c}");
        for need in [
            "tradableAgeSec >= 12",
            "reboundFromPostPeakLowPct > 15",
            "riseLegAmplPct >= 5 AND riseLegAmplPct <= 15",
            "mcapFromPeakPct >= 10 AND mcapFromPeakPct <= 35",
            "OR mcapFromPeakPct >= 14)",
            "priceVsPrevBlockClosePct > 0 AND priceVsPrevBlockClosePct <= 3.5",
            "(rsiLife <= 42 OR (rsiLife <= 52 AND currentVsLaunchPct <= 120))",
            "uniqueTraderCount >= 21",
            "tailBuyBnb4s >= 0.015",
            "(tailBuyShare4s IS NULL OR ((actTotalBnb >= 5 OR actTotalBnb15s >= 6) AND tailBuyShare4s >= 0.08) OR ((actTotalBnb < 5 AND (actTotalBnb15s < 6 OR actTotalBnb15s IS NULL)) AND tailBuyShare4s >= 0.02))",
            "(fallLegMaxDrop3sPct IS NULL OR fallLegMaxDrop3sPct <= 26.23)",
            "(max10sDropPct IS NULL OR max10sDropPct < 60)",
            "maxBlockBuyCircPct <= 62.8",
            "famousBuySharePct >= 3",
        ] {
            assert!(c.contains(need), "hl2v2 腿[{idx}] 缺子句 {need}: {c}");
        }
    }
    // 2026-12-27 四窗 A/B：删除 profitLockExit 5 腿（卖 30→25），走 RSI + 其余止损腿
    // 2026-12-27 agy 审计 P0-1：删除 4 条恒被卖门拒的 weakZhuang* 死检测腿（卖 25→21）
    // 2026-12-27 主包 v37：RSI 卖腿 rsiUptrendExhaust 拆为 3 条独立卖腿（+2 → 卖 23 腿）并落 splitref 分支A/C 修正
    // ── v40 新增买腿契约（2026-12-28 落定：hot_uptrend_pullback）──
    let hp = &new_legs[4];
    let hp_c = hp["condition"].as_str().expect("hot-pullback condition");
    assert_eq!(hp["priority"], serde_json::json!(45));
    assert_eq!(hp["cards"], serde_json::json!(4));
    assert_eq!(hp["maxExecutions"], serde_json::json!(1));
    assert_eq!(hp["signalGate"], serde_json::json!({"maxTriggers": 3, "triggerCooldownSec": 3}));
    assert!(
        hp_c.contains("(tokenType == \"market_maker_late\" AND marketCap < 25)"),
        "v42：P45 的 market_maker_late 分支须带 marketCap < 25 上限: {hp_c}"
    );
    for need in [
        "tradableAgeSec >= 12",
        "tokenAgeSec >= 8 AND tokenAgeSec <= 60",
        "actTotalBnb30s >= 12 AND actTradesPerSec30s >= 2.5",
        "postPeakLowAgeSec >= 3 AND postPeakLowAgeSec <= 20",
        "mcapFromPeakPct >= 15 AND mcapFromPeakPct <= 55",
        "rsiLife <= 50",
        "peakMcapBnb <= 30",
        "firstBlockBuySupplyPct <= 15",
        "sbEqBnbPairCount == 0",
        "famousBuySharePct >= 3",
    ] {
        assert!(hp_c.contains(need), "hot-pullback P45 缺子句 {need}: {hp_c}");
    }
    // ── v50 新增买腿（2026-12-29 bpull3 合并进主包 P46）──
    let b46 = &new_legs[5];
    let b46_c = b46["condition"].as_str().expect("bpull3 condition");
    assert_eq!(b46["priority"], serde_json::json!(46));
    assert_eq!(b46["cards"], serde_json::json!(4));
    assert_eq!(b46["maxExecutions"], serde_json::json!(1));
    assert_eq!(b46["signalGate"], serde_json::json!({"maxTriggers": 3, "triggerCooldownSec": 3}));
    for need in [
        "tokenType == \"strong_market_maker\"",
        "tokenType == \"market_maker_late\"",
        "tokenType == \"market_maker_regular\"",
        "tokenType == \"market_maker_early\"",
        "tokenType == \"suspected_market_maker\"",
        "tokenType == \"popular\"",
        "tradableAgeSec >= 12",
        "tokenAgeSec >= 15",
        "marketCap < 15",
        "rsiLife <= 30",
        "rsiLife > rsiLifePrev",
        "priceVsPrevBlockClosePct > 0",
        "tailBuyBnb4s >= 0.0099",
        "uniqueTraderCount >= 21",
        "minMaxBlockSpan >= 40",
        "evenClusterHoldCircPct <= 41.9",
        "postPeakLiqPct >= 12",
        "tradedBlkWin30s >= 30",
        "(notoriousWalletSupplyPct IS NULL OR notoriousWalletSupplyPct < 2.4)",
        "(fallLegDepthPctFlex IS NULL OR fallLegDepthPctFlex > 27.5)",
        "(trendSlope IS NULL OR trendSlope > -0.15)",
    ] {
        assert!(b46_c.contains(need), "v52/v55 P46 缺子句 {need}: {b46_c}");
    }
    // ── v53 新增买腿（2026-12-29 前期点位 P47，earlyv4 落主包）──
    let ep = &new_legs[6];
    let ep_c = ep["condition"].as_str().expect("early point condition");
    assert_eq!(ep["priority"], serde_json::json!(47));
    assert_eq!(ep["cards"], serde_json::json!(4));
    assert_eq!(ep["maxExecutions"], serde_json::json!(1));
    assert_eq!(ep["signalGate"], serde_json::json!({"maxTriggers": 3, "triggerCooldownSec": 3}));
    for need in [
        "tokenType == \"strong_market_maker\"",
        "tokenType == \"market_maker_late\"",
        "tokenType == \"market_maker_regular\"",
        "tokenType == \"market_maker_early\"",
        "tokenType == \"suspected_market_maker\"",
        "tokenType == \"popular\"",
        "tradableAgeSec >= 2 AND tradableAgeSec < 12",
        "tokenAgeSec <= 60",
        "marketCap < 15",
        "rsiLife <= 30",
        "rsiLife > rsiLifePrev",
        "priceVsPrevBlockClosePct > 0",
        "chg3Pct > -38",
        "launchFirstWaveWallets > 5",
        "currentVsLaunchPct > 42",
        "curBlockTotalBnb > 0.0424",
    ] {
        assert!(ep_c.contains(need), "v53 P47 缺子句 {need}: {ep_c}");
    }
    let earlyv4_c = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1-earlyv4.json"))
        .map(|t| serde_json::from_str::<serde_json::Value>(&t).unwrap()["definition"]["buyLegs"][0]["condition"].as_str().unwrap().to_string())
        .unwrap();
    assert_eq!(
        ep_c.to_string(),
        format!("{earlyv4_c} AND (singleSellerBlockSellBnb IS NULL OR singleSellerBlockSellBnb > 0.6){HIGH_MC_AGE_SUFFIX}{P47_V63_CLAUSE}"),
        "v63 P47 条件须为 earlyv4 条件 + v56 单卖方块过滤子句 + v62 年龄尾子句 + v63 回撤/急跌过滤子句"
    );
    // ── v54 新增买腿（2026-12-29 冷门币 P48，H3 落主包）──
    let cold = &new_legs[7];
    let cold_c = cold["condition"].as_str().expect("cold H3 condition");
    assert_eq!(cold["priority"], serde_json::json!(48));
    assert_eq!(cold["cards"], serde_json::json!(8));
    assert!(cold["maxExecutions"].is_null(), "P48 不设 maxExecutions 上限（与 H3 候选一致）");
    assert_eq!(cold["signalGate"], serde_json::json!({"maxTriggers": 3, "triggerCooldownSec": 3}));
    assert!(cold_c.starts_with("tokenType == \"cold\" AND "), "P48 须仅针对 cold: {cold_c}");
    for need in [
        "tradableAgeSec >= 12",
        "famousBuySharePct >= 3",
        "curBlockSellSharePct <= 55",
        "curBlockSellBundleDump == 0",
        "tailBuyBnb4s >= 0.05",
        "dipTriggerDropPct >= -23.68",
        "max10sDropPct < 65",
        "idleSecSinceLastSubstantialTick < 1.9",
        "sinceLastFamousBigBuySec <= 30",
        "devHoldSupplyPct <= 0",
        "marketCap <= 10",
        "tradedBlkCount >= 8",
    ] {
        assert!(cold_c.contains(need), "v54 P48 缺子句 {need}: {cold_c}");
    }
    let cold_h3_c = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1-cold-h3.json"))
        .map(|t| serde_json::from_str::<serde_json::Value>(&t).unwrap()["definition"]["buyLegs"][0]["condition"].as_str().unwrap().to_string())
        .unwrap();
    assert_eq!(
        cold_c.to_string(),
        format!("{cold_h3_c} AND (recentFamousSellBnb IS NULL OR recentFamousSellBnb < 0.15){HIGH_MC_AGE_SUFFIX}"),
        "v56 P48 条件须为 cold-h3 条件 + v56 famous 近卖过滤子句 + v62 年龄尾子句"
    );
    let sell_legs = v["definition"]["sellLegs"].as_array().expect("sellLegs array");
    // 2026-12-28 v41：6 窗 A/B 通过后删除全部 14 条含 fallLegSec* 的下跌止损 A/B/F/地板卖腿
    // （23 → 9：stallStop / hardStopLoss / graduationTakeProfit1 / profitTakeProfit100 /
    //  entrySmallSellBundleExit / highProfitNoBackingExit / rsiExhaustStall / rsiExhaustReversal /
    //  rsiExhaustLateReversal）
    assert_eq!(sell_legs.len(), 9, "v41 已删除 14 条 fallLegSec* 下跌止损卖腿（23→9）");
    assert!(
        sell_legs
            .iter()
            .all(|l| !l["condition"].as_str().unwrap_or("").contains("fallLegSec")),
        "v41 不应残留 fallLegSec* 下跌止损卖腿"
    );
    let sell_ids: Vec<&str> = sell_legs
        .iter()
        .map(|l| l["id"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        sell_ids,
        vec![
            "stallStop",
            "hardStopLoss",
            "graduationTakeProfit1",
            "profitTakeProfit100",
            "entrySmallSellBundleExit",
            "highProfitNoBackingExit",
            "rsiExhaustStall",
            "rsiExhaustReversal",
            "rsiExhaustLateReversal",
        ],
        "v41 卖腿集合/顺序锁定"
    );
    assert!(
        sell_legs.iter().all(|l| l["id"] != "rsiUptrendExhaust"),
        "旧合并 RSI 卖腿 rsiUptrendExhaust 应已被拆分替换"
    );
    let stall = sell_legs.iter().find(|l| l["id"] == "rsiExhaustStall").expect("rsiExhaustStall");
    assert_eq!(stall["priority"], serde_json::json!(10));
    let stall_c = stall["condition"].as_str().expect("stall condition");
    assert!(stall_c.contains("curBlockSellSharePct >= 50"), "分支A 须用相对口径 curBlockSellSharePct >= 50: {stall_c}");
    assert!(!stall_c.contains("curBlockBuyBnb"), "分支A 不再用绝对口径 curBlockBuyBnb: {stall_c}");
    assert!(stall_c.starts_with("(((entryMarketCap >= 25 AND reboundFromBuyLowPct >= 8) OR ((entryMarketCap IS NULL OR entryMarketCap < 25) AND profitPercent >= 8)) AND tradedBlkChg10Pct >= 6"), "v62 分支A 高市值 rebound/低市值 profit 条件: {stall_c}");
    assert!(stall_c.contains("rsiLife >= 60"), "分支A 须带 rsiLife >= 60: {stall_c}");
    let rev = sell_legs.iter().find(|l| l["id"] == "rsiExhaustReversal").expect("rsiExhaustReversal");
    assert_eq!(rev["priority"], serde_json::json!(11));
    let rev_c = rev["condition"].as_str().expect("rev condition");
    assert!(rev_c.starts_with("(((entryMarketCap >= 25 AND reboundFromBuyLowPct >= 6) OR ((entryMarketCap IS NULL OR entryMarketCap < 25) AND profitPercent >= 6)) AND tradedBlkChg10Pct >= 4"), "v62 分支B 高市值 rebound/低市值 profit 条件: {rev_c}");
    assert!(rev_c.contains("priceVsPrevBlockClosePct < 0 AND rsiLife < rsiLifePrev"), "分支B 条件: {rev_c}");
    let late = sell_legs.iter().find(|l| l["id"] == "rsiExhaustLateReversal").expect("rsiExhaustLateReversal");
    assert_eq!(late["priority"], serde_json::json!(12));
    let late_c = late["condition"].as_str().expect("late condition");
    assert!(late_c.starts_with("(((entryMarketCap >= 25 AND reboundFromBuyLowPct >= 15) OR ((entryMarketCap IS NULL OR entryMarketCap < 25) AND profitPercent >= 15)) AND tradedBlkChg10Pct >= 4"), "v62 分支C 高市值 rebound/低市值 profit + 上涨前提: {late_c}");
    assert!(late_c.contains("blockVolShrinkPct <= 70"), "分支C 条件: {late_c}");
    assert!(rev_c.ends_with(REVERSAL_NOISE_GUARD_CLAUSE), "v61 分支B 须以低位买入噪声触发护栏结尾: {rev_c}");
    assert!(late_c.ends_with(REVERSAL_NOISE_GUARD_CLAUSE), "v61 分支C 须以低位买入噪声触发护栏结尾: {late_c}");
    for l in [stall, rev, late] {
        assert_eq!(l["action"], serde_json::json!("sell"));
        assert_eq!(l["cards"], serde_json::json!("all"));
        assert_eq!(l["cooldownSec"], serde_json::json!(10));
        assert_eq!(l["bypassDebounce"], serde_json::json!(true));
    }
    assert!(
        sell_legs.iter().all(|l| !l["id"].as_str().unwrap_or("").starts_with("profitLockExit")),
        "不应残留 profitLockExit 卖腿"
    );
    assert!(
        sell_legs.iter().all(|l| !l["id"].as_str().unwrap_or("").starts_with("weakZhuang")),
        "不应残留恒被门拒的 weakZhuang* 死检测腿"
    );
    // 2026-12-27 T478 落定：hardStopLoss 腿 cumulativeLossLockPct=-22（单票累计亏损≤-22% 禁止再买）
    let stop = sell_legs
        .iter()
        .find(|l| l["id"] == "hardStopLoss")
        .expect("hardStopLoss 卖腿");
    assert_eq!(stop["cumulativeLossLockPct"], serde_json::json!(-22));
    assert!(
        sell_legs
            .iter()
            .all(|l| l["id"] == "hardStopLoss" || l.get("cumulativeLossLockPct").is_none()),
        "仅 hardStopLoss 带 cumulativeLossLockPct"
    );
}

#[test]
fn tbscale_candidate_pack_validates_and_tiers_tail_buy_share() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-tbscale.json"),
    )
    .expect("read tbscale pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse tbscale pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let ks = FactorKeySets::baseline();
    let res = validate_pack(&def, &ks);
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);

    let tier = "(tailBuyShare4s IS NULL OR (actTotalBnb >= 5 AND tailBuyShare4s >= 0.08) OR (actTotalBnb >= 2 AND actTotalBnb < 5 AND tailBuyShare4s >= 0.03) OR ((actTotalBnb < 2 OR actTotalBnb IS NULL) AND tailBuyShare4s >= 0.00667))";
    let old = "(tailBuyShare4s IS NULL OR tailBuyShare4s >= 0.00667)";
    let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(legs.len(), 25, "买腿 25 条");
    let mut tiered = 0;
    for l in legs {
        let c = l["condition"].as_str().expect("condition");
        assert!(!c.contains(old), "旧单线 share 子句应全部替换: prio {}", l["priority"]);
        if c.contains(tier) {
            tiered += 1;
        } else {
            assert_eq!(l["priority"], serde_json::json!(45), "仅 P45 不带 tail 条件");
        }
    }
    assert_eq!(tiered, 24, "20 通用 + P40(补) + P42/43/44 = 24 条带三档 share 子句");
    let p40 = legs.iter().find(|l| l["priority"] == serde_json::json!(40)).expect("P40");
    let p40_c = p40["condition"].as_str().expect("P40 condition");
    assert!(
        p40_c.contains("tailBuyBnb4s >= 0.03 AND (tailBuyShare4s IS NULL OR (actTotalBnb >= 5"),
        "P40 须在 tailBuyBnb4s >= 0.03 后追加三档 share 条件: {p40_c}"
    );
    assert_eq!(v["definition"]["sellLegs"].as_array().unwrap().len(), 9, "卖腿 9 条沿用主包");
}

#[test]
fn tbshare_candidate_pack_validates_and_high_liq_share_gate() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-tbshare.json"),
    )
    .expect("read tbshare pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse tbshare pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
    let tier = "(tailBuyShare4s IS NULL OR (actTotalBnb >= 5 AND tailBuyShare4s >= 0.08) OR ((actTotalBnb < 5 OR actTotalBnb IS NULL) AND tailBuyShare4s >= 0.00667))";
    let old = "(tailBuyShare4s IS NULL OR tailBuyShare4s >= 0.00667)";
    let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(legs.len(), 25);
    let mut tiered = 0;
    for l in legs {
        let c = l["condition"].as_str().expect("condition");
        assert!(!c.contains(old), "旧单线 share 子句应全部替换: prio {}", l["priority"]);
        if c.contains(tier) { tiered += 1; } else { assert_eq!(l["priority"], serde_json::json!(45)); }
    }
    assert_eq!(tiered, 24, "20 通用 + P40(补) + P42/43/44 = 24 条带高分档 share 子句");
    assert!(legs.iter().find(|l| l["priority"] == serde_json::json!(40)).unwrap()["condition"]
        .as_str().unwrap().contains("tailBuyBnb4s >= 0.03 AND (tailBuyShare4s IS NULL OR (actTotalBnb >= 5"));
    assert_eq!(v["definition"]["sellLegs"].as_array().unwrap().len(), 9);
}

#[test]
fn tbconfirm_candidate_pack_validates_and_adds_15s_bucket_and_sr_block_buy() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-tbconfirm.json"),
    )
    .expect("read tbconfirm pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse tbconfirm pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
    let tier = "(tailBuyShare4s IS NULL OR ((actTotalBnb >= 5 OR actTotalBnb15s >= 6) AND tailBuyShare4s >= 0.08) OR ((actTotalBnb < 5 AND (actTotalBnb15s < 6 OR actTotalBnb15s IS NULL)) AND tailBuyShare4s >= 0.02))";
    let old = "(tailBuyShare4s IS NULL OR (actTotalBnb >= 5 AND tailBuyShare4s >= 0.08) OR ((actTotalBnb < 5 OR actTotalBnb IS NULL) AND tailBuyShare4s >= 0.00667))";
    let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(legs.len(), 25);
    let mut tiered = 0; let mut sr = 0;
    for l in legs {
        let c = l["condition"].as_str().expect("condition");
        let pr = l["priority"].as_i64().unwrap();
        assert!(!c.contains(old), "旧 v43 share 子句应全部替换: prio {pr}");
        if c.contains(tier) { tiered += 1; } else { assert_eq!(pr, 45); }
        let is_sr = (25..=29).contains(&pr) || (35..=39).contains(&pr);
        if is_sr {
            assert!(c.ends_with(" AND curBlockBuyBnb >= 0.05"), "小反弹支须带 curBlockBuyBnb >= 0.05: prio {pr}");
            sr += 1;
        } else {
            assert!(!c.contains("curBlockBuyBnb >= 0.05"), "非小反弹支不得带 curBlockBuyBnb>=0.05: prio {pr}");
        }
    }
    assert_eq!(tiered, 24);
    assert_eq!(sr, 10, "小反弹支 10 条买腿（P25-29/P35-39）");
    assert_eq!(v["definition"]["sellLegs"].as_array().unwrap().len(), 9);
}

#[test]
fn strength_candidate_pack_validates_and_carries_three_strength_gates() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-strength.json"),
    )
    .expect("read strength pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse strength pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
    let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(legs.len(), 25);
    for l in legs {
        let c = l["condition"].as_str().expect("condition");
        assert!(c.ends_with(" AND evenClusterHoldCircPct <= 41.9 AND upLegNetBnb >= 6.354 AND riseSpeed >= 24.19"), "strength 三维度缺失: prio {} {c}", l["priority"]);
    }
    assert_eq!(v["definition"]["sellLegs"].as_array().unwrap().len(), 9);
}

#[test]
fn famretain_candidate_pack_validates_and_carries_famous_retention_gate() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-famretain.json"),
    )
    .expect("read famretain pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse famretain pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
    let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(legs.len(), 25);
    for l in legs {
        let c = l["condition"].as_str().expect("condition");
        assert!(c.ends_with(" AND famousBuySharePct >= 5 AND (famousHoldBuyRatioPct IS NULL OR famousHoldBuyRatioPct <= 70)"), "famretain 门缺失: prio {} {c}", l["priority"]);
    }
    assert_eq!(v["definition"]["sellLegs"].as_array().unwrap().len(), 9);
}

#[test]
fn evencluster_candidate_pack_validates_and_carries_even_cluster_gate() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-evencluster.json"),
    )
    .expect("read evencluster pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse evencluster pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
    let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(legs.len(), 25);
    for l in legs {
        let c = l["condition"].as_str().expect("condition");
        assert!(
            c.ends_with(" AND evenClusterHoldCircPct <= 41.9"),
            "evenCluster 门缺失: prio {} {c}",
            l["priority"]
        );
    }
    assert_eq!(v["definition"]["sellLegs"].as_array().unwrap().len(), 9);
}

#[test]
fn stall15_candidate_pack_validates_and_unifies_stall_threshold_15s() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-stall15.json"),
    )
    .expect("read stall15 pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse stall15 pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);

    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-tbconfirm.json"),
    )
    .expect("read tbconfirm pack (v44 等价)");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse tbconfirm pack json");
    assert_eq!(v["definition"]["buyLegs"], main_v["definition"]["buyLegs"], "候选包买腿须与 v44 等价包逐字相同");
    let sell_legs = v["definition"]["sellLegs"].as_array().expect("sellLegs");
    assert_eq!(sell_legs.len(), 9, "卖腿 9 条沿用主包");
    let stall = sell_legs.iter().find(|l| l["id"] == "stallStop").expect("stallStop");
    assert_eq!(
        stall["condition"], "idleSecSinceLastSubstantialTick >= 15",
        "断流止损统一 15s 单线（去 55s/稀疏盘 120s 两档）"
    );
    assert_eq!(stall["stalledScanAfterSec"], 15, "预扫门须同步 45→15");
    assert_eq!(stall["priority"], 0);
    assert_eq!(stall["cards"], "all");
    assert_eq!(stall["bypassDebounce"], true);
    assert_eq!(stall["cooldownSec"], 10);
    let main_sell = main_v["definition"]["sellLegs"].as_array().expect("tbconfirm sellLegs");
    for (a, b) in sell_legs.iter().zip(main_sell.iter()) {
        if a["id"] == "stallStop" {
            continue;
        }
        assert_eq!(a, b, "除 stallStop 外其余卖腿须与 v44 等价包逐字相同");
    }
}

#[test]
fn sellrsi40_candidate_pack_validates_and_gates_rsi_floor() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-sellrsi40.json"),
    )
    .expect("read sellrsi40 pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse sellrsi40 pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
    let sell_legs = v["definition"]["sellLegs"].as_array().expect("sellLegs");
    assert_eq!(sell_legs.len(), 9);
    let mut floored = 0;
    for l in sell_legs {
        let c = l["condition"].as_str().expect("condition");
        if l["id"] == "rsiExhaustReversal" || l["id"] == "rsiExhaustLateReversal" {
            assert!(c.ends_with(" AND rsiLife >= 40"), "sellrsi40 下限缺失: {} {c}", l["id"]);
            floored += 1;
        } else {
            assert!(!c.contains("rsiLife >= 40"), "非目标卖腿不得带 rsiLife>=40: {} {c}", l["id"]);
        }
    }
    assert_eq!(floored, 2);
    let v45_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-evencluster.json"),
    )
    .expect("read v45 equivalent pack");
    let v45_v: serde_json::Value = serde_json::from_str(&v45_text).expect("parse v45 equivalent pack json");
    assert_eq!(v["definition"]["buyLegs"], v45_v["definition"]["buyLegs"], "候选包买腿须与 v45 等价包逐字相同");
}

#[test]
fn profit10_candidate_pack_validates_and_raises_branch_b_profit_floor() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-profit10.json"),
    )
    .expect("read profit10 pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse profit10 pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
    let sell_legs = v["definition"]["sellLegs"].as_array().expect("sellLegs");
    assert_eq!(sell_legs.len(), 9);
    let b = sell_legs.iter().find(|l| l["id"] == "rsiExhaustReversal").expect("rsiExhaustReversal");
    let c = b["condition"].as_str().expect("condition");
    assert_eq!(
        c,
        "(profitPercent >= 10 AND tradedBlkChg10Pct >= 4 AND blockVolShrinkPct <= 65 AND priceVsPrevBlockClosePct < 0 AND rsiLife < rsiLifePrev)",
        "分支 B profitPercent 须为 >= 10"
    );
    let v45_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-evencluster.json"),
    )
    .expect("read v45 equivalent pack");
    let v45_v: serde_json::Value = serde_json::from_str(&v45_text).expect("parse v45 equivalent pack json");
    assert_eq!(v["definition"]["buyLegs"], v45_v["definition"]["buyLegs"], "候选包买腿须与 v45 等价包逐字相同");
    let main_sell = v45_v["definition"]["sellLegs"].as_array().expect("v45 sellLegs");
    for (a, b) in sell_legs.iter().zip(main_sell.iter()) {
        if a["id"] == "rsiExhaustReversal" {
            continue;
        }
        assert_eq!(a, b, "除分支 B 外其余卖腿须与主包 v45 逐字相同");
    }
}

#[test]
fn idle19_candidate_pack_validates_and_gates_substantial_tick_idle() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-idle19.json"),
    )
    .expect("read idle19 pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse idle19 pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
    let buy_legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(buy_legs.len(), 25);
    for l in buy_legs {
        let c = l["condition"].as_str().expect("condition");
        assert!(c.ends_with(" AND idleSecSinceLastSubstantialTick < 1.9"), "idle19 门缺失(买腿须 <1.9): prio {} {c}", l["priority"]);
    }
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]), "候选包卖腿须与主包 v45 逐字相同");
}
#[test]
fn chg6_candidate_pack_validates_and_raises_branch_b_block_change_gate() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-chg6.json"),
    )
    .expect("read chg6 pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse chg6 pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
    let sell_legs = v["definition"]["sellLegs"].as_array().expect("sellLegs");
    assert_eq!(sell_legs.len(), 9);
    let b = sell_legs.iter().find(|l| l["id"] == "rsiExhaustReversal").expect("rsiExhaustReversal");
    let c = b["condition"].as_str().expect("condition");
    assert_eq!(
        c,
        "(profitPercent >= 6 AND tradedBlkChg10Pct >= 6 AND blockVolShrinkPct <= 65 AND priceVsPrevBlockClosePct < 0 AND rsiLife < rsiLifePrev)",
        "分支 B tradedBlkChg10Pct 须为 >= 6"
    );
    let v46_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-idle19.json"),
    )
    .expect("read v46 equivalent pack");
    let v46_v: serde_json::Value = serde_json::from_str(&v46_text).expect("parse v46 equivalent pack json");
    assert_eq!(v["definition"]["buyLegs"], v46_v["definition"]["buyLegs"], "候选包买腿须与 v46 等价包逐字相同");
    let main_sell = v46_v["definition"]["sellLegs"].as_array().expect("v46 sellLegs");
    for (a, b) in sell_legs.iter().zip(main_sell.iter()) {
        if a["id"] == "rsiExhaustReversal" { continue; }
        assert_eq!(a, b, "除分支 B 外其余卖腿须与 v46 等价包逐字相同");
    }
}
#[test]
fn fs30_candidate_pack_validates_and_carries_famous_sell_30s_ratio_gate() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-fs30.json"),
    )
    .expect("read fs30 pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse fs30 pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
    let buy_legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(buy_legs.len(), 25);
    for l in buy_legs {
        let c = l["condition"].as_str().expect("condition");
        assert!(c.ends_with(" AND (famousSell30ToLifetimePct IS NULL OR famousSell30ToLifetimePct < 20)"), "fs30 门缺失: prio {} {c}", l["priority"]);
    }
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]), "候选包卖腿须与主包 v46 逐字相同");
}

#[test]
fn fs30_threshold_relax_candidate_packs_validate_and_match_main_sell_legs() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    for (file, threshold) in [
        ("trading-standard-rsi-v1-fs30t30.json", 30),
        ("trading-standard-rsi-v1-fs30t40.json", 40),
    ] {
        let text = std::fs::read_to_string(root.join("config/strategy-packs").join(file))
            .unwrap_or_else(|e| panic!("read {file}: {e}"));
        let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {file}: {e}"));
        let def = JsVal::from_json_value(&v["definition"]);
        let res = validate_pack(&def, &FactorKeySets::baseline());
        assert!(res.valid, "{file} validate_pack errors: {:?}", res.errors);
        let buy_legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
        assert_eq!(buy_legs.len(), 25, "{file} buyLegs len");
        let suffix = format!(" AND (famousSell30ToLifetimePct IS NULL OR famousSell30ToLifetimePct < {threshold})");
        for l in buy_legs {
            let c = l["condition"].as_str().expect("condition");
            assert!(c.ends_with(&suffix), "{file} 门槛缺失: prio {} {c}", l["priority"]);
        }
        assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]), "{file} 卖腿须与主包 v49 逐字相同");
    }
}

#[test]
fn peak_time_candidate_packs_validate_and_carry_token_age_at_highest_price_gate() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    for (file, threshold) in [
        ("trading-standard-rsi-v1-peak10.json", 10),
        ("trading-standard-rsi-v1-peak15.json", 15),
    ] {
        let text = std::fs::read_to_string(root.join("config/strategy-packs").join(file))
            .unwrap_or_else(|e| panic!("read {file}: {e}"));
        let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {file}: {e}"));
        let def = JsVal::from_json_value(&v["definition"]);
        let res = validate_pack(&def, &FactorKeySets::baseline());
        assert!(res.valid, "{file} validate_pack errors: {:?}", res.errors);
        let buy_legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
        assert_eq!(buy_legs.len(), 25, "{file} buyLegs len");
        let suffix = format!(" AND tokenAgeAtHighestPriceSec >= {threshold}");
        for l in buy_legs {
            let c = l["condition"].as_str().expect("condition");
            assert!(c.ends_with(&suffix), "{file} 门槛缺失: prio {} {c}", l["priority"]);
        }
        assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]), "{file} 卖腿须与主包 v49 逐字相同");
    }
}

#[test]
fn fs60_threshold_candidate_packs_validate_and_carry_famous_sell_60s_ratio_gate() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    for (file, threshold) in [
        ("trading-standard-rsi-v1-fs60t30.json", 30),
        ("trading-standard-rsi-v1-fs60t60.json", 60),
    ] {
        let text = std::fs::read_to_string(root.join("config/strategy-packs").join(file))
            .unwrap_or_else(|e| panic!("read {file}: {e}"));
        let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {file}: {e}"));
        let def = JsVal::from_json_value(&v["definition"]);
        let res = validate_pack(&def, &FactorKeySets::baseline());
        assert!(res.valid, "{file} validate_pack errors: {:?}", res.errors);
        let buy_legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
        assert_eq!(buy_legs.len(), 25, "{file} buyLegs len");
        let suffix = format!(" AND (famousSell60ToLifetimePct IS NULL OR famousSell60ToLifetimePct < {threshold})");
        for l in buy_legs {
            let c = l["condition"].as_str().expect("condition");
            assert!(c.ends_with(&suffix), "{file} 门槛缺失: prio {} {c}", l["priority"]);
        }
        assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]), "{file} 卖腿须与主包 v49 逐字相同");
    }
}

#[test]
fn patrelax_candidate_packs_validate_and_keep_v49_filters() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    for file in [
        "trading-standard-rsi-v1-patrelax1.json",
        "trading-standard-rsi-v1-patrelax2.json",
    ] {
        let text = std::fs::read_to_string(root.join("config/strategy-packs").join(file))
            .unwrap_or_else(|e| panic!("read {file}: {e}"));
        let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {file}: {e}"));
        let def = JsVal::from_json_value(&v["definition"]);
        let res = validate_pack(&def, &FactorKeySets::baseline());
        assert!(res.valid, "{file} validate_pack errors: {:?}", res.errors);
        let buy_legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
        assert_eq!(buy_legs.len(), 25, "{file} buyLegs len");
        for l in buy_legs {
            let c = l["condition"].as_str().expect("condition");
            assert!(c.contains("famousBuySharePct >= 3"), "{file} 过滤丢失: {c}");
            assert!(c.contains("evenClusterHoldCircPct <= 41.9"), "{file} 过滤丢失: {c}");
            assert!(c.contains("idleSecSinceLastSubstantialTick < 1.9"), "{file} 过滤丢失: {c}");
            assert!(c.contains("famousSell30ToLifetimePct < 40"), "{file} 过滤丢失: {c}");
            assert!(c.contains("tokenAgeAtHighestPriceSec >= 10"), "{file} 过滤丢失: {c}");
        }
        assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]), "{file} 卖腿须与主包 v49 逐字相同");
    }
}

#[test]
fn patrelax34_candidate_packs_validate_and_only_relax_shrink_pattern() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    for (file, streak_max) in [
        ("trading-standard-rsi-v1-patrelax3.json", "sellStreakBlocks <= 1"),
        ("trading-standard-rsi-v1-patrelax4.json", "sellStreakBlocks <= 2"),
    ] {
        let text = std::fs::read_to_string(root.join("config/strategy-packs").join(file))
            .unwrap_or_else(|e| panic!("read {file}: {e}"));
        let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {file}: {e}"));
        let def = JsVal::from_json_value(&v["definition"]);
        let res = validate_pack(&def, &FactorKeySets::baseline());
        assert!(res.valid, "{file} validate_pack errors: {:?}", res.errors);
        let buy_legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
        assert_eq!(buy_legs.len(), 25);
        let mut n = 0;
        for l in buy_legs {
            let c = l["condition"].as_str().expect("condition");
            assert!(c.contains("famousSell30ToLifetimePct < 40"), "{file} 过滤丢失");
            assert!(c.contains("tokenAgeAtHighestPriceSec >= 10"), "{file} 过滤丢失");
            if c.contains("reboundFromPostPeakLowPct < 5") {
                n += 1;
                assert!(c.contains("rsiLife <= 42 OR (rsiLife <= 48"), "{file} RSI 放宽缺失: {c}");
                assert!(c.contains("blockVolShrinkPct <= 85"), "{file} 量能放宽缺失: {c}");
                assert!(c.contains(streak_max), "{file} 卖块门槛不符: {c}");
            }
        }
        assert_eq!(n, 10, "{file} shrink 买腿数量");
    }
}

#[test]
fn rechigh_candidate_pack_validates_and_defines_p46_recovery_higher_low_pattern() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-rechigh.json"),
    )
    .expect("read rechigh pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse rechigh pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "rechigh validate_pack errors: {:?}", res.errors);
    let buy_legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(buy_legs.len(), 26, "主包 25 买腿 + P46 rechigh 单腿 = 26");
    let p46 = buy_legs.last().expect("P46");
    assert_eq!(p46["priority"], serde_json::json!(46));
    assert_eq!(p46["cards"], serde_json::json!(4));
    assert_eq!(p46["maxExecutions"], serde_json::json!(1));
    let c = p46["condition"].as_str().expect("P46 condition");
    for need in [
        "maxDrawdownFromPeakPct >= 50",
        "reboundFromPostPeakLowPct >= 30",
        "postPeakLowAgeSec >= 20",
        "mcapFromPeakPct >= 35",
        "fallLegSec >= 5",
        "fallLegDepthPct >= 20 AND fallLegDepthPct <= 45",
        "priceVsPrevBlockClosePct > 0 AND priceVsPrevBlockClosePct <= 4",
        "tradableAgeSec >= 12",
        "famousBuySharePct >= 3",
        "(famousSell30ToLifetimePct IS NULL OR famousSell30ToLifetimePct < 40)",
        "tokenAgeAtHighestPriceSec >= 10",
    ] {
        assert!(c.contains(need), "P46 缺子句 {need}: {c}");
    }
    assert!(!c.contains("reboundFromPostPeakLowPct < 5"), "P46 不应带旧全时峰后低点锚: {c}");
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]), "卖腿须与主包 v49 逐字相同");
}

#[test]
fn patrelax5_candidate_only_relaxes_market_maker_late_legs() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1-patrelax5.json"))
        .expect("read patrelax5");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse patrelax5");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
    let buy_legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(buy_legs.len(), 25);
    let relaxed = "tradedBlkChg10Pct <= -5 OR (tradedBlkCount < 13 AND tradedBlkChg5Pct <= -4)";
    let mut n_relaxed = 0;
    let mut n_strict = 0;
    for l in buy_legs {
        let c = l["condition"].as_str().expect("condition");
        if c.starts_with("tokenType == \"market_maker_late\"") && (c.contains("reboundFromPostPeakLowPct < 5") || c.contains("reboundFromPostPeakLowPct >= 5")) {
            assert!(c.contains(relaxed), "late 买腿须放宽: {c}");
            n_relaxed += 1;
        } else if c.contains("reboundFromPostPeakLowPct < 5") || c.contains("reboundFromPostPeakLowPct >= 5") {
            assert!(!c.contains(relaxed), "非 late 买腿须保持原 pattern: {c}");
            n_strict += 1;
        }
    }
    assert_eq!(n_relaxed, 4, "late shrink/rebound 腿数");
    assert_eq!(n_strict, 16, "其它 shrink/rebound 腿数");
}

#[test]
fn patrelax6_candidate_relaxes_shrink_rsi40_and_vol85() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1-patrelax6.json"))
        .expect("read patrelax6");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse patrelax6");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
    let mut n = 0;
    for l in v["definition"]["buyLegs"].as_array().expect("buyLegs") {
        let c = l["condition"].as_str().expect("condition");
        if c.contains("reboundFromPostPeakLowPct < 5") {
            n += 1;
            assert!(c.contains("rsiLife <= 40 OR (rsiLife <= 48"), "{c}");
            assert!(c.contains("blockVolShrinkPct <= 85"), "{c}");
            assert!(c.contains("sellStreakBlocks <= 1"), "{c}");
        }
    }
    assert_eq!(n, 10);
}

#[test]
fn bscan_candidate_pack_validates_single_b_buy_leg_and_main_sell_legs() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-bscan.json"),
    )
    .expect("read bscan pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse bscan pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "bscan validate_pack errors: {:?}", res.errors);
    let buy_legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(buy_legs.len(), 1, "扫描包只含 1 条 B 买腿");
    let leg = &buy_legs[0];
    assert_eq!(leg["priority"], serde_json::json!(46));
    assert_eq!(leg["cards"], serde_json::json!(4));
    assert_eq!(leg["maxExecutions"], serde_json::json!(1));
    let c = leg["condition"].as_str().expect("B condition");
    for need in [
        "tokenType == \"strong_market_maker\"",
        "tokenType == \"market_maker_late\"",
        "tokenType == \"market_maker_regular\"",
        "tokenType == \"market_maker_early\"",
        "tokenType == \"suspected_market_maker\"",
        "tokenType == \"popular\"",
        "tradableAgeSec >= 12",
        "tokenAgeSec >= 15",
        "marketCap < 15",
        "rsiLife <= 30",
    ] {
        assert!(c.contains(need), "bscan 缺子句 {need}: {c}");
    }
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]), "卖腿须与主包 v49 逐字相同");
}

#[test]
fn bpull_candidate_pack_validates_single_b_prelim_buy_leg() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-bpull.json"),
    )
    .expect("read bpull pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse bpull pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "bpull validate_pack errors: {:?}", res.errors);
    let buy_legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(buy_legs.len(), 1, "bpull 包只含 1 条 B 买腿");
    let leg = &buy_legs[0];
    assert_eq!(leg["priority"], serde_json::json!(46));
    assert_eq!(leg["cards"], serde_json::json!(4));
    assert_eq!(leg["maxExecutions"], serde_json::json!(1));
    let c = leg["condition"].as_str().expect("B condition");
    for need in [
        "tokenType == \"strong_market_maker\"",
        "tokenType == \"market_maker_late\"",
        "tokenType == \"market_maker_regular\"",
        "tokenType == \"market_maker_early\"",
        "tokenType == \"suspected_market_maker\"",
        "tokenType == \"popular\"",
        "tradableAgeSec >= 12",
        "tokenAgeSec >= 15",
        "marketCap < 15",
        "rsiLife <= 30",
        "rsiLife > rsiLifePrev",
        "priceVsPrevBlockClosePct > 0",
        "tailBuyBnb4s >= 0.0099",
        "uniqueTraderCount >= 21",
    ] {
        assert!(c.contains(need), "bpull 缺子句 {need}: {c}");
    }
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]), "卖腿须与主包 v49 逐字相同");
}


#[test]
fn bpull2_candidate_pack_adds_blockspan_and_evencluster_to_bpull() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-bpull2.json"),
    )
    .expect("read bpull2 pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse bpull2 pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "bpull2 validate_pack errors: {:?}", res.errors);
    let buy_legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(buy_legs.len(), 1, "bpull2 包只含 1 条 B 买腿");
    let leg = &buy_legs[0];
    assert_eq!(leg["priority"], serde_json::json!(46));
    assert_eq!(leg["cards"], serde_json::json!(4));
    assert_eq!(leg["maxExecutions"], serde_json::json!(1));
    let c = leg["condition"].as_str().expect("B condition");
    for need in [
        "tradableAgeSec >= 12",
        "tokenAgeSec >= 15",
        "marketCap < 15",
        "rsiLife <= 30",
        "rsiLife > rsiLifePrev",
        "priceVsPrevBlockClosePct > 0",
        "tailBuyBnb4s >= 0.0099",
        "uniqueTraderCount >= 21",
        "minMaxBlockSpan >= 40",
        "evenClusterHoldCircPct <= 41.9",
    ] {
        assert!(c.contains(need), "bpull2 缺子句 {need}: {c}");
    }
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]), "卖腿须与主包 v49 逐字相同");
}


#[test]
fn bpull3_candidate_pack_adds_post_peak_liquidity_and_30s_blocks() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-bpull3.json"),
    )
    .expect("read bpull3 pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse bpull3 pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "bpull3 validate_pack errors: {:?}", res.errors);
    let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(legs.len(), 1);
    let c = legs[0]["condition"].as_str().expect("condition");
    for need in [
        "minMaxBlockSpan >= 40",
        "evenClusterHoldCircPct <= 41.9",
        "postPeakLiqPct >= 10",
        "tradedBlkWin30s >= 30",
    ] {
        assert!(c.contains(need), "bpull3 缺子句 {need}: {c}");
    }
    assert_eq!(v["definition"]["sellLegs"].as_array().unwrap().len(), 9);
}

#[test]
fn bpull2s_candidate_shortens_stall_stop_only() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let bp2_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-bpull2.json"),
    )
    .expect("read bpull2 pack");
    let bp2: serde_json::Value = serde_json::from_str(&bp2_text).expect("parse bpull2 pack json");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-bpull2s.json"),
    )
    .expect("read bpull2s pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse bpull2s pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "bpull2s validate_pack errors: {:?}", res.errors);
    assert_eq!(v["definition"]["buyLegs"][0]["condition"], bp2["definition"]["buyLegs"][0]["condition"], "买腿条件须与 bpull2 逐字相同");
    assert_eq!(v["definition"]["buyLegs"].as_array().unwrap().len(), 1);
    let sells = v["definition"]["sellLegs"].as_array().expect("sellLegs");
    let mut changed = 0;
    let base_sells = bp2["definition"]["sellLegs"].as_array().unwrap();
    for (a, b) in sells.iter().zip(base_sells.iter()) {
        if a != b {
            assert_eq!(a["id"], "stallStop", "只有 stallStop 腿可改");
            let c = a["condition"].as_str().unwrap();
            assert!(c.contains("idleSecSinceLastSubstantialTick >= 35"));
            assert!(c.contains("idleSecSinceLastSubstantialTick >= 80"));
            assert!(!c.contains("idleSecSinceLastSubstantialTick >= 55"));
            assert!(!c.contains("idleSecSinceLastSubstantialTick >= 120"));
            changed += 1;
        }
    }
    assert_eq!(changed, 1);
}


#[test]
fn bmerge_candidate_pack_adds_bpull3_leg_to_v49_main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1.json")).expect("main");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main");
    let b3_text = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1-bpull3.json")).expect("b3");
    let b3_v: serde_json::Value = serde_json::from_str(&b3_text).expect("parse b3");
    let text = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1-bmerge.json")).expect("bmerge");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse bmerge");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "bmerge validate_pack errors: {:?}", res.errors);
    let legs = v["definition"]["buyLegs"].as_array().unwrap();
    assert_eq!(legs.len(), 26, "25 主腿 + 1 bpull3 腿（v50 快照）");
    assert_eq!(legs[25], b3_v["definition"]["buyLegs"][0], "P46 须与 bpull3 腿一致");
    let main_40_45: Vec<serde_json::Value> = main_v["definition"]["buyLegs"].as_array().unwrap()[4..9]
        .iter()
        .map(|l| strip_p20_c_gate_from_leg(l.clone()))
        .collect();
    assert_eq!(&legs[20..25], main_40_45.as_slice(), "v50 的 P40..P45 须与主包逐字相同（剥掉 v62 年龄尾子句后；P46 后续 v52 收紧 postPeakLiqPct）");
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]), "卖腿须与主包 v49 逐字相同");
}

#[test]
fn legmerge_candidate_pack_consolidates_20_generic_legs_into_4_branches() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-legmerge.json"),
    )
    .expect("read legmerge pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse legmerge pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "legmerge validate_pack errors: {:?}", res.errors);
    let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(legs.len(), 10, "4 合并通用腿 + 6 特殊腿 = 10");
    let prios: Vec<i64> = legs.iter().map(|l| l["priority"].as_i64().unwrap()).collect();
    assert_eq!(prios, vec![20, 25, 30, 35, 40, 42, 43, 44, 45, 46]);
    for l in &legs[..4] {
        let c = l["condition"].as_str().unwrap();
        assert!(c.starts_with("(tokenType == \"strong_market_maker\" OR (tokenType == \"market_maker_late\" AND marketCap < 25) OR tokenType == \"market_maker_regular\" OR tokenType == \"suspected_market_maker\" OR tokenType == \"popular\") AND tradableAgeSec >= 12 AND "), "通用合并腿前缀: {c}");
        assert!(c.contains("famousBuySharePct >= 3"));
        assert!(c.contains("tokenAgeAtHighestPriceSec >= 10"));
        assert!(!c.contains("tokenType == \"strong_market_maker\" AND "), "不得残留单类型前缀");
    }
    let main_text = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1.json")).expect("main");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main");
    let main_buy = main_v["definition"]["buyLegs"].as_array().unwrap();
    for i in 0..9 {
        let main_clean = strip_p20_c_gate_from_leg(main_buy[i].clone());
        if i == 2 {
            let expected = format!("{} AND (blockVolMa3Bnb IS NULL OR blockVolMa3Bnb < 0.14)", legs[i]["condition"].as_str().unwrap());
            assert_eq!(main_clean["condition"].as_str().unwrap(), expected, "主包 P30 = legmerge P30 + v55 blockVolMa3Bnb 过滤（剥掉 v62 年龄尾子句后）");
        } else if i == 0 {
            assert_eq!(
                legs[i],
                main_clean,
                "legmerge P20 须与主包 P20 剥掉 v60 C 口径门控与 v62 年龄尾子句后逐字相同"
            );
        } else {
            assert_eq!(legs[i], main_clean, "legmerge 腿[{i}] 须与主包逐字相同（剥掉 v62 年龄尾子句后；P46 后续 v52 收紧 postPeakLiqPct；P30 后续 v55 加 blockVolMa3Bnb）");
        }
    }
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]));
}

#[test]
fn early_point_pack_relaxes_tradable_age_clause_only() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    let main_legs = main_v["definition"]["buyLegs"].as_array().expect("main buyLegs");
    let main_generic: Vec<&serde_json::Value> =
        main_legs.iter().filter(|l| matches!(l["priority"].as_i64(), Some(20 | 25 | 30 | 35))).collect();
    assert_eq!(main_generic.len(), 4, "主包 v51 通用分支腿 4 条");
    let cases = [
        ("trading-standard-rsi-v1-early", "tradableAgeSec >= 2 AND tradableAgeSec < 12 AND tokenAgeSec <= 60"),
        ("trading-standard-rsi-v1-early120", "tradableAgeSec >= 2 AND tradableAgeSec < 12 AND tokenAgeSec <= 120"),
        ("trading-standard-rsi-v1-earlyinc", "tradableAgeSec >= 2 AND tokenAgeSec <= 60"),
        ("trading-standard-rsi-v1-gen4ctl", "tradableAgeSec >= 12"),
    ];
    for (name, age_clause) in cases {
        let text = std::fs::read_to_string(root.join(format!("config/strategy-packs/{name}.json")))
            .expect("read candidate pack");
        let v: serde_json::Value = serde_json::from_str(&text).expect("parse candidate pack json");
        let def = JsVal::from_json_value(&v["definition"]);
        let res = validate_pack(&def, &FactorKeySets::baseline());
        assert!(res.valid, "{name} validate_pack errors: {:?}", res.errors);
        let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
        assert_eq!(legs.len(), 4, "{name} 只含 4 条通用分支腿（其它买腿关闭）");
        let prios: Vec<i64> = legs.iter().map(|l| l["priority"].as_i64().unwrap()).collect();
        assert_eq!(prios, vec![20, 25, 30, 35], "{name} 分支优先级");
        for (leg, base) in legs.iter().zip(main_generic.iter()) {
            assert_eq!(leg["priority"], base["priority"]);
            assert_eq!(leg["cards"], base["cards"]);
            assert_eq!(leg["signalGate"], base["signalGate"]);
            let c = leg["condition"].as_str().unwrap();
            assert!(c.contains(age_clause), "{name} P{} 缺 age 子句 {age_clause}", leg["priority"]);
            let base_c = base["condition"].as_str().unwrap();
            let base_c = base_c.strip_suffix(HIGH_MC_AGE_SUFFIX).unwrap_or(base_c);
            let base_c = if base["priority"].as_i64() == Some(30) {
                base_c
                    .strip_suffix(" AND (blockVolMa3Bnb IS NULL OR blockVolMa3Bnb < 0.14)")
                    .expect("主包 P30 须带 v55 blockVolMa3Bnb 过滤")
            } else if base["priority"].as_i64() == Some(20) {
                base_c
                    .strip_suffix(P20_C_GATE_CLAUSE)
                    .expect("主包 P20 须带 v60 C 口径门控")
            } else {
                base_c
            };
            let expect = base_c.replacen("tradableAgeSec >= 12", age_clause, 1);
            assert_eq!(c, expect, "{name} P{} 除 tradableAgeSec 子句外须与 v51 主包逐字相同", leg["priority"]);
        }
        assert_eq!(
            strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]),
            "{name} 卖腿须与主包 v51 逐字相同"
        );
    }
}

#[test]
fn earlyscan_pack_validates_early_loose_core() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    let text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-earlyscan.json"),
    )
    .expect("read earlyscan pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse earlyscan pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "earlyscan validate_pack errors: {:?}", res.errors);
    let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(legs.len(), 1);
    let c = legs[0]["condition"].as_str().expect("condition");
    for need in [
        "tradableAgeSec >= 2 AND tradableAgeSec < 12",
        "tokenAgeSec <= 60",
        "marketCap < 15",
        "rsiLife <= 30",
        "rsiLife > rsiLifePrev",
        "priceVsPrevBlockClosePct > 0",
    ] {
        assert!(c.contains(need), "earlyscan 缺子句 {need}: {c}");
    }
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]));
}

#[test]
fn earlyv1_v2_packs_add_scan_slice_filters() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    for (name, extra) in [
        ("trading-standard-rsi-v1-earlyv1", "chg3Pct > -38 AND launchFirstWaveWallets > 5"),
        (
            "trading-standard-rsi-v1-earlyv2",
            "chg3Pct > -38 AND launchFirstWaveWallets > 5 AND currentVsLaunchPct > 42",
        ),
    ] {
        let text = std::fs::read_to_string(root.join(format!("config/strategy-packs/{name}.json")))
            .expect("read candidate pack");
        let v: serde_json::Value = serde_json::from_str(&text).expect("parse candidate pack json");
        let def = JsVal::from_json_value(&v["definition"]);
        let res = validate_pack(&def, &FactorKeySets::baseline());
        assert!(res.valid, "{name} validate_pack errors: {:?}", res.errors);
        let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
        assert_eq!(legs.len(), 1);
        let c = legs[0]["condition"].as_str().unwrap();
        for need in [
            "tradableAgeSec >= 2 AND tradableAgeSec < 12",
            "tokenAgeSec <= 60",
            "marketCap < 15",
            "rsiLife <= 30 AND rsiLife > rsiLifePrev",
            extra,
        ] {
            assert!(c.contains(need), "{name} 缺子句 {need}: {c}");
        }
        assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]));
    }
}

#[test]
fn earlyv3_packs_add_famous_participation_gate() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    let v2_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-earlyv2.json"),
    )
    .expect("read earlyv2 pack");
    let v2: serde_json::Value = serde_json::from_str(&v2_text).expect("parse earlyv2 pack json");
    let v2_cond = v2["definition"]["buyLegs"][0]["condition"].as_str().unwrap();
    for (name, add) in [
        ("trading-standard-rsi-v1-earlyv3", " AND famousBuySharePct >= 3"),
        ("trading-standard-rsi-v1-earlyv3w", " AND famousBuySharePct > 0"),
    ] {
        let text = std::fs::read_to_string(root.join(format!("config/strategy-packs/{name}.json")))
            .expect("read candidate pack");
        let v: serde_json::Value = serde_json::from_str(&text).expect("parse candidate pack json");
        let def = JsVal::from_json_value(&v["definition"]);
        let res = validate_pack(&def, &FactorKeySets::baseline());
        assert!(res.valid, "{name} validate_pack errors: {:?}", res.errors);
        let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
        assert_eq!(legs.len(), 1);
        let c = legs[0]["condition"].as_str().unwrap();
        assert_eq!(c, format!("{}{}", v2_cond, add), "{name} 须等于 earlyv2 条件 + famous 门槛");
        assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]));
    }
}

#[test]
fn earlyv4_packs_add_block_turnover_gate() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main pack json");
    let v2_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-earlyv2.json"),
    )
    .expect("read earlyv2 pack");
    let v2: serde_json::Value = serde_json::from_str(&v2_text).expect("parse earlyv2 pack json");
    let v2c = v2["definition"]["buyLegs"][0]["condition"].as_str().unwrap();
    for (name, add) in [
        ("trading-standard-rsi-v1-earlyv4", " AND curBlockTotalBnb > 0.0424"),
        (
            "trading-standard-rsi-v1-earlyv4b",
            " AND curBlockTotalBnb > 0.0424 AND fallLegDepthPctFlex > 28.74",
        ),
    ] {
        let text = std::fs::read_to_string(root.join(format!("config/strategy-packs/{name}.json")))
            .expect("read candidate pack");
        let v: serde_json::Value = serde_json::from_str(&text).expect("parse candidate pack json");
        let def = JsVal::from_json_value(&v["definition"]);
        let res = validate_pack(&def, &FactorKeySets::baseline());
        assert!(res.valid, "{name} validate_pack errors: {:?}", res.errors);
        let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
        assert_eq!(legs.len(), 1);
        assert_eq!(legs[0]["condition"].as_str().unwrap(), format!("{}{}", v2c, add));
        assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]));
    }
}


#[test]
fn opt55_candidate_pack_keeps_v55_baseline_before_v56_filters() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1.json"))
        .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main");
    let opt_text = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1-opt55.json"))
        .expect("read opt55 pack");
    let opt_v: serde_json::Value = serde_json::from_str(&opt_text).expect("parse opt55");
    assert_eq!(opt_v["name"], "trading-standard-rsi-v1-opt55");
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&opt_v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]));
    let opt_buy = opt_v["definition"]["buyLegs"].as_array().expect("opt buyLegs");
    let main_buy = main_v["definition"]["buyLegs"].as_array().expect("main buyLegs");
    // v58 起主包追加 P49（priority 49）；opt55 为 v55 快照 12 买腿，与去掉 P49 后的主包买腿对比
    assert_eq!(main_buy.len(), 13, "v58 主包 13 买腿");
    let main_buy12: Vec<&serde_json::Value> = main_buy.iter().filter(|l| l["priority"].as_i64() != Some(49)).collect();
    assert_eq!(opt_buy.len(), main_buy12.len());
    for (o, m) in opt_buy.iter().zip(main_buy12.iter()) {
        let m = strip_p20_c_gate_from_leg((*m).clone());
        let p = o["priority"].as_i64();
        if p == Some(47) || p == Some(48) {
            let main_c = m["condition"].as_str().expect("main cond");
            let strip = if p == Some(47) {
                " AND (singleSellerBlockSellBnb IS NULL OR singleSellerBlockSellBnb > 0.6)"
            } else {
                " AND (recentFamousSellBnb IS NULL OR recentFamousSellBnb < 0.15)"
            };
            assert_eq!(o["condition"].as_str().unwrap(), main_c.strip_suffix(strip).unwrap_or(main_c));
        } else {
            assert_eq!(o, &m, "opt55 与主包买腿应逐字一致（剥掉 v60 C 口径门控与 v62 年龄尾子句后；priority {p:?}）");
        }
    }
}

#[test]
fn v56_candidate_packs_apply_p47_p48_and_optional_p30_filters() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let read = |name: &str| -> serde_json::Value {
        let text = std::fs::read_to_string(root.join(format!("config/strategy-packs/{name}.json")))
            .expect("read pack");
        serde_json::from_str(&text).expect("parse pack")
    };
    let main_v = read("trading-standard-rsi-v1");
    let v56 = read("trading-standard-rsi-v1-v56");
    let v56p30 = read("trading-standard-rsi-v1-v56-p30");
    for (name, v) in [("main", &main_v), ("v56", &v56), ("v56-p30", &v56p30)] {
        let def = JsVal::from_json_value(&v["definition"]);
        let res = validate_pack(&def, &FactorKeySets::baseline());
        assert!(res.valid, "{name} validate_pack errors: {:?}", res.errors);
    }
    assert_eq!(v56["name"], "trading-standard-rsi-v1-v56");
    assert_eq!(v56p30["name"], "trading-standard-rsi-v1-v56-p30");
    // v56 候选定义 = 主包 v58 去掉 2026-12-30 追加的 P49（其余 buyLegs/sellLegs 逐字一致）
    let mut main_def_without_p49 = main_v["definition"].clone();
    main_def_without_p49["buyLegs"]
        .as_array_mut()
        .unwrap()
        .retain(|l| l["priority"].as_i64() != Some(49));
    let mut main_def_stripped_p20 = strip_p20_c_gate_from_legs(&serde_json::json!({
        "definition": main_def_without_p49.clone()
    }))["definition"]
        .clone();
    main_def_stripped_p20["sellLegs"] = strip_reversal_noise_guard_from_sell_legs(&main_def_stripped_p20["sellLegs"]);
    assert_eq!(v56["definition"], main_def_stripped_p20);
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v56p30["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]));
    let leg_of = |v: &serde_json::Value, priority: i64| -> String {
        let cond = v["definition"]["buyLegs"]
            .as_array()
            .expect("buyLegs")
            .iter()
            .find(|l| l["priority"].as_i64() == Some(priority))
            .and_then(|l| l["condition"].as_str())
            .expect("leg condition");
        let cond = cond.strip_suffix(P47_V63_CLAUSE).unwrap_or(cond);
        cond.strip_suffix(HIGH_MC_AGE_SUFFIX).unwrap_or(cond).to_string()
    };
    let main_p47 = leg_of(&main_v, 47);
    let main_p48 = leg_of(&main_v, 48);
    let main_p30 = leg_of(&main_v, 30);
    assert!(main_p47.ends_with(" AND (singleSellerBlockSellBnb IS NULL OR singleSellerBlockSellBnb > 0.6)"));
    assert!(main_p48.ends_with(" AND (recentFamousSellBnb IS NULL OR recentFamousSellBnb < 0.15)"));
    assert_eq!(leg_of(&v56p30, 47), main_p47);
    assert_eq!(leg_of(&v56p30, 48), main_p48);
    assert_eq!(
        leg_of(&v56p30, 30),
        main_p30.replace("famousBuySharePct >= 3 ", "famousBuySharePct >= 3.3 ")
    );
    // v56-p30 除 P30 条件与描述外，定义与 v56 逐键相同
    let mut v56p30_def = v56p30["definition"].clone();
    let buy_legs = v56p30_def["buyLegs"].as_array_mut().expect("buyLegs");
    for l in buy_legs.iter_mut() {
        if l["priority"].as_i64() == Some(30) {
            l["condition"] = serde_json::Value::String(leg_of(&v56, 30));
            let desc = v56["definition"]["buyLegs"]
                .as_array()
                .expect("v56 buyLegs")
                .iter()
                .find(|x| x["priority"].as_i64() == Some(30))
                .map(|x| x["description"].clone())
                .expect("v56 P30 description");
            l["description"] = desc;
        }
    }
    assert_eq!(v56p30_def, v56["definition"]);
}


#[test]
fn newlegs_candidate_pack_validates_and_matches_main_sell_legs() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1.json"))
        .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main");
    let text = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-newlegs-v1.json"))
        .expect("read newlegs pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse newlegs");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "newlegs validate_pack errors: {:?}", res.errors);
    assert_eq!(v["name"], "trading-standard-rsi-newlegs-v1");
    let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(legs.len(), 5);
    let prios: Vec<i64> = legs.iter().map(|l| l["priority"].as_i64().unwrap()).collect();
    assert_eq!(prios, vec![50, 51, 52, 53, 54]);
    let conds: Vec<&str> = legs.iter().map(|l| l["condition"].as_str().unwrap()).collect();
    assert!(conds[0].contains("max10sDropPct >= 35") && conds[0].contains("curBlkRecoveryRatio >= 0.6"));
    assert!(conds[1].contains("mcapFromPeakPct >= 2 AND mcapFromPeakPct <= 12"));
    assert!(conds[2].contains("zigzagCycleCount >= 1") && conds[2].contains("zigzagCycleNewHighCount >= 1"));
    assert!(conds[3].contains("minVsFirstPricePct < 0"));
    assert!(conds[4].contains("shakeoutReclaim == 1"));
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]));
}


#[test]
fn p49_candidate_pack_adds_low_rsi_absorption_leg() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1.json"))
        .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main");
    let text = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1-p49.json"))
        .expect("read p49 pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse p49");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "p49 validate_pack errors: {:?}", res.errors);
    assert_eq!(v["name"], "trading-standard-rsi-v1-p49");
    let main_legs = main_v["definition"]["buyLegs"].as_array().expect("main buyLegs");
    assert_eq!(main_legs.len(), 13, "v58 主包 13 买腿");
    let legs = v["definition"]["buyLegs"].as_array().expect("p49 buyLegs");
    assert_eq!(legs.len(), 13, "历史候选 p49 仍为 13 买腿（前 12 主腿 + P49 v1）");
    let main_first12: Vec<serde_json::Value> = main_legs[..12]
        .iter()
        .map(|l| strip_p20_c_gate_from_leg(l.clone()))
        .collect();
    assert_eq!(&legs[..12], main_first12.as_slice(), "前 12 条买腿与主包（剥掉 v60 P20 C 口径门控后）逐字一致");
    let l = legs.last().expect("last leg");
    assert_eq!(l["priority"].as_i64(), Some(49));
    assert_eq!(l["cards"].as_i64(), Some(4));
    assert_eq!(l["maxExecutions"].as_i64(), Some(1));
    assert_eq!(l["signalGate"], serde_json::json!({"maxTriggers": 3, "triggerCooldownSec": 3}));
    let c = l["condition"].as_str().expect("P49 condition");
    for need in [
        "tradableAgeSec >= 12",
        "rsiLife <= 45",
        "drawdownFromHighest <= -30",
        "tailBuyBnb4s >= 0.05",
        "tailBuyShare4s >= 0.10",
        "curBlockSellSharePct <= 55",
        "curBlockSellBundleDump == 0",
    ] {
        assert!(c.contains(need), "P49 缺子句 {need}: {c}");
    }
    // 用户口径：不要求缩量、不含 10 交易块涨跌条件
    assert!(!c.contains("blockVolShrinkPct"), "P49 不应含缩量条件: {c}");
    assert!(!c.contains("tradedBlkChg"), "P49 不应含 tradedBlkChg 条件: {c}");
    // 六类可交易 tokenType 前置（tradableAgeSec 生命周期时钟所需）
    assert!(c.starts_with("(tokenType == \"strong_market_maker\" OR tokenType == \"market_maker_late\""));
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]), "卖腿与主包逐字一致");
}

#[test]
fn p49_r2_candidate_pack_adds_deep_drawdown_and_quality_guards() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let main_text = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1.json"))
        .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main");
    let text = std::fs::read_to_string(root.join("config/strategy-packs/trading-standard-rsi-v1-p49-r2.json"))
        .expect("read p49 r2 pack");
    let v: serde_json::Value = serde_json::from_str(&text).expect("parse p49 r2");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "p49 r2 validate_pack errors: {:?}", res.errors);
    assert_eq!(v["name"], "trading-standard-rsi-v1-p49-r2");
    let main_legs = main_v["definition"]["buyLegs"].as_array().expect("main buyLegs");
    assert_eq!(main_legs.len(), 13);
    let legs = v["definition"]["buyLegs"].as_array().expect("r2 buyLegs");
    assert_eq!(legs.len(), 13);
    let main_first12: Vec<serde_json::Value> = main_legs[..12]
        .iter()
        .map(|l| strip_p20_c_gate_from_leg(l.clone()))
        .collect();
    assert_eq!(&legs[..12], main_first12.as_slice());
    let c = legs.last().expect("P49").get("condition").and_then(|x| x.as_str()).expect("condition");
    for need in [
        "rsiLife <= 45",
        "drawdownFromHighest <= -40",
        "chg30Pct <= 0",
        "firstBlockBuySupplyPct < 8.5",
        "famousBuySharePct < 6",
        "notoriousWalletSupplyPct IS NULL OR notoriousWalletSupplyPct < 2.4",
        "tailBuyBnb4s >= 0.05",
        "tailBuyShare4s >= 0.10",
        "curBlockSellSharePct <= 55",
        "curBlockSellBundleDump == 0",
    ] {
        assert!(c.contains(need), "P49 r2 缺子句 {need}: {c}");
    }
    assert!(!c.contains("blockVolShrinkPct"), "不应含缩量条件: {c}");
    assert!(!c.contains("tradedBlkChg"), "不应含 tradedBlkChg 条件: {c}");
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main_v["definition"]["sellLegs"]));
}


#[test]
fn p49_r3_candidates_validate_against_r2() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let read = |n: &str| -> serde_json::Value {
        let t = std::fs::read_to_string(root.join(format!("config/strategy-packs/{n}.json"))).expect("read");
        serde_json::from_str(&t).expect("parse")
    };
    let r2 = read("trading-standard-rsi-v1-p49-r2");
    let r3a = read("trading-standard-rsi-v1-p49-r3a");
    let r3b = read("trading-standard-rsi-v1-p49-r3b");
    for (n, v) in [("r3a", &r3a), ("r3b", &r3b)] {
        let def = JsVal::from_json_value(&v["definition"]);
        let res = validate_pack(&def, &FactorKeySets::baseline());
        assert!(res.valid, "{n} validate_pack errors: {:?}", res.errors);
        assert_eq!(v["definition"]["sellLegs"], r2["definition"]["sellLegs"]);
        assert_eq!(v["definition"]["buyLegs"].as_array().unwrap().len(), 13);
        assert_eq!(
            &v["definition"]["buyLegs"].as_array().unwrap()[..12],
            &r2["definition"]["buyLegs"].as_array().unwrap()[..12]
        );
    }
    let c2 = r2["definition"]["buyLegs"][12]["condition"].as_str().unwrap();
    let ca = r3a["definition"]["buyLegs"][12]["condition"].as_str().unwrap();
    let cb = r3b["definition"]["buyLegs"][12]["condition"].as_str().unwrap();
    assert_eq!(ca, format!("{c2} AND evenClusterHoldCircPct <= 41.9"));
    assert_eq!(cb, c2.replace(" AND famousBuySharePct < 6", ""));
    assert!(ca.contains("famousBuySharePct < 6"));
    assert!(!cb.contains("famousBuySharePct < 6"));
}


#[test]
fn p49_r2_only_pack_keeps_single_p49_leg_and_main_sell_legs() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let read = |n: &str| -> serde_json::Value {
        let t = std::fs::read_to_string(root.join(format!("config/strategy-packs/{n}.json"))).expect("read");
        serde_json::from_str(&t).expect("parse")
    };
    let r2 = read("trading-standard-rsi-v1-p49-r2");
    let main = read("trading-standard-rsi-v1");
    let only = read("trading-standard-rsi-v1-p49-r2-only");
    let def = JsVal::from_json_value(&only["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "p49 r2 only validate_pack errors: {:?}", res.errors);
    assert_eq!(only["name"], "trading-standard-rsi-v1-p49-r2-only");
    let legs = only["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(legs.len(), 1, "独立臂只保留 P49 1 条买腿");
    assert_eq!(legs[0], r2["definition"]["buyLegs"].as_array().unwrap()[12], "买腿须与 r2 的 P49 逐字一致");
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&only["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main["definition"]["sellLegs"]), "卖腿与主包 9 条逐字一致");
}


#[test]
fn p49_r4_patternized_pack_is_clause_equivalent_to_r3b() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let read = |n: &str| -> serde_json::Value {
        let t = std::fs::read_to_string(root.join(format!("config/strategy-packs/{n}.json"))).expect("read");
        serde_json::from_str(&t).expect("parse")
    };
    let main = read("trading-standard-rsi-v1");
    let r3b = read("trading-standard-rsi-v1-p49-r3b");
    let r4 = read("trading-standard-rsi-v1-p49-r4");
    let pat_text = std::fs::read_to_string(root.join("config/pattern-types/default.json")).expect("pat");
    let pat: serde_json::Value = serde_json::from_str(&pat_text).expect("pat json");
    let pat_cond = pat["patterns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "low_rsi_absorption")
        .and_then(|p| p["condition"].as_str())
        .expect("low_rsi_absorption condition");
    let def = JsVal::from_json_value(&r4["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "r4 validate_pack errors: {:?}", res.errors);
    assert_eq!(r4["name"], "trading-standard-rsi-v1-p49-r4");
    let main_legs = main["definition"]["buyLegs"].as_array().unwrap();
    let r4_legs = r4["definition"]["buyLegs"].as_array().unwrap();
    assert_eq!(main_legs.len(), 13, "v58 主包 13 买腿");
    assert_eq!(r4_legs.len(), 13);
    assert_eq!(&r4_legs[..12], &main_legs[..12]);
    assert_eq!(r4_legs[12], main_legs[12], "主包 P49 须与 r4 P49 逐字一致（含 tradesNetBuyShortWinBnb > 0.16 与 C 口径门控）");
    assert_eq!(strip_reversal_noise_guard_from_sell_legs(&r4["definition"]["sellLegs"]), strip_reversal_noise_guard_from_sell_legs(&main["definition"]["sellLegs"]));
    for id in ["rsiExhaustReversal", "rsiExhaustLateReversal"] {
        let mc = main["definition"]["sellLegs"].as_array().unwrap().iter().find(|l| l["id"] == id).unwrap()["condition"].as_str().unwrap();
        assert!(mc.ends_with(REVERSAL_NOISE_GUARD_CLAUSE), "主包 {id} 须带 v61 护栏");
        let rc = r4["definition"]["sellLegs"].as_array().unwrap().iter().find(|l| l["id"] == id).unwrap()["condition"].as_str().unwrap();
        assert_eq!(rc, mc, "r4 与主包 {id} 条件须逐字一致（含 v61 护栏）");
    }
    let c4 = r4_legs[12]["condition"].as_str().unwrap();
    let c3b = r3b["definition"]["buyLegs"].as_array().unwrap()[12]["condition"].as_str().unwrap();
    assert_eq!(c4.matches(pat_cond).count(), 1, "P49 条件须内嵌一次 pattern 表达式");
    let norm = |s: &str| {
        let mut v: Vec<String> = s.split(" AND ").map(|x| x.trim().to_string()).collect();
        v.sort();
        v
    };
    let mut expected = norm(c3b);
    expected.push("tradesNetBuyShortWinBnb > 0.16".to_string());
    expected.push("(downLegSmallSellBundleBlockCount IS NULL OR downLegSmallSellBundleBlockCount < 3)".to_string());
    expected.push("(marketCap IS NULL OR marketCap < 25 OR tokenAgeSec > 150)".to_string());
    expected.sort();
    assert_eq!(norm(c4), expected, "r4 = r3b 子句集合 + tradesNetBuyShortWinBnb > 0.16 + downLegSmallSellBundleBlockCount C 口径门控（仅重排）");
    assert!(c4.contains("tradesNetBuyShortWinBnb > 0.16"), "r4 P49 须含短窗净买确认子句");
    assert!(c4.contains("(downLegSmallSellBundleBlockCount IS NULL OR downLegSmallSellBundleBlockCount < 3)"), "r4 P49 须含 C 口径下跌腿小额捆绑门控");
    // 点位要求全部在 pattern 表达式内；tokenType/可交易时长/质量护栏在另外的其它要求
    assert!(pat_cond.contains("rsiLife <= 45"));
    assert!(pat_cond.contains("drawdownFromHighest <= -40"));
    assert!(pat_cond.contains("chg30Pct <= 0"));
    assert!(pat_cond.contains("tailBuyBnb4s >= 0.05"));
    assert!(pat_cond.contains("tailBuyShare4s >= 0.10"));
    assert!(pat_cond.contains("curBlockSellSharePct <= 55"));
    assert!(pat_cond.contains("curBlockSellBundleDump == 0"));
    assert!(!pat_cond.contains("tokenType"), "pattern 表达式不得含 tokenType");
    assert!(!pat_cond.contains("tradableAgeSec"));
    assert!(!pat_cond.contains("firstBlockBuySupplyPct"));
    assert!(!pat_cond.contains("notoriousWalletSupplyPct"));
    assert!(c4.contains("tokenType == \"strong_market_maker\""));
    assert!(c4.contains("tradableAgeSec >= 12"));
    assert!(c4.contains("firstBlockBuySupplyPct < 8.5"));
    assert!(c4.contains("(notoriousWalletSupplyPct IS NULL OR notoriousWalletSupplyPct < 2.4)"));
}
