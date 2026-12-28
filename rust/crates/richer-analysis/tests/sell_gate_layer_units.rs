//! T479 sell-gate layer / factor sell filter:
//! `famous_hold` no longer governs downtrend stop legs (hard-stop bottom leg
//! `profitPercent <= -30`; downtrendStop A/B/F/Floor `fallLegSec`-signature legs
//! were already exempt via T257).

use richer_analysis::factor_sell_filter::{
    init_factor_sell_filter, is_hard_stop_loss_condition, judge_factor_sell_filter,
};
use richer_analysis::jsutil::prop;
use richer_analysis::sell_gate_layer::{evaluate_sell_gate_arms, judge_sell_gate_layer};
use richer_strategy::JsVal;
use serde_json::json;

fn jsv(v: serde_json::Value) -> JsVal {
    JsVal::from_json_value(&v)
}

fn norm_cfg() -> JsVal {
    let raw = jsv(json!({"enabled": true}));
    init_factor_sell_filter(Some(&raw), || Ok(()))
        .expect("normalize")
        .expect("cfg")
}

/// 复刻实盘 b172bd46 SI 05:31:35.977 的 famous_hold 命中帧
/// （famous 大买 26s 前、60s 卖出 0.789B；持仓 7.16%；任意新入场 17s 前）。
fn famous_hit_factors() -> JsVal {
    jsv(json!({
        "profitPercent": -32.9063,
        "currentVsLaunchPct": 120.33,
        "sinceLastFamousBigBuySec": 26.0,
        "recentFamousSellBnb": 0.789,
        "famousCopyWalletCircPct": 7.1582,
        "sinceLastFamousAnyBuySec": 17.0,
        "sinceEntryFamousNearLaunchBuyBnb": 0.0,
        "sinceLastSmartBigBuySec": 21.0,
        "recentSmartSellBnb": 0.5162,
        "smartCopyWalletCircPct": 0.0,
        "sinceLastSmartAnyBuySec": 21.0,
        "smartBigPosRemainPct": 0.0,
        "machineNetBuy180": 0.1425,
        "chg30Pct": -35.32,
        "peakProfitPct": 2.1466,
        "chg5Pct": -24.41,
        "fallLegSec": 0.0,
        "fallLegSecAfterEntry": 9.33,
        "fallLegDepthPctAfterEntry": 28.48,
        "blockGapLe1Pct64": 96.88,
        "marketCap": 9.94,
        "currentPrice": 2.0
    }))
}

#[test]
fn hard_stop_loss_condition_signature() {
    // 命中：首个合取项 `profitPercent <= -<N>`（含括号/空白/后继 AND 子句）
    for c in [
        "profitPercent <= -30",
        "profitPercent <= -15",
        "profitPercent<=-30",
        "  profitPercent   <=   -30  ",
        "(profitPercent <= -30)",
        "profitPercent <= -30 AND ((boughtByPointType != 'market_maker_rhythm_pit') OR boughtByPointType IS NULL)",
    ] {
        assert!(is_hard_stop_loss_condition(c), "应命中: {c}");
    }
    // 不命中：非止损/正阈值/非首合取项/其它腿
    for c in [
        "",
        "profitPercent >= 20",
        "profitPercent > 100 AND fallLegDepthPct >= 5",
        "profitPercent <= 1.0",
        "profitPercent <= 20",
        "fallLegSecAfterEntry >= 15 AND fallLegDepthPctAfterEntry >= 15 AND profitPercent <= -25",
        "boughtByPointType == 'x' AND profitPercent <= -30",
        "idleSecSinceLastSubstantialTick >= 55",
    ] {
        assert!(!is_hard_stop_loss_condition(c), "不应命中: {c}");
    }
}

#[test]
fn legacy_judge_exempts_famous_hold_on_hard_stop_leg_only() {
    let cfg = norm_cfg();
    let f = famous_hit_factors();

    // 硬止损兜底腿：famous_hold 不拦
    let hard_stop = jsv(json!({"id": "sell_9_2", "condition": "profitPercent <= -30"}));
    let r = judge_factor_sell_filter(&cfg, &f, Some(&hard_stop));
    assert!(!r.blocked, "硬止损腿不应被 famous_hold 拦");
    assert_eq!(r.rule, None);

    // 非止损腿（止盈/RSI 等）仍被 famous_hold 拦
    let other = jsv(json!({"id": "sell_1_0", "condition": "profitPercent >= 20"}));
    let r2 = judge_factor_sell_filter(&cfg, &f, Some(&other));
    assert!(r2.blocked);
    assert_eq!(r2.rule, Some("famous_hold"));

    // 下跌止损 A/B/F/Floor（fallLegSec 签名）原本就豁免（T257）
    let downtrend = jsv(json!({
        "id": "sell_3_1",
        "condition": "marketCap >= 8.1 AND marketCap < 13.4 AND fallLegSecAfterEntry >= 15 AND fallLegDepthPctAfterEntry >= 15"
    }));
    let r3 = judge_factor_sell_filter(&cfg, &f, Some(&downtrend));
    assert!(!r3.blocked);
    assert_eq!(r3.rule, None);
}

#[test]
fn gate_layer_arms_marks_hard_stop_leg_exempt_from_famous_hold() {
    let cfg = norm_cfg();
    let f = famous_hit_factors();
    let hard_stop = jsv(json!({"id": "sell_9_2", "condition": "profitPercent <= -30"}));

    let arms = evaluate_sell_gate_arms(Some(&cfg), Some(&f), Some(&hard_stop));
    assert!(arms.hard_stop_leg);
    assert!(!arms.famous_hit, "硬止损腿 famous_hit 必须为 false");
    assert_eq!(arms.famous_exempt.as_str(), Some("hard_stop_loss"));
    // smart_hold 不在本次豁免范围内（其自身判据仍生效）
    assert!(!arms.smart_hit, "本帧 smart 因大持仓剩余 0% 已放行");

    let dec = judge_sell_gate_layer(Some(&cfg), Some(&f), Some(&hard_stop));
    assert!(!dec.blocked);
    assert_eq!(dec.rule, None);
    assert_eq!(prop(&dec.gate_layer, "pass"), JsVal::Bool(true));
    // famous_hold 行：hit=false、exempt=hard_stop_loss、triggerRule 指向 T479
    let rows = match prop(&dec.gate_layer, "rows") {
        JsVal::Array(a) => a,
        _ => panic!("rows 应为数组"),
    };
    let famous_row = rows
        .iter()
        .find(|r| matches!(prop(r, "id"), JsVal::String(ref s) if s == "famous_hold"))
        .expect("famous_hold 行");
    assert_eq!(prop(famous_row, "hit"), JsVal::Bool(false));
    assert_eq!(prop(famous_row, "blocked"), JsVal::Bool(false));
    assert_eq!(prop(famous_row, "exempt").as_str(), Some("hard_stop_loss"));
    assert!(prop(famous_row, "triggerRule")
        .as_str()
        .unwrap_or("")
        .contains("T479"));

    // 对照：非止损腿 famous_hit=true / blocked=true / rule=famous_hold
    let other = jsv(json!({"id": "sell_1_0", "condition": "profitPercent >= 20"}));
    let dec2 = judge_sell_gate_layer(Some(&cfg), Some(&f), Some(&other));
    assert!(dec2.blocked);
    assert_eq!(dec2.rule, Some("famous_hold"));
    let arms2 = evaluate_sell_gate_arms(Some(&cfg), Some(&f), Some(&other));
    assert!(!arms2.hard_stop_leg);
    assert!(arms2.famous_hit);
}
