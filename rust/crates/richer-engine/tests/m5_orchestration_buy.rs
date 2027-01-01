//! M5 buy path orchestration: enforced factor gates, T110, trigger
//! consumption/exhaustion, success side effects.

mod m5_orchestration_support;

use m5_orchestration_support::*;
use richer_engine::r#abstract::buy_path::ResumeOpts;
use richer_engine::r#abstract::lifecycle::EngineMode;
use serde_json::{json, Value};

fn buy_leg(condition: &str, priority: i64, sg: Value) -> Value {
    json!({
        "priority": priority,
        "cards": 4,
        "condition": condition,
        "signalGate": sg
    })
}

fn default_sg() -> Value {
    json!({"maxTriggers": 2, "triggerCooldownSec": 0.5})
}

fn gate_pack(buy_legs: Value) -> Value {
    unified_pack(buy_legs, json!([default_sell_leg()]))
}

fn buy_factors(token_age: f64, price: f64) -> Value {
    json!({
        "tokenAgeSec": token_age,
        "currentPrice": price,
        "currentPriceBnb": price / 600.0,
        "tradeCount": 7.0
    })
}

fn started_gate_world(buy_legs: Value, extra_config: Value) -> World {
    let mut config = json!({
        "tradeAmount": 0.1,
        "positionManagement": {"perCardBNB": 0.025},
        "fourmemeWs": {"buySignalCooldownMs": 3000, "buySignalMaxPerToken": 2}
    });
    if let (Some(a), Some(b)) = (config.as_object_mut(), extra_config.as_object()) {
        for (k, v) in b {
            a.insert(k.clone(), v.clone());
        }
    }
    let mut w = World::virtual_default();
    w.init(gate_pack(buy_legs), config).unwrap();
    w.engine.start().unwrap();
    w
}

#[test]
fn buy_success_executes_and_writes_signal_metadata() {
    let mut w = started_gate_world(
        json!([buy_leg("tokenAgeSec >= 3", 1, default_sg())]),
        json!({}),
    );
    w.seed_token("0xaaa", "AAA", "monitoring", None, None);
    let factors = jsv(buy_factors(10.0, 2.0));
    let out = w
        .engine
        .evaluate_buy_path("0xaaa", &factors, None, ResumeOpts::new());
    assert!(out.success, "{out:?}");
    // token bought + PM position 0.1/2 = 0.05 tokens, 4 cards
    let tok = w.engine.get_token("0xaaa").unwrap();
    assert_eq!(tok.status, "bought");
    assert_eq!(tok.buy_price, Some(2.0));
    let pos = w.engine.get_holding("0xaaa").unwrap();
    assert!((pos.amount.to_number() - 0.05).abs() < 1e-12);
    assert_eq!(w.engine.token_cards.get("0xaaa"), Some(&4));
    // FA side effects
    {
        let fa = w.fa.borrow();
        assert_eq!(fa.buy_fire, vec![("0xaaa".to_string(), 2.0 / 600.0)]);
        let bs = fa.buy_states.get("0xaaa").unwrap();
        assert_eq!(bs.buy_price_bnb, Some(2.0 / 600.0));
        assert_eq!(bs.buy_price_usd, Some(2.0));
        assert_eq!(bs.buy_signal_at, Some(w.clock.now()));
        assert_eq!(bs.buy_executed_price_bnb, None);
        assert_eq!(fa.bought_point_type.get("0xaaa"), Some(&None));
        assert_eq!(fa.entry_activity.get("0xaaa"), Some(&w.clock.now()));
        assert_eq!(fa.entry_weak.get("0xaaa"), Some(&false));
        assert!(fa.rebought.is_empty());
        assert!(fa.cleared_fire.contains(&"0xaaa".to_string()));
    }
    // trigger consumption + signal metadata
    assert_eq!(w.engine.sg_trigger_count("0xaaa", "buy_0_1"), 1);
    let rows = w.signals.0.borrow();
    let row = rows.rows.values().next().unwrap();
    assert_eq!(row["executed"], true);
    let meta = row["metadata"].as_object().unwrap();
    assert_eq!(meta["price"].as_f64(), Some(2.0));
    assert_eq!(meta["strategyId"], "buy_0_1");
    assert_eq!(meta["strategyName"], "买入策略 P1");
    assert_eq!(meta["signalGate"]["legId"], "buy_0_1");
    assert_eq!(meta["signalGate"]["triggerNo"].as_f64(), Some(1.0));
    assert_eq!(meta["signalGate"]["maxTriggers"].as_f64(), Some(2.0));
    assert_eq!(meta["signalGate"]["triggerCooldownSec"].as_f64(), Some(0.5));
    assert!(meta["trendFactors"].is_object());
    assert!(meta.get("enforcedGates").is_none());
    assert_eq!(row["signal_type"], "BUY");
    assert_eq!(row["action"], "buy");
    assert_eq!(row["confidence"].as_f64(), Some(80.0));
    drop(rows);
    assert_eq!(
        w.tokens.0.borrow().status_writes.last().cloned(),
        Some(("0xaaa".to_string(), "bought".to_string()))
    );
    assert!(w.logger.contains("✅ 买入成功 | AAA price=2.0000e+0 amount=0.1(4卡) 余额="));
}

#[test]
fn t110_throttle_cooldown_and_cap_block_without_signal() {
    let mut w = started_gate_world(
        json!([buy_leg("tokenAgeSec >= 3", 1, default_sg())]),
        json!({}),
    );
    w.seed_token("0xaaa", "AAA", "monitoring", None, None);
    let f = jsv(buy_factors(10.0, 2.0));
    let out1 = w.engine.evaluate_buy_path("0xaaa", &f, None, ResumeOpts::new());
    assert!(out1.success);
    if let Some(t) = w.engine.token_pool.get_token_mut("0xaaa", Some("bsc")) {
        t.status = "monitoring".into();
    }
    let signals_before = w.signals.0.borrow().rows.len();
    w.clock.advance(1000.0);
    let out2 = w.engine.evaluate_buy_path("0xaaa", &f, None, ResumeOpts::new());
    assert!(!out2.success);
    assert!(out2
        .reason
        .as_deref()
        .unwrap()
        .starts_with("买信号节流拦截: 买信号冷却中（距上次发射 1000ms < 3000ms）"));
    assert_eq!(w.engine.metrics.buy_signal_throttled, 1);
    assert_eq!(w.signals.0.borrow().rows.len(), signals_before);
    assert_eq!(w.engine.sg_trigger_count("0xaaa", "buy_0_1"), 1);

    let mut w2 = World::virtual_default();
    w2.init(
        gate_pack(json!([buy_leg("tokenAgeSec >= 3", 1, default_sg())])),
        json!({"tradeAmount": 0.1, "fourmemeWs": {"buySignalCooldownMs": 0, "buySignalMaxPerToken": 1, "buySignalCooldownTicks": 0}}),
    )
    .unwrap();
    w2.engine.start().unwrap();
    w2.seed_token("0xaaa", "AAA", "monitoring", None, None);
    let o1 = w2.engine.evaluate_buy_path("0xaaa", &f, None, ResumeOpts::new());
    assert!(o1.success);
    if let Some(t) = w2.engine.token_pool.get_token_mut("0xaaa", Some("bsc")) {
        t.status = "monitoring".into();
    }
    w2.clock.advance(500.0);
    let o2 = w2.engine.evaluate_buy_path("0xaaa", &f, None, ResumeOpts::new());
    assert!(!o2.success);
    assert_eq!(o2.reason.as_deref(), Some("买信号节流拦截: 买信号次数上限（已发 1/1）"));
}

#[test]
fn trigger_exhaustion_excludes_leg_and_next_leg_takes_over() {
    let legs = json!([
        buy_leg("tokenAgeSec >= 5", 1, json!({"maxTriggers": 1})),
        buy_leg("tokenAgeSec >= 3", 2, json!({"maxTriggers": 1}))
    ]);
    let mut w = started_gate_world(legs, json!({"fourmemeWs": {"buySignalCooldownMs": 0, "buySignalMaxPerToken": 5}}));
    w.seed_token("0xaaa", "AAA", "monitoring", None, None);
    let f = jsv(buy_factors(10.0, 2.0));
    let o1 = w.engine.evaluate_buy_path("0xaaa", &f, None, ResumeOpts::new());
    assert!(o1.success);
    assert_eq!(w.engine.sg_trigger_count("0xaaa", "buy_0_1"), 1);
    if let Some(t) = w.engine.token_pool.get_token_mut("0xaaa", Some("bsc")) {
        t.status = "monitoring".into();
    }
    let o2 = w.engine.evaluate_buy_path("0xaaa", &f, None, ResumeOpts::new());
    assert!(o2.success, "{o2:?}");
    assert_eq!(w.engine.sg_trigger_count("0xaaa", "buy_1_2"), 1);
    assert_eq!(w.engine.sg_trigger_count("0xaaa", "buy_0_1"), 1);
    let rows = w.signals.0.borrow();
    let second = rows.rows.values().nth(1).unwrap();
    assert_eq!(second["metadata"]["signalGate"]["legId"], "buy_1_2");
    assert_eq!(second["metadata"]["signalGate"]["triggerNo"], 1);
}

#[test]
fn buy_blocked_tokens_and_no_price_and_no_trigger_paths() {
    let mut w = started_gate_world(
        json!([buy_leg("tokenAgeSec >= 3", 1, default_sg())]),
        json!({}),
    );
    w.seed_token("0xaaa", "AAA", "monitoring", None, None);
    let f = jsv(buy_factors(10.0, 2.0));
    w.engine.buy_blocked_tokens.insert("0xaaa".into());
    let out = w.engine.evaluate_buy_path("0xaaa", &f, None, ResumeOpts::new());
    assert_eq!(out.reason.as_deref(), Some("买入熔断短路（连续链上买入失败已拉黑）"));
    assert_eq!(w.engine.buy_signal_throttle.size(), 0);
    w.engine.buy_blocked_tokens.clear();
    let f0 = jsv(buy_factors(10.0, 0.0));
    let out0 = w.engine.evaluate_buy_path("0xaaa", &f0, None, ResumeOpts::new());
    assert_eq!(out0.reason.as_deref(), Some("无有效价格（USD 换算未就绪）"));
    assert_eq!(w.engine.buy_signal_throttle.size(), 1);
    assert!(w.signals.0.borrow().rows.is_empty());
    assert!(w.fa.borrow().buy_fire.is_empty());
    let f_low = jsv(buy_factors(1.0, 2.0));
    let out_low = w.engine.evaluate_buy_path("0xaaa", &f_low, None, ResumeOpts::new());
    assert_eq!(out_low.reason.as_deref(), Some("无触发买入策略"));
}

fn enforced_gate_rule() -> Value {
    json!([{
        "code": "test_gate",
        "label": "测试门",
        "category": "custom",
        "condition": "tokenAgeSec >= 5",
        "valueKey": "tokenAgeSec",
        "line": "tokenAgeSec >= 5"
    }])
}

#[test]
fn enforced_gate_rejects_and_records_metadata() {
    let mut w = started_gate_world(
        json!([buy_leg("tokenAgeSec >= 3", 1, default_sg())]),
        json!({"fourmemeWs": {"buySignalCooldownMs": 0, "gateLayerEnforcedGates": enforced_gate_rule()}}),
    );
    w.seed_token("0xaaa", "AAA", "monitoring", None, None);
    let factors = jsv(buy_factors(10.0, 2.0));
    let out = w.engine.evaluate_buy_path("0xaaa", &factors, None, ResumeOpts::new());
    assert!(!out.success);
    assert_eq!(out.reason.as_deref(), Some("因子门拒买（test_gate）"));
    assert!(w.trades.0.borrow().inserted.is_empty());
    let rows = w.signals.0.borrow();
    let row = rows.rows.values().next().unwrap();
    assert_eq!(row["executed"], false);
    let eg = &row["metadata"]["enforcedGates"];
    assert_eq!(eg["version"], "EG1");
    assert_eq!(eg["pass"], false);
    assert_eq!(eg["reason"], "test_gate");
    let g = &eg["rows"][0];
    assert_eq!(g["code"], "test_gate");
    assert_eq!(g["hit"], true);
    assert_eq!(g["blocked"], true);
    assert_eq!(eg["summary"]["total"], 1.0);
    assert_eq!(eg["summary"]["hit"], 1.0);
    assert_eq!(eg["summary"]["blocked"], 1.0);
}

#[test]
fn enforced_gate_pass_allows_buy_and_records_metadata() {
    let mut w = started_gate_world(
        json!([buy_leg("tokenAgeSec >= 3", 1, default_sg())]),
        json!({"fourmemeWs": {"buySignalCooldownMs": 0, "gateLayerEnforcedGates": enforced_gate_rule()}}),
    );
    w.seed_token("0xaaa", "AAA", "monitoring", None, None);
    let factors = jsv(buy_factors(4.0, 2.0));
    let out = w.engine.evaluate_buy_path("0xaaa", &factors, None, ResumeOpts::new());
    assert!(out.success, "{out:?}");
    let rows = w.signals.0.borrow();
    let row = rows.rows.values().next().unwrap();
    let eg = &row["metadata"]["enforcedGates"];
    assert_eq!(eg["pass"], true);
    assert_eq!(eg["reason"], Value::Null);
    assert_eq!(eg["rows"][0]["hit"], false);
    assert_eq!(eg["rows"][0]["blocked"], false);
    assert_eq!(eg["summary"]["blocked"], 0.0);
}

#[test]
fn manual_buy_lock_blocks_signal_and_logs() {
    let mut w = started_gate_world(
        json!([buy_leg("tokenAgeSec >= 3", 1, default_sg())]),
        json!({}),
    );
    w.seed_token("0xaaa", "AAA", "monitoring", None, None);
    w.engine.manual_buy_locks.insert("0xaaa".into());
    let f = jsv(buy_factors(10.0, 2.0));
    let out = w.engine.evaluate_buy_path("0xaaa", &f, None, ResumeOpts::new());
    assert_eq!(out.reason.as_deref(), Some("手动买入锁定中（禁止买入）"));
    let rows = w.signals.0.borrow();
    let row = rows.rows.values().next().unwrap();
    assert_eq!(row["executed"], false);
    assert_eq!(row["metadata"]["execution_status"], "failed");
    assert_eq!(
        row["metadata"]["execution_reason"],
        "手动买入锁定中（禁止买入）"
    );
    assert!(w.logger.contains("🚫 禁止买入拦截（检查窗内上锁，执行前收口）"));
    assert!(w.trades.0.borrow().inserted.is_empty());
}

#[test]
fn buy_success_graduation_race_emits_graduation_sell() {
    let mut w = started_gate_world(
        json!([buy_leg("tokenAgeSec >= 3", 1, default_sg())]),
        json!({}),
    );
    w.seed_token("0xaaa", "AAA", "monitoring", None, None);
    let snap = richer_engine::r#abstract::lifecycle::FaTokenSnapshot {
        last_tick_at: Some(w.clock.now()),
        last_substantial_tick_at: Some(w.clock.now()),
        graduated: true,
        last_funds_bnb: 15.0,
        current_price_bnb: 0.0033,
        platform: Some("fourmeme".into()),
        symbol: Some("AAA".into()),
        total_supply: 1e9,
        creator_address: Some("0xcreator".into()),
        quote_token: None,
        tick_count: 1,
    };
    w.fa.snapshot("0xaaa", snap);
    w.fa.factors(
        "0xaaa",
        &[
            ("profitPercent", FactorValueLike::Num(30.0)),
            ("currentPrice", FactorValueLike::Num(2.6)),
            ("graduationProgress", FactorValueLike::Num(1.0)),
        ],
    );
    let factors = jsv(buy_factors(10.0, 2.0));
    let out = w.engine.evaluate_buy_path("0xaaa", &factors, None, ResumeOpts::new());
    assert!(out.success, "{out:?}");
    assert_eq!(w.trades.0.borrow().inserted.len(), 2);
    assert_eq!(w.trades.0.borrow().inserted[0]["trade_direction"], "buy");
    assert_eq!(w.trades.0.borrow().inserted[1]["trade_direction"], "sell");
    assert!(w.engine.graduation_sold_tokens.contains("0xaaa"));
    assert!(w.logger.contains("毕业事件驱动全清"));
}

#[test]
fn on_factors_updated_sell_branch_skips_buy_when_bought() {
    let mut w = simple_buy_world_min();
    w.seed_holding("0xaaa", "AAA", 1.0, 2.0);
    let factors = jsv(json!({
        "profitPercent": 5.0,
        "currentPrice": 2.1,
        "tokenAgeSec": 10.0
    }));
    w.engine.on_factors_updated("0xaaa", &factors, None);
    assert_eq!(w.engine.buy_debouncer.size(), 0);
    assert_eq!(w.engine.metrics.factors_updated_count, 1);
}

fn simple_buy_world_min() -> World {
    let mut w = World::virtual_default();
    w.init(
        pure_pack(
            json!([{"condition": "tokenAgeSec >= 3"}]),
            json!([default_sell_leg()]),
        ),
        json!({"tradeAmount": 0.1}),
    )
    .unwrap();
    w.engine.start().unwrap();
    w
}

#[test]
fn on_factors_updated_observation_signal_insert_and_failure_warn() {
    let mut w = World::new(WorldOpts {
        with_observation_repo: true,
        ..WorldOpts::default()
    });
    let pack = pure_pack(
        json!([{"condition": "tokenAgeSec >= 3"}]),
        json!([default_sell_leg()]),
    );
    w.init(
        pack,
        json!({"fourmemeWs": {"observationSignals": {"enabled": true, "maxPerToken": 2}}}),
    )
    .unwrap();
    w.seed_token("0xobs", "OBS", "monitoring", None, None);
    let f = jsv(json!({"marketCap": 20000.0, "narrativeRating": 2.0}));
    w.engine.on_factors_updated("0xobs", &f, None);
    {
        let signals = w.signals.0.borrow();
        assert_eq!(signals.insert_calls.len(), 1);
        let row = &signals.insert_calls[0];
        assert_eq!(row["signal_type"], "OBSERVE");
        assert_eq!(row["action"], "hold");
        assert_eq!(row["token_address"], "0xobs");
        assert_eq!(row["metadata"]["observation"]["trigger"], "both");
        assert_eq!(row["metadata"]["observation"]["index"], 1);
        assert!(row["metadata"]["trendFactors"].is_object());
    }
    w.seed_token("0xobs2", "OB2", "monitoring", None, None);
    w.signals.0.borrow_mut().fail_insert_remaining = 1;
    w.engine
        .on_factors_updated("0xobs2", &jsv(json!({"marketCap": 20000.0})), None);
    assert!(w.logger.contains("观察信号落库失败"));
    {
        let signals = w.signals.0.borrow();
        assert_eq!(signals.insert_calls.len(), 2);
        assert_eq!(signals.rows.len(), 1);
        assert!(signals.rows.contains_key("0xobs") || signals.rows.values().any(|r| r["token_address"] == "0xobs"));
    }
    let observe_states = w.engine.observation_service.as_ref().unwrap().states();
    assert_eq!(observe_states.get("0xobs2").map(|s| s.count), Some(1));
    w.seed_token("0xobs3", "OB3", "bought", Some(1.0), Some(w.clock.now()));
    w.engine
        .on_factors_updated("0xobs3", &jsv(json!({"marketCap": 20000.0})), None);
    assert_eq!(w.signals.0.borrow().insert_calls.len(), 2);
}

#[test]
fn live_evaluate_buy_path_clears_native_balance_prefetch_on_rejection() {
    let mut w = World::new(WorldOpts {
        mode: EngineMode::Live,
        ..WorldOpts::default()
    });
    w.init(
        gate_pack(json!([buy_leg("tokenAgeSec >= 3", 1, default_sg())])),
        json!({
            "tradeAmount": 0.1,
            "positionManagement": {"perCardBNB": 0.025},
            "fourmemeWs": {
                "buySignalCooldownMs": 3000,
                "buySignalMaxPerToken": 2,
                "gateLayerEnforcedGates": enforced_gate_rule()
            }
        }),
    )
    .unwrap();
    w.engine.start().unwrap();
    w.seed_token("0xaaa", "AAA", "monitoring", None, None);
    let factors = jsv(buy_factors(10.0, 2.0));
    let out = w.engine.evaluate_buy_path("0xaaa", &factors, None, ResumeOpts::new());
    assert!(!out.success);
    assert_eq!(out.reason.as_deref(), Some("因子门拒买（test_gate）"));
    let calls = w
        .live
        .lock()
        .unwrap()
        .domains
        .get("fourmeme")
        .map(|d| d.get_native_balance_calls)
        .unwrap_or(0);
    assert!(calls >= 2, "expected native balance prefetch call, got {calls}");
    assert!(w.engine.native_balance_prefetch.is_none());

    w.engine.native_balance_prefetch = Some(richer_engine::r#abstract::live::NativeBalancePrefetch {
        token_address: "0xkeep".into(),
        epoch: w.engine.native_balance_epoch,
        started_at: w.clock.now(),
        ok: true,
        value: Some("1".into()),
    });
    w.seed_token("0xbbb", "BBB", "monitoring", None, None);
    let _ = w.engine.evaluate_buy_path("0xbbb", &jsv(buy_factors(1.0, 2.0)), None, ResumeOpts::new());
    assert_eq!(
        w.engine.native_balance_prefetch.as_ref().map(|p| p.token_address.as_str()),
        Some("0xkeep")
    );
}


#[test]
fn card_staging_add_buy_cooldown_cap_and_avg_cost() {
    let mut w = World::virtual_default();
    w.init(
        pure_pack(
            json!([{
                "priority": 1,
                "cards": 1,
                "maxExecutions": 2,
                "condition": "tokenAgeSec >= 3"
            }]),
            json!([default_sell_leg()]),
        ),
        json!({
            "tradeAmount": 0.1,
            "positionManagement": {
                "perCardBNB": 0.025,
                "cardStaging": {
                    "enabled": true,
                    "maxCards": 2,
                    "buyCooldownSec": 15,
                    "sellCooldownSec": 10
                }
            },
            "fourmemeWs": {
                "buySignalCooldownMs": 0,
                "buySignalMaxPerToken": 10,
                "buySignalCooldownTicks": 0
            }
        }),
    )
    .unwrap();
    w.engine.start().unwrap();
    w.seed_token("0xaaa", "AAA", "monitoring", None, None);
    let f1 = jsv(buy_factors(10.0, 2.0));
    let o1 = w.engine.evaluate_buy_path("0xaaa", &f1, None, ResumeOpts::new());
    assert!(o1.success, "{o1:?}");
    assert_eq!(w.engine.token_cards.get("0xaaa"), Some(&1));
    assert_eq!(w.engine.last_buy_fill_at.get("0xaaa"), Some(&w.clock.now()));
    assert!(w.fa.borrow().repriced_buy_state.is_empty());

    // 冷却未过：不得加仓
    w.clock.advance(5_000.0);
    let f2 = jsv(buy_factors(20.0, 1.5));
    let o2 = w.engine.evaluate_buy_path("0xaaa", &f2, None, ResumeOpts::new());
    assert!(!o2.success);
    assert!(o2
        .reason
        .as_deref()
        .unwrap()
        .contains("分卡加仓条件未满足"));
    assert_eq!(w.engine.token_cards.get("0xaaa"), Some(&1));

    // 冷却到期：第二张卡加仓，按加权平均成本改锚
    w.clock.advance(11_000.0);
    let o3 = w.engine.evaluate_buy_path("0xaaa", &f2, None, ResumeOpts::new());
    assert!(o3.success, "{o3:?}");
    assert_eq!(w.engine.token_cards.get("0xaaa"), Some(&2));
    let pos = w.engine.get_holding("0xaaa").unwrap();
    let expected_avg = 0.05 / (0.025 / 2.0 + 0.025 / 1.5);
    assert!((pos.average_price.to_number() - expected_avg).abs() < 1e-12);
    {
        let fa = w.fa.borrow();
        assert_eq!(fa.repriced_buy_state.len(), 1);
        let (tok, avg_bnb, avg_usd, _) = &fa.repriced_buy_state[0];
        assert_eq!(tok, "0xaaa");
        assert!((avg_usd - expected_avg).abs() < 1e-12);
        assert!((avg_bnb - expected_avg / 600.0).abs() < 1e-15);
    }
    // 同回合买入成本累加（0.025 + 0.025）
    let rl = w.engine.round_ledger.get("0xaaa").unwrap();
    assert!((rl.buy_usd - 0.05).abs() < 1e-12);
    // token 均价同步为加权平均（USD）
    let tok = w.engine.get_token("0xaaa").unwrap();
    assert!((tok.buy_price.unwrap() - expected_avg).abs() < 1e-12);

    // 两张卡已满：冷却再久也不再买入
    w.clock.advance(30_000.0);
    let o4 = w.engine.evaluate_buy_path("0xaaa", &f2, None, ResumeOpts::new());
    assert!(!o4.success);
    assert_eq!(w.engine.token_cards.get("0xaaa"), Some(&2));
}

struct FlagResolver {
    idle: std::rc::Rc<std::cell::Cell<bool>>,
}

impl richer_engine::traits::SenderResolverHandle for FlagResolver {
    fn wait_token_idle(&self, _token_address: &str, _deadline_ms: f64) -> bool {
        self.idle.get()
    }
    fn stop(&mut self) -> Result<(), String> {
        Ok(())
    }
}

fn virtual_alignment_world() -> World {
    started_gate_world(
        json!([buy_leg("tokenAgeSec >= 3", 1, default_sg())]),
        json!({"fourmemeWs": {
            "buySignalCooldownMs": 3000,
            "buySignalMaxPerToken": 2,
            "signalDebounceMs": 200,
            "signalDebounceMaxWaitMs": 1000
        }}),
    )
}

#[test]
fn virtual_buy_eval_uses_chain_block_time_not_wall_clock() {
    // T570 续: virtual mode evaluates debounced buys at chain block-clock
    // fire_ts (vt + debounceMs), matching backtest, instead of wall clock.
    let mut w = virtual_alignment_world();
    w.seed_token("0xv1", "V1", "monitoring", None, None);
    let wall_now = w.clock.now();
    let tick_ts = wall_now - 10_000.0;
    let tick = json!({
        "token_address": "0xv1",
        "trade_type": "buy",
        "timestamp": tick_ts,
        "block_number": 12345.0
    });
    w.engine
        .on_factors_updated("0xv1", &jsv(buy_factors(10.0, 2.0)), Some(&tick));
    let block_vt = (tick_ts / 1000.0).floor() * 1000.0;
    assert_eq!(w.engine.metrics.last_factors_updated_at, Some(block_vt));
    w.advance_and_fire(1000.0);
    assert_eq!(
        w.engine.metrics.last_buy_eval_at,
        Some(block_vt + 200.0),
        "virtual evaluation must use chain vt + debounce, not wall arrival time {wall_now}"
    );
}

#[test]
fn virtual_buy_eval_defers_while_wallet_resolver_pending() {
    // T570 续: real-time two-phase feeding can emit price-phase factors with
    // zeroed wallet aggregates while resolver is pending. Virtual buy
    // evaluation must defer (re-arm) until the token is resolver-idle, then
    // evaluate using chain fire_ts.
    let mut w = virtual_alignment_world();
    let idle = std::rc::Rc::new(std::cell::Cell::new(false));
    w.engine.ports.sender_resolver = Some(Box::new(FlagResolver { idle: idle.clone() }));
    w.seed_token("0xv2", "V2", "monitoring", None, None);
    let wall_now = w.clock.now();
    let tick_ts = wall_now - 5_000.0;
    let tick = json!({
        "token_address": "0xv2",
        "trade_type": "buy",
        "timestamp": tick_ts,
        "block_number": 22345.0
    });
    w.engine
        .on_factors_updated("0xv2", &jsv(buy_factors(10.0, 2.0)), Some(&tick));
    w.advance_and_fire(1000.0);
    assert_eq!(
        w.engine.metrics.last_buy_eval_at, None,
        "must not evaluate while wallet segment is pending"
    );
    idle.set(true);
    w.advance_and_fire(300.0);
    let block_vt = (tick_ts / 1000.0).floor() * 1000.0;
    assert_eq!(
        w.engine.metrics.last_buy_eval_at,
        Some(block_vt + 200.0),
        "after resolver idle, evaluation runs at chain fire_ts"
    );
}

#[test]
fn experiment_tax_filter_blocks_missing_and_over_limit_buys() {
    let mut w = started_gate_world(
        json!([buy_leg("tokenAgeSec >= 3", 1, default_sg())]),
        json!({"taxFilter": {"maxRoundTripBps": 600}}),
    );
    // over limit 800bps -> rejected
    w.seed_token("0xtax1", "TAX1", "monitoring", None, None);
    let mut f = buy_factors(10.0, 2.0);
    f["taxRoundTripBps"] = json!(800.0);
    let out = w
        .engine
        .evaluate_buy_path("0xtax1", &jsv(f), None, ResumeOpts::new());
    assert!(!out.success, "over limit must reject: {out:?}");
    assert_eq!(w.engine.get_token("0xtax1").unwrap().status, "monitoring");
    // missing tax factor -> fail-closed rejected
    w.seed_token("0xtax2", "TAX2", "monitoring", None, None);
    let out = w
        .engine
        .evaluate_buy_path("0xtax2", &jsv(buy_factors(10.0, 2.0)), None, ResumeOpts::new());
    assert!(!out.success, "missing tax must reject: {out:?}");
    // <= 600 -> allowed
    w.seed_token("0xtax3", "TAX3", "monitoring", None, None);
    let mut f3 = buy_factors(10.0, 2.0);
    f3["taxRoundTripBps"] = json!(600.0);
    let out = w
        .engine
        .evaluate_buy_path("0xtax3", &jsv(f3), None, ResumeOpts::new());
    assert!(out.success, "<=600 should pass: {out:?}");
    assert_eq!(w.engine.get_token("0xtax3").unwrap().status, "bought");
}

#[test]
fn experiment_tax_filter_hot_reload_is_on_and_false_disables() {
    // enabled false -> filter off (missing tax allowed)
    let mut w = started_gate_world(
        json!([buy_leg("tokenAgeSec >= 3", 1, default_sg())]),
        json!({"taxFilter": {"enabled": false, "maxRoundTripBps": 600}}),
    );
    w.seed_token("0xnotax", "NT", "monitoring", None, None);
    let out = w
        .engine
        .evaluate_buy_path("0xnotax", &jsv(buy_factors(10.0, 2.0)), None, ResumeOpts::new());
    assert!(out.success, "disabled filter should pass: {out:?}");
}

#[test]
fn experiment_execution_model_applies_virtual_impact_bps() {
    let mut w = started_gate_world(
        json!([buy_leg("tokenAgeSec >= 3", 1, default_sg())]),
        json!({"executionModel": {"enabled": true, "buyImpactBps": 100, "sellImpactBps": 50}}),
    );
    w.seed_token("0xexec", "EXEC", "monitoring", None, None);
    let factors = jsv(buy_factors(10.0, 2.0));
    let out = w
        .engine
        .evaluate_buy_path("0xexec", &factors, None, ResumeOpts::new());
    assert!(out.success, "{out:?}");
    let tok = w.engine.get_token("0xexec").unwrap();
    // signal price stays 2.0; virtual fill applies +1% adverse impact
    assert_eq!(tok.buy_price, Some(2.02));
    let pos = w.engine.get_holding("0xexec").unwrap();
    assert!((pos.amount.to_number() - 0.1 / 2.02).abs() < 1e-12);
    let rows = w.signals.0.borrow();
    let row = rows.rows.values().next().unwrap();
    assert_eq!(row["metadata"]["price"].as_f64(), Some(2.0));
    drop(rows);
    // bad executionModel config fails start/init
    let mut w2 = World::virtual_default();
    let err = w2.init(
        gate_pack(json!([buy_leg("tokenAgeSec >= 3", 1, default_sg())])),
        json!({"tradeAmount": 0.1, "executionModel": {"delayBlocks": 0}}),
    );
    assert!(err.is_err(), "invalid executionModel must fail-fast");
}
