//! trading-standard-rsi-v1 策略包结构校验（零 DB / 零网络）：
//! 五类别 × 上升/下跌 × 企稳/小反弹 四维 20 买腿；上升腿 fallLegSec<=0/NULL cards=8；
//! 下跌腿 cards=3（企稳 fallLegSec>=5 / 小反弹 fallLegSec>0）；
//! 企稳支 vs 小反弹支按 reboundFromPostPeakLowPct 互斥拆分；
//! 所有买腿保留 uniqueTraderCount / tailBuy* / fallLegMaxDrop3sPct / dipTriggerDropPct / max10sDropPct 过滤。

use std::path::PathBuf;

use richer_strategy::strategy::constants::FactorKeySets;
use richer_strategy::strategy::validate::validate_pack;
use richer_strategy::JsVal;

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
    assert_eq!(legs.len(), 20, "五类别 × 上升/下跌 × 企稳/小反弹 = 20 买腿");
    let mut types = Vec::new();
    for l in legs {
        let c = l["condition"].as_str().expect("condition string");
        assert!(!c.starts_with("tokenType == \"market_maker_early\""), "market_maker_early 停交易");
        let start = c.find('"').expect("tokenType quote") + 1;
        let end = c[start..].find('"').expect("tokenType quote end") + start;
        types.push(c[start..end].to_string());
        assert!(c.contains("(uniqueTraderCount >= 21)"), "uniqueTraderCount 过滤: {c}");
        assert!(c.contains("(tailBuyBnb4s >= 0.0099)"), "tailBuyBnb4s 过滤: {c}");
        assert!(
            c.contains("(tailBuyShare4s IS NULL OR tailBuyShare4s >= 0.00667)"),
            "tailBuyShare4s 过滤: {c}"
        );
        assert!(
            c.contains("(fallLegMaxDrop3sPct IS NULL OR fallLegMaxDrop3sPct <= 26.23)"),
            "fallLegMaxDrop3sPct 过滤（不接急跌）: {c}"
        );
        assert!(
            c.contains("(dipTriggerDropPct >= -23.68)"),
            "dipTriggerDropPct 过滤（不接急跌）: {c}"
        );
        assert!(
            c.contains("(max10sDropPct < 65)"),
            "max10sDropPct 过滤（不接急跌）: {c}"
        );
        let prio = l["priority"].as_i64().expect("priority number");
        let cards = l["cards"].as_i64().expect("cards number");
        let is_rise = prio < 30;
        let is_stab = (20..=24).contains(&prio) || (30..=34).contains(&prio);
        let is_reb = (25..=29).contains(&prio) || (35..=39).contains(&prio);
        assert!(is_stab ^ is_reb, "priority 须归入企稳支或小反弹支之一: {prio}");
        if is_stab {
            assert!(
                c.contains("sellStreakBlocks <= 1 AND reboundFromPostPeakLowPct < 5"),
                "企稳支：连续卖块≤1 且未反弹≥5%: {c}"
            );
            assert!(
                c.contains("chg5Pct <= 0 AND chg5Pct > -25"),
                "企稳支：5s 未上行且 5s 跌幅≤25%: {c}"
            );
            assert!(
                c.contains("(rsiLife <= 35 OR (rsiLife <= 48 AND (currentVsLaunchPct <= 60 OR tradedBlkCount <= 8)))"),
                "企稳支 RSI 低位条件: {c}"
            );
            assert!(!c.contains("reboundFromPostPeakLowPct >= 5"), "企稳支不带小反弹下界: {c}");
            assert!(!c.contains("rsiLife > rsiLifePrev"), "企稳支不要求 RSI 回升: {c}");
        } else {
            assert!(
                c.contains("reboundFromPostPeakLowPct >= 5 AND reboundFromPostPeakLowPct <= 15"),
                "小反弹支：距峰后低点反弹 5~15%: {c}"
            );
            assert!(
                c.contains("priceVsPrevBlockClosePct > 0 AND priceVsPrevBlockClosePct <= 2.5"),
                "小反弹支：单块涨幅 0~2.5%: {c}"
            );
            assert!(c.contains("rsiLife > rsiLifePrev"), "小反弹支：RSI 回升: {c}");
            assert!(!c.contains("sellStreakBlocks <= 1"), "小反弹支不带连续卖块守卫: {c}");
        }
        if is_rise {
            assert!(
                c.contains("(fallLegSec <= 0 OR fallLegSec IS NULL)"),
                "上升腿 fallLegSec 守卫: {c}"
            );
            assert!(!c.contains("smartCopyWalletCircPct"), "上升腿不加 smartCopy 过滤: {c}");
            assert_eq!(cards, 8, "上升腿加量 cards=8");
        } else {
            assert!(
                !c.contains("(fallLegSec <= 0 OR fallLegSec IS NULL)"),
                "下跌腿不含上升守卫: {c}"
            );
            if is_stab {
                assert!(c.contains("(fallLegSec >= 5)"), "企稳下跌腿排除刚开跌短腿: {c}");
            } else {
                assert!(c.contains("fallLegSec > 0"), "小反弹下跌腿 fallLegSec 守卫: {c}");
            }
            assert!(!c.contains("smartCopyWalletCircPct"), "下跌腿不挂 smartCopy 过滤: {c}");
            assert_eq!(cards, 3, "下跌腿缩量 cards=3");
        }
    }
    let five = vec![
        "strong_market_maker",
        "market_maker_late",
        "market_maker_regular",
        "suspected_market_maker",
        "popular",
    ];
    let mut expected_types = Vec::new();
    for _ in 0..4 {
        expected_types.extend(five.iter().copied());
    }
    assert_eq!(types, expected_types);
    let priorities: Vec<i64> = legs.iter().map(|l| l["priority"].as_i64().unwrap()).collect();
    assert_eq!(priorities, (20..=39).collect::<Vec<i64>>());
    // 2026-12-27 四窗 A/B：删除 profitLockExit 5 腿（卖 30→25），走 RSI + 其余止损腿
    // 2026-12-27 agy 审计 P0-1：删除 4 条恒被卖门拒的 weakZhuang* 死检测腿（卖 25→21）
    let sell_legs = v["definition"]["sellLegs"].as_array().expect("sellLegs array");
    assert_eq!(sell_legs.len(), 21, "profitLockExit 5 腿 + weakZhuang* 4 死腿已删除");
    assert!(
        sell_legs.iter().all(|l| !l["id"].as_str().unwrap_or("").starts_with("profitLockExit")),
        "不应残留 profitLockExit 卖腿"
    );
    assert!(
        sell_legs.iter().all(|l| !l["id"].as_str().unwrap_or("").starts_with("weakZhuang")),
        "不应残留恒被门拒的 weakZhuang* 死检测腿"
    );
}

fn load_pack(name: &str) -> serde_json::Value {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let text = std::fs::read_to_string(
        root.join(format!("config/strategy-packs/{name}.json")),
    )
    .unwrap_or_else(|e| panic!("read {name}: {e}"));
    serde_json::from_str(&text).expect("parse pack json")
}

#[test]
fn rsi_pack_hs15_appends_hard_stop_15_leg() {
    let v = load_pack("trading-standard-rsi-v1-hs15");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
    let sell = v["definition"]["sellLegs"].as_array().unwrap();
    assert_eq!(sell.len(), 26, "v25 卖 25 腿 + hardStopLoss15 追加末位");
    let last = &sell[25];
    assert_eq!(last["id"], "hardStopLoss15");
    assert_eq!(last["condition"], "profitPercent <= -15");
    assert_eq!(last["priority"], 2);
    assert_eq!(last["cards"], "all");
    assert_eq!(last["bypassDebounce"], false);
    assert_eq!(last["sellDebounce"]["debounceMs"], 3500);
    assert_eq!(last["sellDebounce"]["minTicks"], 8);
    assert_eq!(last["sellDebounce"]["maxWaitMs"], 120000);
    // 原 hardStopLoss 保留兜底，其余腿不带冷却字段
    assert!(sell.iter().any(|l| l["id"] == "hardStopLoss" && l["condition"] == "profitPercent <= -30"));
    assert!(sell.iter().all(|l| l.get("reentryCooldownSec").is_none()));
}

#[test]
fn rsi_pack_hs15_cd60_sets_reentry_cooldown_on_stop_legs() {
    let v = load_pack("trading-standard-rsi-v1-hs15-cd60");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);
    let sell = v["definition"]["sellLegs"].as_array().unwrap();
    assert_eq!(sell.len(), 26);
    let mut cooldown_ids: Vec<&str> = Vec::new();
    for l in sell {
        let id = l["id"].as_str().unwrap();
        let is_stop = id == "hardStopLoss15"
            || id == "hardStopLoss"
            || id == "stallStop"
            || id.starts_with("downtrendStop");
        if is_stop {
            assert_eq!(l["reentryCooldownSec"], 60, "止损腿应配冷却 60s: {id}");
            cooldown_ids.push(id);
        } else {
            assert!(l.get("reentryCooldownSec").is_none(), "非止损腿不应配冷却: {id}");
        }
    }
    assert_eq!(cooldown_ids.len(), 17, "17 条止损腿（stallStop + 14 downtrendStop + hardStopLoss + hardStopLoss15）");
}
