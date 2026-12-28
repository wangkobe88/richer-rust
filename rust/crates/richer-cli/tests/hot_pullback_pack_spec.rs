//! trading-standard-rsi-v1-hot-pullback-hold-mcap30 单腿候选包校验（零 DB / 零网络）：
//! 只激活 1 条买腿（P45 hot_uptrend_pullback + 低位站稳 postPeakLowAgeSec>=3 + peakMcapBnb<=30），卖腿沿用主包 23 腿；
//! 买腿条件含 hot_uptrend_pullback 模式表达式子串（classify_for_leg 子串优先命中）。

use std::path::PathBuf;

use richer_strategy::strategy::constants::FactorKeySets;
use richer_strategy::strategy::pattern_type::{
    compile_pattern_type_config, default_pattern_known_factor_keys,
};
use richer_strategy::strategy::validate::validate_pack;
use richer_strategy::JsVal;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

#[test]
fn hot_pullback_pack_validates_single_buy_leg() {
    let root = repo_root();
    let pack_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1-hot-pullback-hold-mcap30.json"),
    )
    .expect("read hot-pullback pack");
    let v: serde_json::Value = serde_json::from_str(&pack_text).expect("parse pack json");
    let def = JsVal::from_json_value(&v["definition"]);
    let res = validate_pack(&def, &FactorKeySets::baseline());
    assert!(res.valid, "validate_pack errors: {:?}", res.errors);

    let buy = v["definition"]["buyLegs"].as_array().expect("buyLegs");
    assert_eq!(buy.len(), 1, "只激活 1 条买腿");
    let sell = v["definition"]["sellLegs"].as_array().expect("sellLegs");
    assert_eq!(sell.len(), 23, "卖腿沿用主包 23 腿");
    assert_eq!(buy[0]["priority"], 45);
    let cond = buy[0]["condition"].as_str().expect("condition");
    assert!(cond.contains("famousBuySharePct >= 3"));
    assert!(cond.contains("tradableAgeSec >= 12"));

    // pattern 配置：新腿条件子串唯一命中 hot_uptrend_pullback
    let pt_text = std::fs::read_to_string(root.join("config/pattern-types/default.json"))
        .expect("read pattern-types");
    let pt_raw: serde_json::Value = serde_json::from_str(&pt_text).expect("parse pattern-types");
    let cfg = compile_pattern_type_config(&pt_raw, Some(&default_pattern_known_factor_keys()))
        .expect("compile pattern types");
    let pat = cfg
        .pattern_by_id("hot_uptrend_pullback")
        .expect("hot_uptrend_pullback defined");
    assert!(
        cond.contains(&pat.condition),
        "买腿条件须含模式表达式原文（classify_for_leg 子串优先）"
    );
    let hits: Vec<&str> = cfg
        .patterns
        .iter()
        .filter(|p| cond.contains(&p.condition))
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(hits, vec!["hot_uptrend_pullback"]);

    // 主包旧 24 条买腿不得含新模式表达式（v39 分类不漂移）
    let main_text = std::fs::read_to_string(
        root.join("config/strategy-packs/trading-standard-rsi-v1.json"),
    )
    .expect("read main pack");
    let main_v: serde_json::Value = serde_json::from_str(&main_text).expect("parse main");
    for l in main_v["definition"]["buyLegs"].as_array().unwrap() {
        let c = l["condition"].as_str().unwrap();
        if l["priority"] == 45 {
            assert!(
                c.contains(&pat.condition),
                "主包 P45 应含 hot_uptrend_pullback 表达式"
            );
        } else {
            assert!(
                !c.contains(&pat.condition),
                "主包 P{} 不应含 hot_uptrend_pullback 表达式",
                l["priority"]
            );
        }
    }
}
