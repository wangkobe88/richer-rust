//! M5 factor_adapter: unique FA FactorMap → FactorResults adapter (zero DB/clock).

use richer_engine::factor_adapter::*;
use richer_fa::types::FactorMap;
use richer_strategy::{FactorResults, JsValue};

fn sample_map() -> FactorMap {
    let mut m = FactorMap::new();
    m.insert_number("tokenAgeSec", 20.0);
    m.insert_number("nanKey", f64::NAN);
    m.insert_number("posInf", f64::INFINITY);
    m.insert_number("negInf", f64::NEG_INFINITY);
    m.insert_number("negZero", -0.0);
    m.insert_string("symbol", "TEST".to_string());
    m.insert_bool("isBuy", true);
    m.insert_null("nullKey");
    m.insert_undefined("undefKey");
    // 缺失键不插入：仅确保 map 中没有 missingKey
    assert!(!m.contains_key("missingKey"));
    m
}

#[test]
fn adapter_maps_every_value_kind_and_preserves_key_order() {
    let map = sample_map();
    let results = adapter_for_frame(&map);
    let keys = factor_results_keys(&results);
    assert_eq!(
        keys,
        vec![
            "tokenAgeSec",
            "nanKey",
            "posInf",
            "negInf",
            "negZero",
            "symbol",
            "isBuy",
            "nullKey",
            "undefKey"
        ]
    );
    assert!(matches!(
        factor_results_get(&results, "tokenAgeSec"),
        Some(JsValue::Number(n)) if *n == 20.0
    ));
    assert!(matches!(
        factor_results_get(&results, "nanKey"),
        Some(JsValue::Number(n)) if n.is_nan()
    ));
    assert!(matches!(
        factor_results_get(&results, "posInf"),
        Some(JsValue::Number(n)) if *n == f64::INFINITY
    ));
    assert!(matches!(
        factor_results_get(&results, "negInf"),
        Some(JsValue::Number(n)) if *n == f64::NEG_INFINITY
    ));
    match factor_results_get(&results, "negZero") {
        Some(JsValue::Number(n)) => {
            assert_eq!(*n, 0.0);
            assert!(n.is_sign_negative());
        }
        other => panic!("negZero expected Number, got {other:?}"),
    }
    assert!(matches!(
        factor_results_get(&results, "symbol"),
        Some(JsValue::String(s)) if s == "TEST"
    ));
    assert!(matches!(
        factor_results_get(&results, "isBuy"),
        Some(JsValue::Bool(true))
    ));
    assert!(matches!(
        factor_results_get(&results, "nullKey"),
        Some(JsValue::Null)
    ));
    assert!(matches!(
        factor_results_get(&results, "undefKey"),
        Some(JsValue::Undefined)
    ));
    assert!(factor_results_get(&results, "missingKey").is_none());
}

#[test]
fn empty_map_converts_to_empty_object() {
    let map = FactorMap::new();
    let results = adapter_for_frame(&map);
    assert_eq!(results, FactorResults::empty_object());
    assert!(factor_results_keys(&results).is_empty());
}

#[test]
fn conversion_counter_one_per_frame() {
    let mut counter = ConversionCounter::new();
    let map = sample_map();
    counter.begin_frame();
    let _f1 = EvalFrame::from_fa_fire_map(&map, &mut counter);
    assert_eq!(counter.current_frame_conversions(), 1);
    let frame = counter.end_frame();
    assert_eq!(frame, vec![1]);

    counter.begin_frame();
    let _f2 = adapter_for_frame_counted(&map, &mut counter);
    let frame = counter.end_frame();
    assert_eq!(frame, vec![1]);
    counter.assert_one_per_frame().unwrap();
    assert_eq!(counter.total_conversions(), 2);
    assert_eq!(counter.frame_count(), 2);

    // A frame that converts twice is caught by the invariant check.
    let mut bad = ConversionCounter::new();
    bad.begin_frame();
    let _ = adapter_for_frame_counted(&map, &mut bad);
    let _ = adapter_for_frame_counted(&map, &mut bad);
    let _ = bad.end_frame();
    assert!(bad.assert_one_per_frame().is_err());
    assert_eq!(bad.completed_frame_counts(), vec![2]);
}

#[test]
fn eval_frame_borrows_single_shared_factor_results() {
    let mut counter = ConversionCounter::new();
    counter.begin_frame();
    let map = sample_map();
    let frame = EvalFrame::from_fa_fire_map_for_token(&map, "0xtoken", &mut counter);
    assert_eq!(frame.token_address(), Some("0xtoken"));
    assert!(factor_results_get(frame.factors(), "symbol").is_some());
    let factors = frame.into_factors();
    assert!(matches!(
        factor_results_get(&factors, "symbol"),
        Some(JsValue::String(s)) if s == "TEST"
    ));
}

#[test]
fn nonblocking_open_frame_validated() {
    let mut counter = ConversionCounter::new();
    let map = sample_map();
    counter.begin_frame();
    let _ = adapter_for_frame_counted(&map, &mut counter);
    let _ = adapter_for_frame_counted(&map, &mut counter);
    // without end_frame the open frame is still validated
    assert!(counter.assert_one_per_frame().is_err());
}

#[test]
fn derived_tail_buy_share4s_injected_into_fr_and_jsval() {
    use richer_strategy::strategy::value::JsVal;
    let mut m = FactorMap::new();
    m.insert_number("tailBuyBnb4s", 0.5);
    m.insert_number("actTotalBnb", 10.0);
    let fr = with_rsi_factors(adapter_for_frame(&m), None);
    match factor_results_get(&fr, "tailBuyShare4s") {
        Some(JsValue::Number(n)) => assert!((n - 0.05).abs() < 1e-12),
        other => panic!("tailBuyShare4s expected Number 0.05, got {other:?}"),
    }

    // 分母缺失 / <= 0 → Null（IS NULL 可判，缺证据 fail-open）
    let mut m0 = FactorMap::new();
    m0.insert_number("tailBuyBnb4s", 0.0);
    m0.insert_number("actTotalBnb", 0.0);
    let fr0 = with_rsi_factors(adapter_for_frame(&m0), None);
    assert!(matches!(
        factor_results_get(&fr0, "tailBuyShare4s"),
        Some(JsValue::Null)
    ));

    // JsVal 路径（live / 门层 / 信号 metadata 共用）
    let j = JsVal::from_json_value(&serde_json::json!({"tailBuyBnb4s": 0.25, "actTotalBnb": 5.0}));
    let out = inject_synthetic_into_jsval(&j, Some("popular"), None);
    let share = out.prop("tailBuyShare4s");
    assert!(matches!(share, JsVal::Number(n) if (n - 0.05).abs() < 1e-12));
    assert!(matches!(out.prop("tokenType"), JsVal::String(s) if s == "popular"));

    let out_null = inject_rsi_into_jsval(&JsVal::from_json_value(&serde_json::json!({})), None);
    assert!(matches!(out_null.prop("tailBuyShare4s"), JsVal::Null));
}

#[test]
fn trend_factors_snapshot_keeps_tail_buy_share4s_drops_other_derived() {
    use richer_engine::r#abstract::lifecycle::build_factor_values_for_time_series;
    use richer_strategy::strategy::value::JsVal;
    // 买腿条件引用 tailBuyShare4s → 必须进 trendFactors 快照（页面因子 chip 展示用）；
    // 其余派生合成键仍不进快照（保持既有 metadata 键集）。
    let j = JsVal::from_json_value(&serde_json::json!({"tailBuyBnb4s": 0.25, "actTotalBnb": 5.0}));
    let out = inject_synthetic_into_jsval(&j, Some("popular"), None);
    let out = inject_token_cards(&out, Some(2.0));
    let trend = build_factor_values_for_time_series(&out);
    let obj = trend.as_object().expect("trendFactors object");
    assert!(
        matches!(obj.get("tailBuyShare4s"), Some(serde_json::Value::Number(n)) if (n.as_f64().unwrap() - 0.05).abs() < 1e-12),
        "tailBuyShare4s should be in trendFactors"
    );
    assert!(!obj.contains_key("tokenCards"), "other derived keys stay excluded");
}

#[test]
fn tradable_age_sec_injected_into_jsval() {
    use richer_strategy::strategy::value::JsVal;
    let j = JsVal::from_json_value(&serde_json::json!({"tokenType": "popular"}));
    let out = inject_tradable_total_sec(&j, Some(69.0));
    assert!(matches!(out.prop("tradableTotalSec"), JsVal::Number(n) if (n - 69.0).abs() < 1e-12));
    assert!(matches!(out.prop("tokenType"), JsVal::String(s) if s == "popular"));
    // None（不在可交易类别/未记录）→ Null，条件串 IS NULL 可判
    let out_null = inject_tradable_total_sec(&j, None);
    assert!(matches!(out_null.prop("tradableTotalSec"), JsVal::Null));
    // 非 Object 原样返回
    assert!(matches!(inject_tradable_total_sec(&JsVal::Null, Some(1.0)), JsVal::Null));
}

#[test]
fn out_of_tradable_sec_injected_into_jsval() {
    use richer_strategy::strategy::value::JsVal;
    let j = JsVal::from_json_value(&serde_json::json!({"tokenType": "cold"}));
    let out = inject_out_of_tradable_sec(&j, Some(30.5));
    assert!(matches!(out.prop("outOfTradableSec"), JsVal::Number(n) if (n - 30.5).abs() < 1e-12));
    assert!(matches!(out.prop("tokenType"), JsVal::String(s) if s == "cold"));
    // 当前可交易/从未跌出 → Null，条件 outOfTradableSec >= N 裸比较恒 false
    let out_null = inject_out_of_tradable_sec(&j, None);
    assert!(matches!(out_null.prop("outOfTradableSec"), JsVal::Null));
    // 非 Object 原样返回
    assert!(matches!(inject_out_of_tradable_sec(&JsVal::Null, Some(1.0)), JsVal::Null));
}
