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
    ref_snap.post_peak_buy_share_pct = snap.post_peak_buy_share_pct;
    ref_snap.post_peak_buy_intensity_pct = snap.post_peak_buy_intensity_pct;
    ref_snap.recent_down_leg_drop_pct = snap.recent_down_leg_drop_pct;
    ref_snap.recent_down_leg_sec = snap.recent_down_leg_sec;
    ref_snap.recent_down_leg_speed_pct_per_sec = snap.recent_down_leg_speed_pct_per_sec;
    ref_snap.sec_since_recent_down_leg_trough = snap.sec_since_recent_down_leg_trough;
    ref_snap.pure_sell_bundle_block_count_30s = snap.pure_sell_bundle_block_count_30s;
    ref_snap.sec_since_pure_sell_bundle_block = snap.sec_since_pure_sell_bundle_block;
    ref_snap.down_leg_small_sell_bundle_block_count =
        snap.down_leg_small_sell_bundle_block_count;
    ref_snap.max5s_drop_pct = snap.max5s_drop_pct;
    assert_eq!(snap.token_age_at_highest_price_sec, Some(0.45));
    assert_eq!(snap, ref_snap);
}

/// 块级「纯卖小额捆绑砸盘块」合成因子：块 A（10 钱包各卖 0.1 BNB、买入 0）合格；
/// 块 B（同款但块内买入 0.5 BNB 混入）不合格；30s 窗外/从未出现 → 计数 0 / 谷龄语义；
/// 保留窗内最近合格块给 secSincePureSellBundleBlock。
#[test]
fn pure_sell_bundle_block_factors_from_state() {
    let mut fa = make_fa();
    let opts = ProcessOptions {
        emit_factors: false,
        defer_wallet: false,
    };
    let t0 = 1_700_000_000_000.0;
    fn sell_tick(
        fa: &mut FactorAggregator,
        bn: i64,
        li: i64,
        ts: f64,
        w: &str,
        bnb: f64,
        price: f64,
        opts: ProcessOptions,
    ) {
        let mut t = tick(bn, li, ts, price, bnb, "sell");
        t.trader_address = Some(w.to_string());
        t.sender_address = Some(w.to_string());
        fa.process_tick(&t, opts).unwrap();
    }
    // 块 100：10 钱包各卖 0.1 BNB（价 10），无买入 → 合格（合计 1.0，中位 0.1）
    for i in 0..10 {
        sell_tick(&mut fa, 100, i + 1, t0 + 100.0 + i as f64, &format!("0xw{i}"), 0.1, 10.0, opts);
    }
    // 块 101：同款 10 钱包各卖 0.1，但混入一笔 0.5 BNB 买入 → 不合格（buy>0.05）
    let mut b = tick(101, 1, t0 + 1000.0, 9.0, 0.5, "buy");
    b.trader_address = Some("0xbuyer".to_string());
    b.sender_address = Some("0xbuyer".to_string());
    fa.process_tick(&b, opts).unwrap();
    for i in 0..10 {
        sell_tick(&mut fa, 101, i + 2, t0 + 1100.0 + i as f64, &format!("0xw{i}"), 0.1, 9.0, opts);
    }
    // 块 102：一笔普通买入作为 now（ts = t0+5000）
    let now_tick = tick(102, 1, t0 + 5000.0, 9.0, 0.01, "buy");
    fa.process_tick(&now_tick, opts).unwrap();
    let snap = fa.rsi_factors("0xtoken").expect("snapshot");
    // 块 100 首刻 t0+100，now = t0+5000 → age 4.9s ≤ 30s → count=1，secSince=4.9
    assert_eq!(snap.pure_sell_bundle_block_count_30s, Some(1.0));
    assert_eq!(snap.sec_since_pure_sell_bundle_block, Some(4.9));
    // 30s 之后（now = t0+40000）：计数归 0，但 secSince 仍记录（保留窗内 39.9s）
    let later = tick(103, 1, t0 + 40000.0, 9.0, 0.01, "buy");
    fa.process_tick(&later, opts).unwrap();
    let snap_late = fa.rsi_factors("0xtoken").expect("snapshot");
    assert_eq!(snap_late.pure_sell_bundle_block_count_30s, Some(0.0));
    assert_eq!(snap_late.sec_since_pure_sell_bundle_block, Some(39.9));
    // 合成因子注入通道：key 在 SYNTHETIC_RSI_FACTOR_KEYS + snapshot.pairs()
    for k in ["pureSellBundleBlockCount30s", "secSincePureSellBundleBlock"] {
        assert!(richer_core::rsi::SYNTHETIC_RSI_FACTOR_KEYS.contains(&k), "missing key {k}");
        assert!(snap_late.pairs().iter().any(|(pk, _)| *pk == k), "pairs missing {k}");
    }
}

#[test]
fn recent_down_leg_from_state_ignores_rebound() {
    let mut fa = make_fa();
    let opts = ProcessOptions {
        emit_factors: false,
        defer_wallet: false,
    };
    let t0 = 1_700_000_000_000.0;
    // 100@0s → 80@1s → 60@2s（峰 100→谷 60：−40%/2s = −20%/s）→ 反弹 66@2.5s
    // （+10%，小反弹不计入：跌幅/耗时/谷龄都不变）→ 末笔 now=3s
    fa.process_tick(&tick(100, 1, t0, 100.0, 0.1, "buy"), opts).unwrap();
    fa.process_tick(&tick(101, 1, t0 + 1000.0, 80.0, 0.1, "sell"), opts).unwrap();
    fa.process_tick(&tick(102, 1, t0 + 2000.0, 60.0, 0.1, "sell"), opts).unwrap();
    fa.process_tick(&tick(103, 1, t0 + 2500.0, 66.0, 0.1, "buy"), opts).unwrap();
    // 小反弹后的快照：腿仍是 100→60（−40%/2s），谷龄 = (2500-2000)/1000 = 0.5s
    let snap_reb = fa.rsi_factors("0xtoken").expect("snapshot");
    assert_eq!(snap_reb.recent_down_leg_drop_pct, Some(-40.0));
    assert_eq!(snap_reb.recent_down_leg_sec, Some(2.0));
    assert_eq!(snap_reb.recent_down_leg_speed_pct_per_sec, Some(-20.0));
    assert_eq!(snap_reb.sec_since_recent_down_leg_trough, Some(0.5));
    // now=3s 仍保持同一条腿（谷龄变 1.0s），小反弹不清零
    fa.process_tick(&tick(104, 1, t0 + 3000.0, 67.0, 0.1, "buy"), opts).unwrap();
    let snap2 = fa.rsi_factors("0xtoken").expect("snapshot");
    assert_eq!(snap2.recent_down_leg_drop_pct, Some(-40.0));
    assert_eq!(snap2.recent_down_leg_speed_pct_per_sec, Some(-20.0));
    assert_eq!(snap2.sec_since_recent_down_leg_trough, Some(1.0));
    // 合成因子注入通道：key 在 SYNTHETIC_RSI_FACTOR_KEYS + snapshot.pairs()
    for k in [
        "recentDownLegDropPct",
        "recentDownLegSec",
        "recentDownLegSpeedPctPerSec",
        "secSinceRecentDownLegTrough",
    ] {
        assert!(richer_core::rsi::SYNTHETIC_RSI_FACTOR_KEYS.contains(&k), "missing key {k}");
        assert!(snap2.pairs().iter().any(|(pk, _)| *pk == k), "pairs missing {k}");
    }
}

#[test]
fn post_peak_buy_share_and_intensity_from_state() {
    let mut fa = make_fa();
    let opts = ProcessOptions {
        emit_factors: false,
        defer_wallet: false,
    };
    let t0 = 1_700_000_000_000.0;
    // 首笔（sec0，量 0.01）→ 新高峰（sec1，量 1.0，重置 postPeak 累计）
    fa.process_tick(&tick(100, 1, t0, 10.0, 0.01, "buy"), opts).unwrap();
    fa.process_tick(&tick(101, 1, t0 + 1000.0, 12.0, 1.0, "buy"), opts).unwrap();
    // 峰后：sec2 买 0.2；sec3 卖 0.3；sec4 卖 0.1；sec5 买 0.4
    fa.process_tick(&tick(102, 1, t0 + 2000.0, 11.0, 0.2, "buy"), opts).unwrap();
    fa.process_tick(&tick(103, 1, t0 + 3000.0, 11.0, 0.3, "sell"), opts).unwrap();
    fa.process_tick(&tick(104, 1, t0 + 4000.0, 11.0, 0.1, "sell"), opts).unwrap();
    fa.process_tick(&tick(105, 1, t0 + 5000.0, 11.0, 0.4, "buy"), opts).unwrap();
    let snap = fa.rsi_factors("0xtoken").expect("snapshot");
    // 峰后买入 0.2+0.4=0.6 / 峰后总成交 1.0 → 60.00%
    assert_eq!(snap.post_peak_buy_share_pct, Some(60.0));
    // 峰值秒=sec1(1.0)；峰后有买入秒 sec2=0.2、sec5=0.4 → 中位 0.3 / 1.0 → 30.00%
    assert_eq!(snap.post_peak_buy_intensity_pct, Some(30.0));
    // 再创新高 → 峰后累计重置（无后续成交 → 两项 None）
    fa.process_tick(&tick(106, 1, t0 + 6000.0, 13.0, 0.05, "buy"), opts).unwrap();
    let snap2 = fa.rsi_factors("0xtoken").expect("snapshot");
    assert_eq!(snap2.post_peak_buy_share_pct, None);
    // 峰值秒仍为 sec1(1.0)；峰后有买入的秒 sec2=0.2、sec5=0.4、sec6=0.05 →
    // 中位 0.2 / 1.0 × 100 = 20.00%（sec6 买入在 Step18 已进 _sec_buy_vol）
    assert_eq!(snap2.post_peak_buy_intensity_pct, Some(20.0));
    // 纯函数边界：无峰后买入秒 / 无峰值 / 非数组 None
    use richer_fa::post_peak;
    assert_eq!(
        post_peak::post_peak_buy_intensity_pct_of(Some(&[Some(0.0), None]), Some(&[None, None])),
        None
    );
    assert_eq!(
        post_peak::post_peak_buy_intensity_pct_of(Some(&[Some(1.0), Some(0.2), Some(0.4)]), Some(&[Some(0.0), Some(0.2), Some(0.4)])),
        Some(30.0)
    );
    // 偶数量中位数：(0.2+0.4)/2 = 0.3? 3 个值中位 0.3; 测试偶数 4 值 → (0.2+0.4)/2 / peak
    assert_eq!(
        post_peak::post_peak_buy_intensity_pct_of(
            Some(&[Some(2.0), Some(0.1), Some(0.2), Some(0.3), Some(0.4)]),
            Some(&[Some(0.0), Some(0.1), Some(0.3), Some(0.2), Some(0.4)])
        ),
        Some(12.5)
    );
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

/// 下跌腿内「≥4 钱包小额捆绑卖出块」计数（P49 C 口径）：同一段下跌腿中构造 3 个
/// 合格块（≥4 卖方钱包、逐钱包卖额中位 ≤0.2、最大 ≤0.25、块卖 ≥0.3、块买 ≤0.25）
/// → count=3；再加 1 个不合格块（混入大买 / 块买卖额不足 / 单钱包超 0.25）不计；
/// 块首刻在下跌腿外的合格块不计。
#[test]
fn down_leg_small_sell_bundle_block_count_from_state() {
    let mut fa = make_fa();
    let opts = ProcessOptions {
        emit_factors: false,
        defer_wallet: false,
    };
    let t0 = 1_700_000_000_000.0;
    fn sell_tick(
        fa: &mut FactorAggregator,
        bn: i64,
        li: i64,
        ts: f64,
        w: &str,
        bnb: f64,
        price: f64,
        opts: ProcessOptions,
    ) {
        let mut t = tick(bn, li, ts, price, bnb, "sell");
        t.trader_address = Some(w.to_string());
        t.sender_address = Some(w.to_string());
        fa.process_tick(&t, opts).unwrap();
    }
    // 峰 @0s 价 10；下跌腿 10→5（谷 @6s 价 5，−50%/6s）；谷后 now 仍 5。
    fa.process_tick(&tick(100, 1, t0, 10.0, 0.01, "buy"), opts).unwrap();
    // 块 101（峰后 1s）：4 钱包各 0.08–0.11（合计 0.38，中位 0.095，最大 0.11），无买 → 合格
    for (i, v) in [0.08f64, 0.09, 0.10, 0.11].iter().enumerate() {
        sell_tick(&mut fa, 101, i as i64 + 1, t0 + 1000.0 + i as f64, &format!("0xa{i}"), *v, 9.0, opts);
    }
    // 块 102（+2s）：5 钱包各 0.1 + 块买 0.2 → 合格（块买 ≤0.25）
    let mut b2 = tick(102, 1, t0 + 2000.0, 8.5, 0.2, "buy");
    b2.trader_address = Some("0xbuyer2".to_string());
    b2.sender_address = Some("0xbuyer2".to_string());
    fa.process_tick(&b2, opts).unwrap();
    for i in 0..5 {
        sell_tick(&mut fa, 102, i as i64 + 2, t0 + 2100.0 + i as f64, &format!("0xb{i}"), 0.10, 8.5, opts);
    }
    // 块 103（+3s）：4 钱包卖 [0.05,0.05,0.05,0.05]=0.20 <0.30 → 不合格（块卖不足）
    for i in 0..4 {
        sell_tick(&mut fa, 103, i as i64 + 1, t0 + 3000.0 + i as f64, &format!("0xc{i}"), 0.05, 8.0, opts);
    }
    // 块 104（+4s）：4 钱包中 1 个卖 0.30（max>0.25）→ 不合格
    for (i, v) in [0.05f64, 0.05, 0.05, 0.30].iter().enumerate() {
        sell_tick(&mut fa, 104, i as i64 + 1, t0 + 4000.0 + i as f64, &format!("0xd{i}"), *v, 7.0, opts);
    }
    // 块 105（+4.5s）：4 钱包各 0.1 + 块买 0.40 >0.25 → 不合格
    let mut b5 = tick(105, 1, t0 + 4500.0, 6.0, 0.40, "buy");
    b5.trader_address = Some("0xbuyer5".to_string());
    b5.sender_address = Some("0xbuyer5".to_string());
    fa.process_tick(&b5, opts).unwrap();
    for i in 0..4 {
        sell_tick(&mut fa, 105, i as i64 + 2, t0 + 4550.0 + i as f64, &format!("0xe{i}"), 0.10, 6.0, opts);
    }
    // 块 106（+5s）：6 钱包各 0.1 → 合格（合计 0.6，中位 0.1，最大 0.1）
    for i in 0..6 {
        sell_tick(&mut fa, 106, i as i64 + 1, t0 + 5000.0 + i as f64, &format!("0xf{i}"), 0.10, 5.5, opts);
    }
    // 谷 @6s（价 5）作为当前 now；块 107 在谷后（+6.5s）合格但不应计入下跌腿
    fa.process_tick(&tick(107, 1, t0 + 6000.0, 5.0, 0.01, "sell"), opts).unwrap();
    for i in 0..4 {
        sell_tick(&mut fa, 108, i as i64 + 1, t0 + 6500.0 + i as f64, &format!("0xg{i}"), 0.10, 5.0, opts);
    }
    fa.process_tick(&tick(109, 1, t0 + 7000.0, 5.0, 0.01, "buy"), opts).unwrap();
    let snap = fa.rsi_factors("0xtoken").expect("snapshot");
    assert_eq!(snap.recent_down_leg_drop_pct, Some(-50.0));
    // 不合格块 103/104/105 被过滤；块 101/102/106 合格 = 3；块 108 在谷后不计
    assert_eq!(snap.down_leg_small_sell_bundle_block_count, Some(3.0));
    // 合成因子注入通道：key 在 SYNTHETIC_RSI_FACTOR_KEYS + snapshot.pairs()
    for k in ["downLegSmallSellBundleBlockCount"] {
        assert!(richer_core::rsi::SYNTHETIC_RSI_FACTOR_KEYS.contains(&k), "missing key {k}");
        assert!(snap.pairs().iter().any(|(pk, _)| *pk == k), "pairs missing {k}");
    }
}


#[test]
fn entry_position_context_latches_once_and_injects_as_rsi_synthetic_keys() {
    let mut fa = make_fa();
    let opts = ProcessOptions {
        emit_factors: false,
        defer_wallet: false,
    };
    let t = tick(100, 1, 1000.0, 10.0, 0.01, "buy");
    fa.process_tick(&t, opts).unwrap();
    // 首次买入锁存
    fa.mark_entry_position_context("0xtoken", Some(29.6), Some(-60.26));
    let snap = fa.rsi_factors("0xtoken").expect("snapshot");
    assert_eq!(snap.entry_rsi_life, Some(29.6));
    assert_eq!(snap.entry_drawdown_from_highest, Some(-60.26));
    // 写一次：后续加仓/重复调用不覆盖首个锚
    fa.mark_entry_position_context("0xtoken", Some(55.0), Some(-5.0));
    let snap2 = fa.rsi_factors("0xtoken").expect("snapshot");
    assert_eq!(snap2.entry_rsi_life, Some(29.6));
    assert_eq!(snap2.entry_drawdown_from_highest, Some(-60.26));
    // 合成因子注入通道：key 在 SYNTHETIC_RSI_FACTOR_KEYS + snapshot.pairs()
    for k in ["entryRsiLife", "entryDrawdownFromHighest"] {
        assert!(
            richer_core::rsi::SYNTHETIC_RSI_FACTOR_KEYS.contains(&k),
            "missing key {k}"
        );
        assert!(
            snap2.pairs().iter().any(|(pk, _)| *pk == k),
            "pairs missing {k}"
        );
    }
    // 前提离场回滚时同步清空（下次买入重新锁存）
    assert!(fa.revert_entry_anchors("0xtoken"));
    let snap3 = fa.rsi_factors("0xtoken").expect("snapshot");
    assert_eq!(snap3.entry_rsi_life, None);
    assert_eq!(snap3.entry_drawdown_from_highest, None);
    fa.mark_entry_position_context("0xtoken", Some(31.0), Some(-42.0));
    let snap4 = fa.rsi_factors("0xtoken").expect("snapshot");
    assert_eq!(snap4.entry_rsi_life, Some(31.0));
    assert_eq!(snap4.entry_drawdown_from_highest, Some(-42.0));
}

/// max5sDropPct 合成因子：与 FA `max10sDropPct` 同算法、窗口 5s；无可靠价 → None。
#[test]
fn max5s_drop_pct_from_state_uses_5s_window() {
    let mut fa = make_fa();
    let opts = ProcessOptions {
        emit_factors: false,
        defer_wallet: false,
    };
    let t0 = 1_700_000_000_000.0;
    assert!(fa.rsi_factors("0xtoken").is_none(), "无 token 状态 → None");
    // 100@0s → 80@6s：5s 窗回看不到 100（6s > 5s）→ 5s 跌幅 0（10s 跌幅 20%）
    fa.process_tick(&tick(100, 1, t0, 100.0, 0.1, "buy"), opts).unwrap();
    fa.process_tick(&tick(101, 1, t0 + 6000.0, 80.0, 0.1, "sell"), opts).unwrap();
    let s1 = fa.rsi_factors("0xtoken").expect("snapshot");
    assert_eq!(s1.max5s_drop_pct, Some(0.0));
    // 60@7s：5s 窗内 hi=80 → 25%（10s 窗 hi=100 → 40%）
    fa.process_tick(&tick(102, 1, t0 + 7000.0, 60.0, 0.1, "sell"), opts).unwrap();
    let s2 = fa.rsi_factors("0xtoken").expect("snapshot");
    assert_eq!(s2.max5s_drop_pct, Some(25.0));
    // 单调不减：价格回升后保留历史最大 25%
    fa.process_tick(&tick(103, 1, t0 + 8000.0, 70.0, 0.1, "buy"), opts).unwrap();
    let s3 = fa.rsi_factors("0xtoken").expect("snapshot");
    assert_eq!(s3.max5s_drop_pct, Some(25.0));
    // 合成因子注入通道：key 在 SYNTHETIC_RSI_FACTOR_KEYS + snapshot.pairs()
    assert!(richer_core::rsi::SYNTHETIC_RSI_FACTOR_KEYS.contains(&"max5sDropPct"));
    assert!(s3.pairs().iter().any(|(pk, _)| *pk == "max5sDropPct"));
}
