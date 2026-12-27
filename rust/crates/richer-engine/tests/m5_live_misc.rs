//! M5 QA non-blocking fixes: N1 EnginePullTicks multi-collector, N2 both-platform
//! per-collector callbacks, N3 one-online-one-stalled WSS guard.

mod m5_orchestration_support;

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use m5_orchestration_support::*;
use richer_collector::sinks::Callbacks;
use richer_engine::engine::fourmeme::{both_platform_callbacks, PlatformCallbacks};
use serde_json::json;

#[test]
fn n2_both_platform_callbacks_tag_events_per_collector_and_keep_quote_set() {
    let w = World::new(WorldOpts {
        with_writer: true,
        ..WorldOpts::default()
    });
    let engine = w.engine;
    let rc = Rc::new(std::cell::RefCell::new(engine));
    let mut cbs = both_platform_callbacks(rc.clone());
    assert_eq!(cbs.len(), 2);
    let (fm_platform, mut fm) = cbs.remove(0);
    let (fl_platform, mut fl) = cbs.remove(0);
    assert_eq!(fm_platform, "fourmeme");
    assert_eq!(fl_platform, "flap");
    assert!(!fm.has_on_quote_set());
    assert!(fl.has_on_quote_set());
    assert!(fm.has_on_backfill_token_create());
    assert!(fl.has_on_backfill_token_create());

    let info_a = json!({
        "token": "0xnewa", "symbol": "NEWA", "name": "New A", "creator": "0xcreator",
        "blockTimeMs": 1_700_000_000_000i64, "txHash": "0xcta", "totalSupply": 1e9
    });
    let info_b = json!({
        "token": "0xnewb", "symbol": "NEWB", "name": "New B", "creator": "0xcreator",
        "blockTimeMs": 1_700_000_000_500i64, "txHash": "0xctb", "totalSupply": 1e9
    });
    let info_c = json!({
        "token": "0xnewc", "symbol": "NEWC", "name": "New C", "creator": "0xcreator",
        "blockTimeMs": 1_700_000_001_000i64, "txHash": "0xctc"
    });
    fm.on_token_create(&info_a);
    fl.on_token_create(&info_b);
    fl.on_quote_set(&info_a);
    fl.on_backfill_token_create(&info_c);

    let events = w.event_writer_events.borrow().clone();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0], ("token_create".to_string(), "fourmeme".to_string(), info_a.clone()));
    assert_eq!(events[1], ("token_create".to_string(), "flap".to_string(), info_b.clone()));
    assert_eq!(events[2], ("token_quote_set".to_string(), "flap".to_string(), info_a.clone()));
    assert_eq!(events[3], ("token_create".to_string(), "flap".to_string(), info_c.clone()));

    let saved = w.tokens.0.borrow().saved.clone();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0]["token_address"], "0xnewa");
    assert_eq!(saved[0]["platform"], "fourmeme");
    assert_eq!(saved[1]["token_address"], "0xnewb");
    assert_eq!(saved[1]["platform"], "flap");
}

// ───────────────────────────── N3: one online one stalled WSS guard ─────────────────────────────

#[test]
fn n3_wss_guard_multi_collector_one_online_one_stalled() {
    let mut w = World::new(WorldOpts {
        with_collector: true,
        ..WorldOpts::default()
    });
    let t0 = w.clock.now();
    let stalled_last = Rc::new(Cell::new(Some(t0)));
    let stalled_start = Rc::new(Cell::new(Some(t0)));
    let stalled_reconnect = Rc::new(Cell::new(0u32));
    let stalled_starts = Rc::new(Cell::new(0u32));
    let stalled_pulled = Rc::new(std::cell::RefCell::new(HashMap::new()));
    w.engine.collectors_rc.borrow_mut().push(Box::new(FakeCollector {
        label: "flap".into(),
        stops: w.stops.clone(),
        bnb_usd: 600.0,
        last_msg: stalled_last.clone(),
        start_time: stalled_start.clone(),
        pulled: stalled_pulled,
        reconnect_calls: stalled_reconnect.clone(),
        fail_stop: false,
        start_calls: stalled_starts.clone(),
    }));
    let pack = pure_pack(
        json!([{"condition": "tokenAgeSec >= 3"}]),
        json!([default_sell_leg()]),
    );
    w.init(pack, json!({"tradeAmount": 0.1})).unwrap();
    w.engine.start().unwrap();
    // online collector (fourmeme) has received messages; stalled (flap) silent.
    w.collector_last_msg.set(Some(t0));
    w.collector_start_time.set(Some(t0));
    // t0: both fresh → nothing
    w.engine.check_wss_down_guard();
    assert_eq!(w.collector_reconnect.get(), 0);
    assert_eq!(stalled_reconnect.get(), 0);
    assert!(!w.engine.wss_down_flagged);

    // t0+100s: stalled silent 100s < 300s self-heal; no flag
    w.clock.set(t0 + 100_000.0);
    w.collector_last_msg.set(Some(t0 + 100_000.0));
    w.engine.check_wss_down_guard();
    assert_eq!(w.collector_reconnect.get(), 0);
    assert_eq!(stalled_reconnect.get(), 0);
    assert!(!w.engine.wss_down_flagged);

    // t0+350s: stalled 350s ≥ 300s → only stalled forceReconnect; online 0; not down yet
    w.clock.set(t0 + 350_000.0);
    w.collector_last_msg.set(Some(t0 + 350_000.0));
    w.engine.check_wss_down_guard();
    assert_eq!(w.collector_reconnect.get(), 0);
    assert_eq!(stalled_reconnect.get(), 1);
    assert!(!w.engine.wss_down_flagged);

    // t0+950s: stalled 950s ≥ 900s threshold → worst wins (JS worstSilentMs = max)
    w.clock.set(t0 + 950_000.0);
    w.collector_last_msg.set(Some(t0 + 950_000.0));
    w.engine.check_wss_down_guard();
    assert_eq!(stalled_reconnect.get(), 2);
    assert_eq!(w.collector_reconnect.get(), 0);
    assert!(w.engine.wss_down_flagged);
    assert!(w.logger.contains("WSS 断流（无消息心跳）超过阈值"));
    assert_eq!(
        w.exps.0.borrow().status_updates.last().unwrap().1["status"],
        "wss_down"
    );

    // recovery: stalled resumes (last fresh) and online continues → flagged clears
    stalled_last.set(Some(t0 + 950_000.0));
    w.engine.check_wss_down_guard();
    assert!(!w.engine.wss_down_flagged);
    assert!(w.logger.contains("WSS 已恢复收数，实验状态回写 running"));
    assert_eq!(
        w.exps.0.borrow().status_updates.last().unwrap().1["status"],
        "running"
    );
}

#[allow(dead_code)]
fn _anchor_callbacks(_c: PlatformCallbacks) {}
