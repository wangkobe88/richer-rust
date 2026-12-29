//! RSI 合成因子与 FA 可靠价格分支集成测试（零 DB/零网络）。

use std::sync::{Arc, Mutex};

use richer_core::rsi::RsiTracker;
use richer_fa::shared::SharedFaState;
use richer_fa::types::{FaTick, ProcessOptions};
use richer_fa::{FactorAggregator, FaConfig};

fn make_fa() -> FactorAggregator {
    let shared = Arc::new(Mutex::new(SharedFaState::default()));
    FactorAggregator::new(FaConfig::default(), shared)
}

fn tick(block: i64, log_idx: i64, ts: f64, price: f64, bnb: f64, side: &str) -> FaTick {
    FaTick {
        token_address: "0xtoken".to_string(),
        trade_type: Some(richer_core::jsnum::JsValue::Str(side.to_string())),
        trader_address: Some("0xtrader".to_string()),
        sender_address: Some("0xwallet".to_string()),
        price_bnb: price,
        price_usd: Some(price * 600.0),
        bnb_amount: bnb,
        token_amount: 1000.0,
        offers: None,
        funds_bnb: None,
        block_number: Some(block),
        timestamp: Some(ts),
        tx_hash: Some(format!("0x{block:x}{log_idx:x}")),
        log_index: Some(log_idx),
        platform: Some("fourmeme".to_string()),
        quote_token: None,
        price_outlier: Some(false),
        price_accepted: Some(true),
        vt: None,
    }
}

#[test]
fn process_tick_updates_rsi_tracker_on_reliable_ticks_only() {
    let mut fa = make_fa();
    let opts = ProcessOptions {
        emit_factors: false,
        defer_wallet: false,
    };
    // 3 交易块：价格 10 -> 12 -> 11（每块一笔可靠价）
    for (i, (bn, p)) in [(100i64, 10.0f64), (101, 12.0), (102, 11.0)].iter().enumerate() {
        let t = tick(*bn, 1, 1000.0 + i as f64 * 450.0, *p, 0.01, "buy");
        fa.process_tick(&t, opts).unwrap();
    }
    // 同块重复 tick 更新块内收盘；尘 tick（< minPriceUpdateBnb）不推进交易块数量
    let same = tick(102, 2, 1901.0, 11.5, 0.01, "sell");
    fa.process_tick(&same, opts).unwrap();
    let dust = tick(103, 1, 2500.0, 9.0, 0.0001, "sell");
    fa.process_tick(&dust, opts).unwrap();

    let snap = fa.rsi_factors("0xtoken").expect("snapshot");
    let tracker = fa.rsi_tracker("0xtoken").expect("tracker");
    assert_eq!(tracker.traded_block_count(), 3);
    assert_eq!(snap.rsi_life_period, Some(2.0));
    assert!(snap.rsi_life.is_some());
    // 与独立 RsiTracker 同源喂入逐位一致
    let mut ref_t = RsiTracker::default();
    ref_t.on_reliable_tick(10.0, 0.01, Some(100), 1000.0);
    ref_t.on_reliable_tick(12.0, 0.01, Some(101), 1450.0);
    ref_t.on_reliable_tick(11.0, 0.01, Some(102), 1900.0);
    ref_t.on_reliable_tick(11.5, 0.01, Some(102), 1901.0);
    // nearestFallLegMaxDrop3sPct 由 FA rsi_factors 从 state._rel_price_trend 摆动结构
    // 填充（独立 RsiTracker 不持有该状态，默认 None）；其余 RSI 字段逐位一致。
    let mut ref_snap = ref_t.snapshot();
    ref_snap.nearest_fall_leg_max_drop3s_pct = snap.nearest_fall_leg_max_drop3s_pct;
    ref_snap.recent_famous_sell_30s_bnb = snap.recent_famous_sell_30s_bnb;
    ref_snap.token_age_at_highest_price_sec = snap.token_age_at_highest_price_sec;
    assert_eq!(snap.token_age_at_highest_price_sec, Some(0.45));
    assert_eq!(snap, ref_snap);
}

#[test]
fn outlier_or_late_price_does_not_advance_rsi_blocks() {
    let mut fa = make_fa();
    let opts = ProcessOptions {
        emit_factors: false,
        defer_wallet: false,
    };
    fa.process_tick(&tick(100, 1, 1000.0, 10.0, 0.01, "buy"), opts)
        .unwrap();
    // 同块重复
    fa.process_tick(&tick(100, 2, 1100.0, 10.5, 0.01, "sell"), opts)
        .unwrap();
    assert_eq!(fa.rsi_factors("0xtoken").unwrap().rsi_life_period, Some(2.0));
    assert_eq!(fa.rsi_tracker("0xtoken").unwrap().traded_block_count(), 1);
    // 旧块迟到行不推进（block 99 < 当前 100）
    fa.process_tick(&tick(99, 1, 1050.0, 9.0, 0.01, "sell"), opts)
        .unwrap();
    assert_eq!(fa.rsi_tracker("0xtoken").unwrap().traded_block_count(), 1);
}
