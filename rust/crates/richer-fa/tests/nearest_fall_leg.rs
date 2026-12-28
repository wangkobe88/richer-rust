//! 合成因子 `nearestFallLegMaxDrop3sPct`（买入点位最邻近的下跌腿内任意 ≤3 秒窗
//! 最大跌幅 %）口径单测：
//! - 上升腿（last_dir=1）：取上一段已确认下跌腿（swings 最后一个 High → 紧随 Low），
//!   与当前下跌腿键 `fallLegMaxDrop3sPct`（上升腿恒 null）区分开；
//! - 下跌腿（last_dir=-1）：取当前下跌腿（与 `fallLegMaxDrop3sPct` 同值）；
//! - 未定向（last_dir=0）：整体不涨=同 early-down 当前下跌；整体上涨无下跌腿=null；
//! - 区间严格限定在腿内 [start_ts, end_ts]（端点含）；
//! - 合成因子注入通道：SYNTHETIC_RSI_FACTOR_KEYS + rsi_factors snapshot.pairs()。

use std::sync::{Arc, Mutex};

use richer_core::jsnum::JsValue;
use richer_fa::swings::{detect_swings_on_pairs, TREND_SWING_PCT};
use richer_fa::trend_cognition::{
    nearest_fall_leg_max_drop3s_pct, nearest_fall_leg_max_drop3s_pct_from_state,
};
use richer_fa::types::{FaTick, ProcessOptions, TokenInfo};
use richer_fa::{FaConfig, FactorAggregator, SharedFaState};

const T0: f64 = 1_700_000_000_000.0;

fn pts(v: &[(f64, f64)]) -> Vec<(f64, f64)> {
    v.iter().map(|&(dt, p)| (T0 + dt, p)).collect()
}

fn nearest(p: &[(f64, f64)]) -> Option<f64> {
    let sw = detect_swings_on_pairs(p, TREND_SWING_PCT);
    let dir = sw.last_dir?;
    nearest_fall_leg_max_drop3s_pct(p, &sw, dir)
}

/// 上升腿 + 前一段已确认下跌腿：
/// 100 → 104 → 107 → 106（确认 Low=100, dir=1）→ 125（ext）→ 118（-5.6% 确认 High=125,
/// dir=-1）→ 100（ext 低点）→ 106（+6% 确认 Low=100, dir=1）→ 112。
/// 上一段下跌腿 = [125@+4000ms → 100@+6000ms]（2s 内跌 20%）。
#[test]
fn rising_leg_uses_previous_confirmed_fall_leg() {
    let p = pts(&[
        (0.0, 100.0),
        (1000.0, 104.0),
        (2000.0, 107.0),
        (3000.0, 106.0),
        (4000.0, 125.0),
        (5000.0, 118.0),
        (6000.0, 100.0),
        (7000.0, 106.0),
        (8000.0, 112.0),
    ]);
    let sw = detect_swings_on_pairs(&p, TREND_SWING_PCT);
    assert_eq!(sw.last_dir, Some(1), "末端应在上升腿");
    assert_eq!(
        nearest(&p),
        Some(20.0),
        "最邻近下跌腿 125→100（2s）的最大 3s 跌幅 = 20%"
    );
}

/// 区间端点严格限定 [High.dt, Low.dt]：腿外的旧/新价格不参与。
#[test]
fn range_limited_to_nearest_fall_leg_endpoints() {
    // 腿区间 [125@+4000 → 100@+6000] 的 2s 跌幅 20%；
    // 若把区间外 +3000 之前的低位 70 也算进来，125→70 会放大成 44%。
    let p = pts(&[
        (0.0, 70.0),
        (1000.0, 100.0),
        (2000.0, 104.0),
        (3000.0, 107.0),
        (3100.0, 106.0),
        (4000.0, 125.0),
        (5000.0, 118.0),
        (6000.0, 100.0),
        (7000.0, 106.0),
        (8000.0, 112.0),
    ]);
    let sw = detect_swings_on_pairs(&p, TREND_SWING_PCT);
    assert_eq!(sw.last_dir, Some(1));
    assert_eq!(nearest(&p), Some(20.0));
}

/// 纯上涨、从未确认下跌腿 → null（缺证据 fail-closed）。
#[test]
fn no_confirmed_fall_leg_is_null() {
    let p = pts(&[(0.0, 100.0), (1000.0, 104.0), (2000.0, 107.0), (3000.0, 112.0)]);
    let sw = detect_swings_on_pairs(&p, TREND_SWING_PCT);
    assert_eq!(sw.last_dir, Some(0), "单边上涨未确认方向，无确认下跌腿");
    assert!(sw.points.len() < 2);
    assert_eq!(nearest(&p), None);
}

/// 当前在下跌腿（last_dir=-1）：最邻近下跌腿=当前下跌腿（与当前键同口径）。
#[test]
fn current_fall_leg_uses_current_leg() {
    let p = pts(&[
        (0.0, 100.0),
        (1000.0, 104.0),
        (2000.0, 107.0),
        (3000.0, 106.0),
        (4000.0, 125.0),
        (5000.0, 118.0),
        (6000.0, 100.0),
    ]);
    let sw = detect_swings_on_pairs(&p, TREND_SWING_PCT);
    assert_eq!(sw.last_dir, Some(-1));
    assert_eq!(nearest(&p), Some(20.0));
}

/// 未定向：整体不涨的 early-down 分支同当前下跌口径；整体上涨无下跌腿 = null。
#[test]
fn undirected_early_down_and_pure_rise() {
    let down = pts(&[(0.0, 100.0), (1000.0, 90.0), (2000.0, 80.0)]);
    let sw_d = detect_swings_on_pairs(&down, TREND_SWING_PCT);
    assert_eq!(sw_d.last_dir, Some(0));
    assert_eq!(nearest(&down), Some(20.0));

    let up = pts(&[(0.0, 100.0), (1000.0, 110.0), (2000.0, 120.0)]);
    let sw_u = detect_swings_on_pairs(&up, TREND_SWING_PCT);
    assert_eq!(sw_u.last_dir, Some(0));
    assert_eq!(nearest(&up), None);
}

fn make_fa() -> FactorAggregator {
    FactorAggregator::new_simple(
        FaConfig::default(),
        Arc::new(Mutex::new(SharedFaState::default())),
    )
}

fn register(fa: &mut FactorAggregator, token: &str) {
    fa.register_token(
        token,
        &TokenInfo {
            created_at_ms: Some(T0),
            total_supply: Some(1e9),
            platform: Some("fourmeme".to_string()),
            ..Default::default()
        },
        T0,
    );
}

fn push_tick(fa: &mut FactorAggregator, token: &str, price: f64, ts: f64, blk: i64) {
    let tick = FaTick {
        token_address: token.to_string(),
        trade_type: Some(JsValue::Str("buy".to_string())),
        trader_address: Some("w".to_string()),
        sender_address: Some("w".to_string()),
        price_bnb: price * 1e-8,
        price_usd: Some(price * 1e-8 * 745.0),
        bnb_amount: 0.1,
        token_amount: 1e5,
        block_number: Some(blk),
        timestamp: Some(ts),
        tx_hash: Some(format!("0x{ts}")),
        log_index: Some(1),
        ..Default::default()
    };
    fa.process_tick(&tick, ProcessOptions::js_default())
        .expect("tick result")
        .expect("tick ok");
}

#[test]
fn snapshot_injects_nearest_fall_leg_key() {
    let mut fa = make_fa();
    register(&mut fa, "0xn");
    let seq = [
        (100.0, 1000.0),
        (104.0, 2000.0),
        (107.0, 3000.0),
        (106.0, 4000.0),
        (125.0, 5000.0),
        (118.0, 6000.0),
        (100.0, 7000.0),
        (106.0, 8000.0),
        (112.0, 9000.0),
    ];
    for (i, (price, ts)) in seq.iter().enumerate() {
        push_tick(&mut fa, "0xn", *price, T0 + *ts, (i + 1) as i64);
    }
    let snap = fa.rsi_factors("0xn").expect("snapshot");
    assert_eq!(snap.nearest_fall_leg_max_drop3s_pct, Some(20.0));
    let pairs = snap.pairs();
    assert!(pairs
        .iter()
        .any(|(k, v)| *k == "nearestFallLegMaxDrop3sPct" && *v == Some(20.0)));
    assert!(richer_core::rsi::SYNTHETIC_RSI_FACTOR_KEYS.contains(&"nearestFallLegMaxDrop3sPct"));
    // 与 token state 直接计算一致
    let state = fa.get_token_state("0xn").expect("state");
    assert_eq!(
        nearest_fall_leg_max_drop3s_pct_from_state(state),
        Some(20.0)
    );
}

#[test]
fn snapshot_null_when_no_fall_leg() {
    let mut fa = make_fa();
    register(&mut fa, "0xu");
    for (i, (price, ts)) in [(100.0, 1000.0), (104.0, 2000.0), (107.0, 3000.0), (112.0, 4000.0)]
        .iter()
        .enumerate()
    {
        push_tick(&mut fa, "0xu", *price, T0 + *ts, (i + 1) as i64);
    }
    let snap = fa.rsi_factors("0xu").expect("snapshot");
    assert_eq!(snap.nearest_fall_leg_max_drop3s_pct, None);
    let pairs = snap.pairs();
    assert!(pairs
        .iter()
        .any(|(k, v)| *k == "nearestFallLegMaxDrop3sPct" && v.is_none()));
}
