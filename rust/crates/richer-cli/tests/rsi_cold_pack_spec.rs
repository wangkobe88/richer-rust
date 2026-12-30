//! 独立低活跃度（cold 冷门币）策略候选包结构校验（零 DB / 零网络）。
//! cold 包 = V49 的 5 条模式腿（P20 企稳上升腿 / P25 小反弹上升腿 / P30 企稳下跌腿 / P35 小反弹下跌腿 / P42 高反弹）
//! 将 tokenType 改为 "cold"，其余子句与 V49 逐字一致；卖腿与主包 9 腿一致。

use std::path::PathBuf;

use richer_strategy::strategy::constants::FactorKeySets;
use richer_strategy::strategy::validate::validate_pack;
use richer_strategy::JsVal;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn load_pack(name: &str) -> serde_json::Value {
    let text = std::fs::read_to_string(root().join(format!("config/strategy-packs/{name}.json")))
        .unwrap_or_else(|e| panic!("read {name}: {e}"));
    serde_json::from_str(&text).expect("parse pack json")
}

fn validate(v: &serde_json::Value) {
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
}

const REVERSAL_NOISE_GUARD_CLAUSE: &str = " AND ((entryRsiLife IS NULL OR entryRsiLife > 35 OR entryDrawdownFromHighest IS NULL OR entryDrawdownFromHighest > -30) OR (priceVsPrevBlockClosePct <= -0.5 AND curBlockTotalBnb >= 0.02)))";

/// v61 起主包 RSI 反转 B/C 卖腿带低位买入噪声触发护栏；与历史 cold 候选包卖腿对比前剥离。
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
fn cold_pack_uses_only_cold_type_buy_legs_and_v49_sell_legs() {
    let v = load_pack("trading-standard-rsi-v1-cold");
    validate(&v);
    let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(legs.len(), 5, "cold 包仅 5 条 V49 模式腿（当前可交易 6 类买腿全关）");
    for l in legs {
        let c = l["condition"].as_str().expect("condition");
        assert!(c.starts_with("tokenType == \"cold\" AND "), "买腿须仅针对 cold: {c}");
        assert!(
            c.contains("tailBuyBnb4s >= 0.0099") || c.contains("tailBuyBnb4s >= 0.015"),
            "cold 买腿缺 tailBuyBnb4s 过滤: {c}"
        );
        for need in [
            "tradableAgeSec >= 12",
            "famousBuySharePct >= 3",
            "uniqueTraderCount >= 21",
            "fallLegMaxDrop3sPct",
            "evenClusterHoldCircPct <= 41.9",
            "idleSecSinceLastSubstantialTick < 1.9",
            "famousSell30ToLifetimePct",
            "tokenAgeAtHighestPriceSec >= 10",
        ] {
            assert!(c.contains(need), "cold 买腿缺 V49 子句 {need}: {c}");
        }
        // 企稳/小反弹 4 腿保留 dipTriggerDropPct >= -23.68 与 max10sDropPct < 65；P42 高反弹腿用 V49 原版 max10sDropPct < 60
        if l["priority"].as_i64().unwrap() != 43 {
            assert!(c.contains("dipTriggerDropPct >= -23.68"), "缺 dipTrigger: {c}");
            assert!(c.contains("max10sDropPct < 65"), "缺 max10sDropPct<65: {c}");
        } else {
            assert!(c.contains("max10sDropPct IS NULL OR max10sDropPct < 60"), "P42 须保留 V49 原版 max10sDropPct<60: {c}");
        }
    }
    let main = load_pack("trading-standard-rsi-v1");
    assert_eq!(
        strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]),
        strip_reversal_noise_guard_from_sell_legs(&main["definition"]["sellLegs"]),
        "卖腿须与主包 9 腿逐字相同（剥离 v61 护栏后）"
    );
}

#[test]
fn cold_rlx_pack_relaxes_only_activity_scale_clauses() {
    let cold = load_pack("trading-standard-rsi-v1-cold");
    let v = load_pack("trading-standard-rsi-v1-cold-rlx");
    validate(&v);
    let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(legs.len(), 5);
    let cold_legs = cold["definition"]["buyLegs"].as_array().unwrap();
    for (a, b) in legs.iter().zip(cold_legs.iter()) {
        let ca = a["condition"].as_str().unwrap();
        let cb = b["condition"].as_str().unwrap();
        assert_eq!(
            ca.replace("uniqueTraderCount >= 10", "uniqueTraderCount >= 21")
                .replace("idleSecSinceLastSubstantialTick < 5", "idleSecSinceLastSubstantialTick < 1.9")
                .replace("curBlockBuyBnb >= 0.01", "curBlockBuyBnb >= 0.05"),
            cb,
            "rlx 只允许三处活动尺度缩放，其余须与 cold 逐字一致"
        );
    }
    assert_eq!(v["definition"]["sellLegs"], cold["definition"]["sellLegs"]);
}

#[test]
fn cold_probe_and_candidate_packs_validate_with_v49_sell_legs() {
    let main = load_pack("trading-standard-rsi-v1");
    let sell_legs = strip_reversal_noise_guard_from_sell_legs(&main["definition"]["sellLegs"]);
    for name in [
        "trading-standard-rsi-v1-cold-a",
        "trading-standard-rsi-v1-cold-b",
        "trading-standard-rsi-v1-cold-c",
        "trading-standard-rsi-v1-cold-c-nopeak",
        "trading-standard-rsi-v1-cold-d1",
        "trading-standard-rsi-v1-cold-d2",
        "trading-standard-rsi-v1-cold-d3",
        "trading-standard-rsi-v1-cold-d4",
        "trading-standard-rsi-v1-cold-diag",
    ] {
        let v = load_pack(name);
        validate(&v);
        let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
        assert_eq!(legs.len(), 1, "{name} 应仅 1 条冷门币买腿（当前主包买腿全关）");
        let c = legs[0]["condition"].as_str().expect("condition");
        assert!(c.starts_with("tokenType == \"cold\" AND "), "{name} 须仅针对 cold: {c}");
        assert_eq!(
            strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]),
            sell_legs,
            "{name} 卖腿须与主包 9 腿逐字相同（剥离 v61 护栏后）"
        );
    }
    let d1 = load_pack("trading-standard-rsi-v1-cold-d1");
    let c = d1["definition"]["buyLegs"][0]["condition"].as_str().unwrap();
    assert!(c.contains("famousBuySharePct >= 3"));
    assert!(c.contains("tailBuyBnb4s >= 0.05"));
    assert!(c.contains("curBlockSellSharePct <= 55"));
    assert!(!c.contains("tokenAgeAtHighestPriceSec"), "D1（最终候选）去掉 peak10：cold 探针 w0 对照 Cnopeak 更优");
    let d3 = load_pack("trading-standard-rsi-v1-cold-d3");
    assert!(d3["definition"]["buyLegs"][0]["condition"]
        .as_str()
        .unwrap()
        .contains("tradedBlkCount >= 10"));
}


#[test]
fn cold_optimized_candidates_validate_and_carry_expected_filters() {
    let main = load_pack("trading-standard-rsi-v1");
    let sell_legs = strip_reversal_noise_guard_from_sell_legs(&main["definition"]["sellLegs"]);
    for name in [
        "trading-standard-rsi-v1-cold-e1",
        "trading-standard-rsi-v1-cold-e2",
        "trading-standard-rsi-v1-cold-e3",
        "trading-standard-rsi-v1-cold-e5",
        "trading-standard-rsi-v1-cold-f1",
        "trading-standard-rsi-v1-cold-f2",
        "trading-standard-rsi-v1-cold-f4",
        "trading-standard-rsi-v1-cold-h1",
        "trading-standard-rsi-v1-cold-h2",
        "trading-standard-rsi-v1-cold-h3",
        "trading-standard-rsi-v1-cold-h4",
    ] {
        let v = load_pack(name);
        validate(&v);
        let legs = v["definition"]["buyLegs"].as_array().expect("buyLegs");
        assert_eq!(legs.len(), 1, "{name} 应仅 1 条冷门币买腿");
        assert_eq!(
            strip_reversal_noise_guard_from_sell_legs(&v["definition"]["sellLegs"]),
            sell_legs,
            "{name} 卖腿须与主包 9 腿逐字相同（剥离 v61 护栏后）"
        );
    }
    let cond = |name: &str| load_pack(name)["definition"]["buyLegs"][0]["condition"]
        .as_str()
        .unwrap()
        .to_string();
    let e1 = cond("trading-standard-rsi-v1-cold-e1");
    assert!(e1.contains("sinceLastFamousBigBuySec <= 30"));
    assert!(e1.contains("devHoldSupplyPct <= 0"));
    assert!(e1.contains("marketCap <= 10"));
    assert!(cond("trading-standard-rsi-v1-cold-h2").contains("currentVsLaunchPct <= 52"));
    let h3 = cond("trading-standard-rsi-v1-cold-h3");
    assert!(h3.contains("tradedBlkCount >= 8"));
    assert!(h3.contains("sinceLastFamousBigBuySec <= 30"));
    assert!(cond("trading-standard-rsi-v1-cold-h1").contains("buyWallets >= 9"));
}
