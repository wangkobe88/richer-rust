//! trading-standard-rsi-v1 策略包 v11 结构校验（零 DB / 零网络）：
//! market_maker_early 停交易（移除买腿）+ 五类别买腿条件含 uniqueTraderCount / tailBuy* / fallLegMaxDrop3sPct / dipTriggerDropPct / max10sDropPct 过滤。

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
    assert_eq!(legs.len(), 5, "market_maker_early buy leg removed");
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
    }
    assert_eq!(
        types,
        vec![
            "strong_market_maker",
            "market_maker_late",
            "market_maker_regular",
            "suspected_market_maker",
            "popular"
        ]
    );
    // 2026-12-27 四窗 A/B：删除 profitLockExit 5 腿（卖 30→25），走 RSI + 其余止损腿
    let sell_legs = v["definition"]["sellLegs"].as_array().expect("sellLegs array");
    assert_eq!(sell_legs.len(), 25, "profitLockExit 5 腿已删除");
    assert!(
        sell_legs.iter().all(|l| !l["id"].as_str().unwrap_or("").starts_with("profitLockExit")),
        "不应残留 profitLockExit 卖腿"
    );
}
