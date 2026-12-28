//! RSI 合成因子条件校验与注入测试（零 DB/零网络）。

use richer_core::rsi::RsiFactorSnapshot;
use richer_strategy::js_value::JsValue;
use richer_strategy::strategy::value::JsVal;
use richer_strategy::strategy::{validate_legs, FactorKeySets};
use richer_strategy::FactorResults;

#[test]
fn rsi_synthetic_keys_accepted_in_buy_and_sell_conditions() {
    let ks = FactorKeySets::baseline();
    let legs: JsVal = serde_json::from_value(serde_json::json!([{
        "condition": "tokenType IS NOT NULL AND tokenType != \"cold\" AND rsiLife <= 32 AND rsiLife > rsiLifePrev AND blockVolShrinkPct <= 70 AND priceVsPrevBlockClosePct < 0"
    }]))
    .unwrap();
    let r = validate_legs("buy", &legs, &ks);
    assert!(r.valid, "buy RSI condition rejected: {:?}", r.errors);

    let sell: JsVal = serde_json::from_value(serde_json::json!([{
        "condition": "profitPercent >= 8 AND rsiLife >= 60 AND rsiLife < rsiLifePrev AND blockVolShrinkPct <= 60",
        "cards": "all",
        "bypassDebounce": true
    }]))
    .unwrap();
    let r = validate_legs("sell", &sell, &ks);
    assert!(r.valid, "sell RSI condition rejected: {:?}", r.errors);

    // 真正拼错的键仍必须拒
    let bad: JsVal = serde_json::from_value(serde_json::json!([{
        "condition": "rsiLifeTypo <= 32"
    }]))
    .unwrap();
    let r = validate_legs("buy", &bad, &ks);
    assert!(!r.valid);
}

#[test]
fn zigzag_synthetic_keys_accepted_and_injected() {
    let ks = FactorKeySets::baseline();
    let legs: JsVal = serde_json::from_value(serde_json::json!([{
        "condition": "zigzagCycleCount >= 1 AND zigzagReversalCount >= 1 AND zigzagCycleNewHighCount >= 0 AND zigzagMaxPullbackPct >= 15"
    }]))
    .unwrap();
    let r = validate_legs("buy", &legs, &ks);
    assert!(r.valid, "buy zigzag condition rejected: {:?}", r.errors);
    let bad: JsVal = serde_json::from_value(serde_json::json!([{
        "condition": "zigzagCycleCountTypo >= 1"
    }]))
    .unwrap();
    assert!(!validate_legs("buy", &bad, &ks).valid);

    let base = FactorResults::from_object_pairs([("tokenAgeSec", JsValue::Number(10.0))]);
    let snap = RsiFactorSnapshot {
        zigzag_reversal_count: Some(2.0),
        zigzag_cycle_count: Some(1.0),
        zigzag_cycle_new_high_count: Some(1.0),
        zigzag_max_pullback_pct: Some(22.5),
        ..Default::default()
    };
    let fr = base.with_extra_numbers(snap.pairs());
    match &fr {
        FactorResults::Object(obj) => {
            assert_eq!(obj.get_str("zigzagReversalCount"), Some(&JsValue::Number(2.0)));
            assert_eq!(obj.get_str("zigzagCycleCount"), Some(&JsValue::Number(1.0)));
            assert_eq!(obj.get_str("zigzagCycleNewHighCount"), Some(&JsValue::Number(1.0)));
            assert_eq!(obj.get_str("zigzagMaxPullbackPct"), Some(&JsValue::Number(22.5)));
        }
        other => panic!("unexpected FactorResults: {other:?}"),
    }
    // 缺数据（默认快照）→ 注入 Null（条件裸比较恒 false fail-closed）
    let fr_null = base.with_extra_numbers(RsiFactorSnapshot::default().pairs());
    match &fr_null {
        FactorResults::Object(obj) => {
            assert_eq!(obj.get_str("zigzagCycleCount"), Some(&JsValue::Null));
        }
        other => panic!("unexpected FactorResults: {other:?}"),
    }
}

#[test]
fn factor_results_extra_numbers_inject_and_keep_nulls() {
    let base = FactorResults::from_object_pairs([("tokenAgeSec", JsValue::Number(10.0))]);
    let snap = RsiFactorSnapshot {
        rsi_life: Some(25.5),
        rsi_life_prev: Some(20.0),
        block_vol_shrink_pct: Some(55.0),
        ..Default::default()
    };
    let fr = base.with_extra_numbers(snap.pairs());
    match &fr {
        FactorResults::Object(obj) => {
            assert_eq!(obj.get_str("tokenAgeSec"), Some(&JsValue::Number(10.0)));
            assert_eq!(obj.get_str("rsiLife"), Some(&JsValue::Number(25.5)));
            assert_eq!(obj.get_str("rsiLifePrev"), Some(&JsValue::Number(20.0)));
            assert_eq!(obj.get_str("rsiBlock2"), Some(&JsValue::Null));
            assert_eq!(obj.get_str("rsiLifePeriod"), Some(&JsValue::Null));
        }
        other => panic!("unexpected FactorResults: {other:?}"),
    }
}
