//! 代币生命周期分类 + pointType `tokenType` 拆分判据集成测试（零 DB/网络）。

use std::collections::HashSet;
use std::path::PathBuf;

use richer_strategy::js_value::JsValue;
use richer_strategy::strategy::token_lifecycle::{
    compile_token_lifecycle_config, validate_token_type_refs_against, LifecycleSegmentBuilder,
    TokenLifecycleTracker,
};
use richer_strategy::condition_evaluator::ConditionEvaluator;
use richer_strategy::strategy::value::{JsVal, OrderedMap};
use richer_strategy::FactorKeySets;
use richer_strategy::FactorResults;
use serde_json::json;

fn default_config() -> serde_json::Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../config/token-lifecycle/default.json");
    let text = std::fs::read_to_string(&p).expect("默认分类配置缺失");
    serde_json::from_str(&text).expect("默认分类配置 JSON 非法")
}

fn known_keys() -> HashSet<String> {
    FactorKeySets::baseline()
        .fa
        .iter()
        .filter_map(|v| match v {
            JsValue::String(s) => Some(s.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn default_lifecycle_config_compiles_and_refs_are_defined() {
    let known = known_keys();
    let cfg = compile_token_lifecycle_config(&default_config(), Some(&known))
        .expect("默认分类配置编译失败")
        .expect("默认分类配置不应关闭");
    assert!(cfg.classes.len() >= 7);
    assert_eq!(cfg.fallback, "other");
    let _ = validate_token_type_refs_against;
}

#[test]
fn default_lifecycle_config_conditions_are_shape_only_and_stay_aligned() {
    let cfg_raw = default_config();
    let classes = cfg_raw["classes"].as_array().expect("classes");
    let forbidden = [
        "top1HolderSupplyPct",
        "top2HolderCircPct",
        "devSelfBuySupplyPct",
        "devHoldSupplyPct",
        "famousBuySharePct",
        "famousHoldSharePct",
        "famousLifetimeBuyN",
        "smartLifetimeBuyN",
        "tokenAgeSec",
    ];
    for c in classes {
        let id = c["id"].as_str().unwrap_or("?");
        let enter = c["enter"].as_str().unwrap_or("");
        let stay = c.get("stay").and_then(|v| v.as_str()).unwrap_or(enter);
        for k in forbidden {
            assert!(!enter.contains(k), "{id}.enter 含策略/筹码键 {k}");
            assert!(!stay.contains(k), "{id}.stay 含策略/筹码键 {k}");
        }
        // stay 与 enter 同用盘面盘形指标：stay 至少覆盖 enter 的核心指标之一
        assert!(!stay.trim().is_empty(), "{id}.stay 为空");
        // 强势做市币必须有单位时间成交额门槛（10s 窗 actTotalBnb；与旧强势做市币
        // pointType 3.75 同线），不得只靠笔数/块间隔/捆绑占比（低额票会被误归强势）
        if id == "strong_market_maker" {
            assert!(enter.contains("actTotalBnb >="), "{id}.enter 缺单位时间成交额门槛");
            assert!(stay.contains("actTotalBnb >="), "{id}.stay 缺单位时间成交额门槛");
        }
        // 热门币：10s 瞬时热度之外还必须有 30s 滚动窗口平均热度（笔速 + 交易量），
        // 不用 sinceLaunch 全期均值（避免热度起得晚的票被早期冷清稀释）
        if id == "popular" {
            assert!(enter.contains("actTradesPerSec30s >="), "{id}.enter 缺 30s 平均笔速门槛");
            assert!(stay.contains("actTradesPerSec30s >="), "{id}.stay 缺 30s 平均笔速门槛");
            assert!(enter.contains("actTotalBnb30s >="), "{id}.enter 缺 30s 交易量门槛");
            assert!(stay.contains("actTotalBnb30s >="), "{id}.stay 缺 30s 交易量门槛");
            assert!(!enter.contains("tradesPerSecSinceLaunch"), "{id}.enter 不得用全期均值 sinceLaunch");
            assert!(!stay.contains("tradesPerSecSinceLaunch"), "{id}.stay 不得用全期均值 sinceLaunch");
        }
    }
}

/// 从表达式里解析首个 `actTotalBnb <op> <num>` 的 (op, 数值)（须为独立键，
/// 不匹配 `actTotalBnb30s` 等前缀键）。
fn first_act_total_bnb_threshold(expr: &str) -> Option<(String, f64)> {
    let needle = "actTotalBnb";
    let bytes = expr.as_bytes();
    let mut start = 0usize;
    while let Some(pos) = expr[start..].find(needle) {
        let i = start + pos;
        let end = i + needle.len();
        let next = bytes.get(end).copied().unwrap_or(0);
        if !(next.is_ascii_alphanumeric() || next == b'_') {
            let mut it = expr[end..].split_whitespace();
            let op = it.next()?.to_string();
            if !matches!(op.as_str(), ">=" | ">" | "<=" | "<" | "==") {
                return None;
            }
            let val: f64 = it
                .next()?
                .trim_start_matches(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
                .trim_end_matches(|c: char| !(c.is_ascii_digit() || c == '.'))
                .parse()
                .ok()?;
            return Some((op, val));
        }
        start = end;
    }
    None
}

/// 可交易六类（做市族 5 类 + popular）的 enter/stay 都必须有严于 0.6 的
/// actTotalBnb 门槛（2026-12-30 用户裁定：actTotalBnb ≤ 0.6 的做市停摆票不得
/// 留在可交易 tokenType 内；suspected.stay 0.6→>0.6、popular.stay 0.5→>0.6，
/// 其余四类原本门槛已 ≥1.0）。cold / weak_zhuang 不属于可交易六类，不在此列。
#[test]
fn default_lifecycle_tradable_classes_require_act_total_bnb_above_0_6() {
    let cfg_raw = default_config();
    let classes = cfg_raw["classes"].as_array().expect("classes");
    for id in [
        "strong_market_maker",
        "market_maker_late",
        "market_maker_regular",
        "market_maker_early",
        "suspected_market_maker",
        "popular",
    ] {
        let c = classes
            .iter()
            .find(|c| c["id"].as_str() == Some(id))
            .unwrap_or_else(|| panic!("缺少类别 {id}"));
        for field in ["enter", "stay"] {
            let expr = c[field].as_str().unwrap_or("");
            let (op, val) = first_act_total_bnb_threshold(expr)
                .unwrap_or_else(|| panic!("{id}.{field} 缺 actTotalBnb 要求"));
            let ok = match op.as_str() {
                ">" => val >= 0.6,
                ">=" => val > 0.6,
                other => panic!("{id}.{field} actTotalBnb 比较方向异常: {other}"),
            };
            assert!(ok, "{id}.{field} actTotalBnb 门槛须严于 0.6: {op} {val}");
        }
    }
    let pop = classes.iter().find(|c| c["id"] == "popular").unwrap();
    assert!(pop["stay"].as_str().unwrap().contains("actTotalBnb > 0.6"));
    let susp = classes
        .iter()
        .find(|c| c["id"] == "suspected_market_maker")
        .unwrap();
    assert!(susp["stay"].as_str().unwrap().contains("actTotalBnb > 0.6"));
}

#[test]
fn tracker_upgrades_to_higher_priority_class_while_stay_holds() {
    let raw = json!({
        "fallback": "other",
        "classes": [
            {"id":"regular","label":"做市","family":"mm","enter":"x >= 10","stay":"x >= 5","minDwellBlocks":1},
            {"id":"suspected","label":"疑似","family":"mm","enter":"x >= 1","stay":"x >= 0","minDwellBlocks":1}
        ]
    });
    let cfg = compile_token_lifecycle_config(&raw, None).unwrap().unwrap();
    let mut tr = TokenLifecycleTracker::default();
    let fx = |x: f64| {
        FactorResults::from_js_value(
            &JsValue::from_fixture_json(&json!({"x": x})).unwrap(),
        )
    };
    // 首块仅满足 suspected（低优先级）；下一块满足 regular（高优先级）→ 必须升级
    let s1 = tr.observe("t", &cfg, 10, &fx(1.0));
    assert_eq!(s1.token_type, "suspected");
    let s2 = tr.observe("t", &cfg, 11, &fx(10.0));
    assert_eq!(s2.token_type, "regular");
    assert_eq!(s2.rule, "enter:regular");
    // regular 的 stay 仍成立（即使 enter 不再成立）→ 保持 regular
    let s3 = tr.observe("t", &cfg, 12, &fx(6.0));
    assert_eq!(s3.token_type, "regular");
    // regular 既 exit 又 stay 不成立（x<5）→ 回落到怀疑/兜底
    let s4 = tr.observe("t", &cfg, 13, &fx(2.0));
    assert_eq!(s4.token_type, "suspected");
}

#[test]
fn tracker_state_machine_and_segments_smoke() {
    let raw = json!({
        "fallback": "other",
        "classes": [
            {"id":"hot","label":"高热","family":"heat","enter":"x >= 10","stay":"x >= 5","exit":"x <= 1","minDwellBlocks":2},
            {"id":"cold","label":"冷门","family":"cold","enter":"x <= 2","minDwellBlocks":1}
        ]
    });
    let cfg = compile_token_lifecycle_config(&raw, None).unwrap().unwrap();
    let mut tr = TokenLifecycleTracker::default();
    let mut sb = LifecycleSegmentBuilder::default();
    let fx = |x: f64| {
        FactorResults::from_js_value(
            &JsValue::from_fixture_json(&json!({"x": x})).unwrap(),
        )
    };
    let s1 = tr.observe("t", &cfg, 10, &fx(10.0));
    sb.observe("t", 10, 1000, &s1);
    assert_eq!(s1.token_type, "hot");
    let s2 = tr.observe("t", &cfg, 11, &fx(10.0));
    sb.observe("t", 11, 2000, &s2);
    let s3 = tr.observe("t", &cfg, 12, &fx(0.0));
    sb.observe("t", 12, 3000, &s3);
    assert_eq!(s3.token_type, "cold");
    // 同块重复 observe 不变
    assert_eq!(tr.observe("t", &cfg, 12, &fx(10.0)).token_type, "cold");
    let segs = sb.close_all();
    assert_eq!(segs.len(), 2);
    assert_eq!(segs[0].token_type, "hot");
    assert_eq!(segs[0].start_block, 10);
    assert_eq!(segs[0].end_block, 11);
    assert_eq!(segs[1].token_type, "cold");
    assert_eq!(segs[1].start_block, 12);
    let _ = ConditionEvaluator::new();
}


#[test]
fn may_trigger_uses_known_token_type_to_reject_nonmatching_legs() {
    use richer_strategy::strategy::StrategyEngine;
    use richer_strategy::FactorKeySet;
    let config: JsVal = serde_json::from_value(json!({
        "id": "buy_a",
        "name": "A",
        "action": "buy",
        "priority": 1,
        "condition": "tokenType == \"a\" AND x >= 5"
    }))
    .unwrap();
    let engine = StrategyEngine::with_strategies(&[config]).unwrap();
    let fr_other = FactorResults::from_js_value(
        &JsValue::from_fixture_json(&json!({"x": 10, "tokenType": "b"})).unwrap(),
    );
    let fr_match = FactorResults::from_js_value(
        &JsValue::from_fixture_json(&json!({"x": 10, "tokenType": "a"})).unwrap(),
    );
    let known_both = FactorKeySet::from_strings(["x".to_string(), "tokenType".to_string()]);
    let known_no_tt = FactorKeySet::from_strings(["x".to_string()]);
    use richer_strategy::condition_evaluator::KnownKeys;
    // tokenType known + mismatched → definitively false (rejected by cheap screen)
    assert!(!engine.may_trigger(
        &fr_other,
        1000.0,
        None,
        Some("buy"),
        None,
        KnownKeys::Set(&known_both),
    ));
    // tokenType known + matched → possible
    assert!(engine.may_trigger(
        &fr_match,
        1000.0,
        None,
        Some("buy"),
        None,
        KnownKeys::Set(&known_both),
    ));
    // tokenType not in known set → UNKNOWN → conservative pass
    assert!(engine.may_trigger(
        &fr_other,
        1000.0,
        None,
        Some("buy"),
        None,
        KnownKeys::Set(&known_no_tt),
    ));
}
