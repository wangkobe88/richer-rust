//! 合成因子 `reboundFromBuyLowPct`（自买入后持仓期最低价上行幅度 %）口径单测：
//! - 未跌破买入价：最低价含买入价 → 恒等于 profitPercent；
//! - 跌破后反弹：以持仓期最低价为分母，不再被买入价拖成负利润；
//! - 最低价只降不升；无持仓/无有效价 → None（fail-closed 注入 Null）。

use std::sync::{Arc, Mutex};

use richer_core::jsnum::JsValue;
use richer_fa::types::{BuyState, FaTick, ProcessOptions, TokenInfo};
use richer_fa::{FaConfig, FactorAggregator, SharedFaState};

const T0: f64 = 1_700_000_000_000.0;

fn make_fa() -> FactorAggregator {
    FactorAggregator::new_simple(
        FaConfig::default(),
        Arc::new(Mutex::new(SharedFaState::default())),
    )
}

fn register(fa: &mut FactorAggregator, token: &str, supply: f64) {
    fa.register_token(
        token,
        &TokenInfo {
            created_at_ms: Some(T0),
            total_supply: Some(supply),
            platform: Some("fourmeme".to_string()),
            ..Default::default()
        },
        T0,
    );
}

fn mk_tick(token: &str, trade: &str, price_bnb: f64, ts: f64, blk: i64) -> FaTick {
    FaTick {
        token_address: token.to_string(),
        trade_type: Some(JsValue::Str(trade.to_string())),
        trader_address: Some("w".to_string()),
        sender_address: Some("w".to_string()),
        price_bnb,
        price_usd: Some(price_bnb * 745.0),
        bnb_amount: 0.1,
        token_amount: 1e5,
        block_number: Some(blk),
        timestamp: Some(ts),
        tx_hash: Some(format!("0x{ts}")),
        log_index: Some(1),
        ..Default::default()
    }
}

fn push_tick(fa: &mut FactorAggregator, token: &str, trade: &str, price: f64, ts: f64, blk: i64) {
    fa.process_tick(&mk_tick(token, trade, price, ts, blk), ProcessOptions::js_default())
        .expect("tick result")
        .expect("tick ok");
}

fn buy_state(price_bnb: f64, ts: f64) -> BuyState {
    BuyState {
        buy_price_bnb: Some(price_bnb),
        buy_price_usd: Some(price_bnb * 745.0),
        buy_time: Some(ts),
        buy_signal_at: Some(ts),
        buy_executed_price_bnb: None,
    }
}

fn reb(fa: &FactorAggregator, token: &str) -> Option<f64> {
    fa.rsi_factors(token).and_then(|s| s.rebound_from_buy_low_pct)
}

#[test]
fn rebound_equals_profit_when_price_never_below_buy() {
    let mut fa = make_fa();
    register(&mut fa, "0xt", 1e9);
    push_tick(&mut fa, "0xt", "buy", 1e-8, T0 + 1000.0, 1);
    fa.set_buy_state("0xt", &buy_state(1e-8, T0 + 1000.0), "default", T0 + 1000.0);
    push_tick(&mut fa, "0xt", "buy", 1.08e-8, T0 + 2000.0, 2);
    let r = reb(&fa, "0xt").expect("rebound");
    assert!((r - 8.0).abs() < 1e-9, "expected +8% from buy low, got {r}");
    // 未跌破买入价时与 profitPercent 完全一致（FA build 口径）
    let f = fa.build_factor_map("0xt", T0 + 2000.0).expect("factors");
    let profit = match f.get("profitPercent") {
        Some(richer_fa::types::FactorValue::Number(x)) => *x,
        other => panic!("profitPercent: {other:?}"),
    };
    assert!((profit - r).abs() < 1e-9, "profit {profit} != rebound {r}");
}

#[test]
fn rebound_uses_lowest_since_buy_after_dip() {
    let mut fa = make_fa();
    register(&mut fa, "0xd", 1e9);
    push_tick(&mut fa, "0xd", "buy", 1e-8, T0 + 1000.0, 1);
    fa.set_buy_state("0xd", &buy_state(1e-8, T0 + 1000.0), "default", T0 + 1000.0);
    // 跌到 0.6e-8（仍高于买价？否，是 -40%）→ 最低价 = 0.6e-8
    push_tick(&mut fa, "0xd", "sell", 0.6e-8, T0 + 2000.0, 2);
    assert_eq!(reb(&fa, "0xd"), Some(0.0));
    // 反弹到 0.9e-8：profitPercent=-10%，但从最低点上来 +50%
    push_tick(&mut fa, "0xd", "buy", 0.9e-8, T0 + 3000.0, 3);
    let r = reb(&fa, "0xd").expect("rebound");
    assert!((r - 50.0).abs() < 1e-9, "expected +50% from low, got {r}");
    let f = fa.build_factor_map("0xd", T0 + 3000.0).expect("factors");
    let profit = match f.get("profitPercent") {
        Some(richer_fa::types::FactorValue::Number(x)) => *x,
        other => panic!("profitPercent: {other:?}"),
    };
    assert!((profit + 10.0).abs() < 1e-9, "profit {profit}");
    // 最低价只降不升：再跌到 0.7e-8 仍以 0.6e-8 为低点 → +16.666…%
    push_tick(&mut fa, "0xd", "sell", 0.7e-8, T0 + 4000.0, 4);
    let r2 = reb(&fa, "0xd").expect("rebound");
    assert!((r2 - (0.1 / 0.6 * 100.0)).abs() < 1e-9, "got {r2}");
    // 回到 0.9e-8 仍是 +50%（低点不变）
    push_tick(&mut fa, "0xd", "buy", 0.9e-8, T0 + 5000.0, 5);
    let r3 = reb(&fa, "0xd").expect("rebound");
    assert!((r3 - 50.0).abs() < 1e-9, "got {r3}");
}

#[test]
fn rebound_none_without_position_and_snapshot_injects_key() {
    let mut fa = make_fa();
    register(&mut fa, "0xn", 1e9);
    push_tick(&mut fa, "0xn", "buy", 1e-8, T0 + 1000.0, 1);
    assert_eq!(reb(&fa, "0xn"), None, "无持仓 → None fail-closed");
    // pairs 含新键（合成因子注入通道）
    let snap = fa.rsi_factors("0xn").expect("snapshot");
    let pairs = snap.pairs();
    assert!(pairs.iter().any(|(k, v)| *k == "reboundFromBuyLowPct" && v.is_none()));
    assert!(richer_core::rsi::SYNTHETIC_RSI_FACTOR_KEYS.contains(&"reboundFromBuyLowPct"));
}
