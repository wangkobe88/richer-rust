//! trading-standard-rsi-v1 策略包结构校验（零 DB / 零网络）：
//! 五类别 × 上升腿/下跌腿双买臂（10 买腿）；上升腿 fallLegSec<=0/NULL cards=8；
//! 下跌腿 fallLegSec>0 cards=3（无 smartCopy 过滤）；
//! 两条买臂均保留 uniqueTraderCount / tailBuy* / fallLegMaxDrop3sPct / dipTriggerDropPct / max10sDropPct 过滤。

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
    assert_eq!(legs.len(), 10, "五类别 × 上升/下跌 双买臂 = 10 买腿");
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
        if is_rise {
            assert!(
                c.contains("(fallLegSec <= 0 OR fallLegSec IS NULL)"),
                "上升腿 fallLegSec 守卫: {c}"
            );
            assert!(!c.contains("smartCopyWalletCircPct"), "上升腿不加 smartCopy 过滤: {c}");
            assert_eq!(cards, 8, "上升腿加量 cards=8");
        } else {
            assert!(
                c.contains("(fallLegSec <= 0 OR fallLegSec IS NULL)") == false
                    && c.contains("fallLegSec > 0"),
                "下跌腿 fallLegSec 守卫: {c}"
            );
            assert!(!c.contains("smartCopyWalletCircPct"), "下跌腿不挂 smartCopy 过滤: {c}");
            assert_eq!(cards, 3, "下跌腿缩量 cards=3");
        }
    }
    assert_eq!(
        types,
        vec![
            "strong_market_maker",
            "market_maker_late",
            "market_maker_regular",
            "suspected_market_maker",
            "popular",
            "strong_market_maker",
            "market_maker_late",
            "market_maker_regular",
            "suspected_market_maker",
            "popular"
        ]
    );
    let priorities: Vec<i64> = legs.iter().map(|l| l["priority"].as_i64().unwrap()).collect();
    assert_eq!(priorities, vec![20, 21, 22, 24, 25, 30, 31, 32, 34, 35]);
    // 2026-12-27 四窗 A/B：删除 profitLockExit 5 腿（卖 30→25），走 RSI + 其余止损腿
    let sell_legs = v["definition"]["sellLegs"].as_array().expect("sellLegs array");
    assert_eq!(sell_legs.len(), 12, "v28 删除 downtrendStop 14 腿（卖 26→12）");
    let hard_stop = sell_legs.iter().find(|l| l["id"] == "hardStopLoss").expect("hardStopLoss exists");
    assert!(
        hard_stop["condition"].as_str().unwrap().contains("profitPercent <= -30 AND fallLegSecAfterEntry >= 15"),
        "hardStopLoss 含下跌持续确认: {}",
        hard_stop["condition"]
    );
    let out_exit = sell_legs
        .iter()
        .find(|l| l["id"] == "outTradableTypeExit")
        .expect("outTradableTypeExit exists");
    assert_eq!(out_exit["condition"].as_str().unwrap(), "outOfTradableSec >= 30");
    assert_eq!(out_exit["cards"].as_str().unwrap(), "all");
    assert_eq!(out_exit["bypassDebounce"].as_bool().unwrap(), true);
    assert!(
        sell_legs.iter().all(|l| !l["id"].as_str().unwrap_or("").starts_with("downtrendStop")),
        "v28 已删除全部 downtrendStop 卖腿"
    );
    assert!(
        sell_legs.iter().all(|l| !l["condition"].as_str().unwrap_or("").contains("fallLegDepthPctAfterEntry")),
        "不应残留 fallLegDepthPctAfterEntry 卖腿"
    );
    assert!(
        sell_legs.iter().all(|l| !l["id"].as_str().unwrap_or("").starts_with("profitLockExit")),
        "不应残留 profitLockExit 卖腿"
    );
}
