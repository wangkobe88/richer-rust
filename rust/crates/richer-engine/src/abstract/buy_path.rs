//! Buy path orchestration: `_onFactorsUpdated` (sell + buy branches),
//! debounce driver, `_runBuyEvaluation`, `_evaluateBuyPath` full order,
//! T110 / trigger consumption / unified gate-layer wiring, premise glue
//! (abstract-engine-mechanisms.md §4.1–§4.4, §5.1–§5.3).

use richer_core::js::js_number_to_string;
use richer_core::jsnum;
use richer_core::jsnum::JsValue;
use richer_core::tick_debouncer::TickFireEvent;
use richer_core::timer::FiredTimer;
use richer_strategy::strategy::EvalOptions;
use richer_strategy::js_value::FactorResults;
use richer_strategy::strategy::value::JsVal;
use serde_json::{Map, Value};

use crate::config::to_js_number;
use crate::entities::TradeSignal;
use crate::js_format::js_to_fixed;
use crate::r#abstract::gate_orchestrator::{
    evaluate_enforced_gates, signal_gate_excluded_ids, signal_gate_per_tick_excluded_ids,
};
use crate::r#abstract::hard_exit::{
    first_block_exit_hit, no_buy_exit_hit, post_fill_rt_wave_exit_hit, post_fill_wash_exit_hit,
    slam_no_cover_exit_hit, stop_loss_hit, HardExitView,
};
use crate::r#abstract::lifecycle::{
    build_factor_values_for_time_series, jsval_to_json, pool_token_to_jsval, AbstractEngine,
};
use crate::r#abstract::sell_path::{factor_results_from_jsval, strategy_jsval};
use crate::r#abstract::signals::{EngineSignal, TradeOutcome};
use crate::token_pool::{BuyDecision, PoolToken};

#[derive(Debug, Clone, Default)]
pub struct ResumeOpts {
    pub eval_exclude_ids: Option<Vec<String>>,
}

impl ResumeOpts {
    pub fn new() -> Self {
        Self::default()
    }
}

impl AbstractEngine {
    // ── helpers ──

    /// 实验级税率过滤：`config.taxFilter.maxRoundTripBps` 启用时，
    /// `taxRoundTripBps` 缺失/非数值/超过阈值均 fail-closed 拒绝买入。
    fn tax_filter_rejects(&self, factors: &JsVal) -> bool {
        let Some(filter) = self.tax_filter else {
            return false;
        };
        let trip = match factors.prop("taxRoundTripBps") {
            JsVal::Number(n) if n.is_finite() => Some(n),
            _ => None,
        };
        !filter.allows(trip)
    }

    /// 分卡联动：当前持仓是否允许再买 1 卡（已持仓、卡数未满、买入冷却已过、
    /// 不在卖出执行/卖确认确认窗中）。`cardStaging.enabled=false` 恒 false。
    pub fn staging_add_buy_allowed(&self, token_address: &str, now_ms: f64) -> bool {
        if !self.card_staging.enabled {
            return false;
        }
        let cards = *self.token_cards.get(token_address).unwrap_or(&0);
        if cards <= 0 || (cards as f64) >= self.card_staging.max_cards {
            return false;
        }
        if self.selling_tokens.contains(token_address) || self.buying_tokens.contains(token_address)
        {
            return false;
        }
        if self
            .sell_confirm_debouncer
            .pending_strategy_id(token_address)
            .is_some()
        {
            return false;
        }
        let last = match self
            .last_buy_fill_at
            .get(token_address)
            .copied()
            .or_else(|| self.get_token(token_address).and_then(|t| t.buy_time))
        {
            Some(v) if v.is_finite() => v,
            _ => return false,
        };
        now_ms - last >= self.card_staging.buy_cooldown_ms
    }

    pub fn all_strategies_jsval(&self) -> Vec<JsVal> {
        self.strategy_engine
            .strategies()
            .iter()
            .map(strategy_jsval)
            .collect()
    }

    pub fn fa_state_jsval(&self, token_address: &str) -> JsVal {
        match self.ports.fa.token_snapshot(token_address) {
            Some(st) => {
                let mut entries: Vec<(String, JsVal)> = vec![
                    (
                        "platform".to_string(),
                        st.platform
                            .clone()
                            .map(JsVal::String)
                            .unwrap_or(JsVal::Null),
                    ),
                    ("totalSupply".to_string(), JsVal::Number(st.total_supply)),
                    (
                        "creatorAddress".to_string(),
                        st.creator_address
                            .clone()
                            .map(JsVal::String)
                            .unwrap_or(JsVal::Null),
                    ),
                    (
                        "currentPriceBnb".to_string(),
                        JsVal::Number(st.current_price_bnb),
                    ),
                    (
                        "symbol".to_string(),
                        st.symbol.clone().map(JsVal::String).unwrap_or(JsVal::Null),
                    ),
                ];
                // TPA gate reads raw FA state `_walletNetTokens` / `_walletRoutedBuyBnb`
                // / total buy-sell token (live engine parity with JS getTokenState).
                if let Some(ws) = self.ports.fa.wallet_state(token_address) {
                    let map = |pairs: &[(String, f64)]| -> JsVal {
                        JsVal::object_from(
                            pairs
                                .iter()
                                .map(|(k, v)| (k.clone(), JsVal::Number(*v)))
                                .collect(),
                        )
                    };
                    entries.push((
                        "totalBuyTokens".to_string(),
                        JsVal::Number(ws.total_buy_tokens),
                    ));
                    entries.push((
                        "totalSellTokens".to_string(),
                        JsVal::Number(ws.total_sell_tokens),
                    ));
                    entries.push((
                        "_walletNetTokens".to_string(),
                        map(&ws.wallet_net_tokens),
                    ));
                    entries.push((
                        "_walletRoutedBuyBnb".to_string(),
                        map(&ws.wallet_routed_buy_bnb),
                    ));
                }
                JsVal::object_pairs(entries)
            }
            None => JsVal::Undefined,
        }
    }

    pub fn sg_trigger_count(&self, token_address: &str, leg_id: &str) -> u64 {
        self.signal_source_trigger_counts
            .get(token_address)
            .and_then(|m| m.get(leg_id))
            .copied()
            .unwrap_or(0)
    }

    pub fn sg_record_trigger(&mut self, token_address: &str, leg_id: &str, now_ms: f64) {
        *self
            .signal_source_trigger_counts
            .entry(token_address.to_string())
            .or_default()
            .entry(leg_id.to_string())
            .or_insert(0) += 1;
        if now_ms.is_finite() {
            self.signal_source_last_trigger_at
                .entry(token_address.to_string())
                .or_default()
                .insert(leg_id.to_string(), now_ms);
        }
    }

    pub fn signal_gate_excluded_ids_for(
        &self,
        token_address: &str,
        now_ms: f64,
    ) -> Option<Vec<String>> {
        let strategies = self.all_strategies_jsval();
        signal_gate_excluded_ids(
            &strategies,
            &self.signal_source_trigger_counts,
            &self.signal_source_last_trigger_at,
            token_address,
            now_ms,
        )
    }

    fn per_tick_excluded_ids(&mut self) -> Option<Vec<String>> {
        if self.sg_per_tick_excluded_ids.is_none() {
            let strategies = self.all_strategies_jsval();
            let res = signal_gate_per_tick_excluded_ids(&strategies);
            self.sg_per_tick_excluded_ids = Some(res);
        }
        self.sg_per_tick_excluded_ids.clone().flatten()
    }

    // ── `_onFactorsUpdated` (§5.1) ──

    /// Chain block-clock parity (virtual + live): derive `vt` from the tick
    /// event (same semantics as backtest BlockClock). Wallet-phase duplicate
    /// events reuse the cached vt for their block; older uncached blocks fall
    /// back to raw block-time without rewinding the block clock. Missing tick
    /// timestamp returns `None` (wall clock fallback).
    fn event_eval_vt(&mut self, tick: Option<&Value>) -> Option<f64> {
        let tick = tick?;
        let ts = tick
            .get("timestamp")
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite())?;
        let blk = tick
            .get("block_number")
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite())
            .map(|v| v as i64);
        let mut vt = match blk {
            Some(i) => {
                if let Some(vt) = self.eval_block_vt.get(&i) {
                    *vt
                } else {
                    let monotone = self.eval_last_block.map_or(true, |lb| i >= lb);
                    if !monotone {
                        // Out-of-order older block (wallet phase for a block not
                        // cached): never rewind the block clock; use block time.
                        ts
                    } else {
                        let vt = self.eval_block_clock.time_of(Some(i as f64), ts);
                        self.eval_block_vt.insert(i, vt);
                        self.eval_last_block = Some(i);
                        if self.eval_block_vt.len() > 8192 {
                            let cutoff = i - 4096;
                            self.eval_block_vt.retain(|k, _| *k >= cutoff);
                        }
                        vt
                    }
                }
            }
            None => ts,
        };
        // Late wallet-phase events may resolve out of block order; never let
        // evaluation time regress below the latest logical vt.
        if let Some(last) = self.eval_last_vt {
            if vt < last {
                vt = last;
            }
        }
        self.eval_last_vt = Some(vt);
        Some(vt)
    }

    pub fn on_factors_updated(
        &mut self,
        token_address: &str,
        factors: &JsVal,
        tick: Option<&Value>,
    ) {
        let (now, tick_owned) = if let Some(vt) = self.event_eval_vt(tick) {
            let tk = tick.map(|t| {
                let mut v = t.clone();
                if let Value::Object(m) = &mut v {
                    m.insert("vt".into(), serde_json::json!(vt));
                }
                v
            });
            (vt, tk)
        } else {
            (self.now_ms(), None)
        };
        let tick = tick_owned.as_ref().or(tick);
        self.metrics.last_factors_updated_at = Some(now);
        self.metrics.factors_updated_count += 1;

        // 2b. 代币生命周期分类：每个新区块推进一次（同块/迟到旧块由 tracker 保持）
        if self.token_lifecycle_config.is_some() {
            self.observe_token_lifecycle_for_tick(token_address, tick, factors);
        }

        // RSI/tokenType 合成因子注入（不写回 FA 490 因子表，评估/信号 metadata 共用）
        let rsi_snapshot = self.ports.fa.rsi_factors(token_address);
        let token_type = self
            .token_lifecycle_tracker
            .get(token_address)
            .map(|st| st.token_type.clone());
        // 生命周期累计可交易类别时长（秒，as-of；门层强制门豁免条件用；不来自 FA 因子表）
        let tradable_age_sec = self
            .token_lifecycle_tracker
            .tradable_total_ms(token_address, (now + 0.5).floor() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let rsi_factors_owned = crate::factor_adapter::inject_synthetic_into_jsval(
            factors,
            token_type.as_deref(),
            rsi_snapshot.as_ref(),
        );
        let rsi_factors_owned = crate::factor_adapter::inject_tradable_total_sec(
            &rsi_factors_owned,
            tradable_age_sec,
        );
        // 当前连续处于可交易类别集合的时长（秒，as-of；买腿 12s 进入门槛用）
        let tradable_episode_age_sec = self
            .token_lifecycle_tracker
            .tradable_age_ms(token_address, (now + 0.5).floor() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let rsi_factors_owned = crate::factor_adapter::inject_tradable_age_sec(
            &rsi_factors_owned,
            tradable_episode_age_sec,
        );
        // 当前连续跌出可交易类别集合的时长（秒，as-of；卖腿「跌出可交易类型一段时间」用）
        let out_of_tradable_sec = self
            .token_lifecycle_tracker
            .out_of_tradable_ms(token_address, (now + 0.5).floor() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let rsi_factors_owned = crate::factor_adapter::inject_out_of_tradable_sec(
            &rsi_factors_owned,
            out_of_tradable_sec,
        );
        // 当前持仓卡数（卡牌账本；分批卖腿条件用；未持仓 → None/Null）
        let token_cards_now = self
            .token_cards
            .get(token_address)
            .copied()
            .map(|c| c as f64);
        let rsi_factors_owned =
            crate::factor_adapter::inject_token_cards(&rsi_factors_owned, token_cards_now);
        let factors = &rsi_factors_owned;

        // 3. token pool lookup
        let token = match self.get_token(token_address).cloned() {
            Some(t) => t,
            None => return,
        };

        // 4. restart anchor placement
        if let Some(anchor) = self.restore_anchors.get(token_address).cloned() {
            let state = self.ports.fa.token_snapshot(token_address);
            if let Some(st) = state {
                if st.current_price_bnb > 0.0 {
                    let buy_state = crate::r#abstract::lifecycle::make_buy_state(
                        Some(st.current_price_bnb),
                        Some(anchor.buy_price_usd),
                        Some(anchor.buy_time),
                        None,
                        None,
                    );
                    self.ports
                        .fa
                        .set_buy_state(token_address, &buy_state, now);
                    self.restore_anchors.shift_remove(token_address);
                    let msg = format!(
                        "重启持仓锚点落位 | {} 首价={} BNB（重启后首价近似；buyUsd={}）",
                        token_address,
                        js_number_to_string(st.current_price_bnb),
                        js_number_to_string(anchor.buy_price_usd)
                    );
                    self.log_info("HoldingsRestore", &msg);
                }
            }
        }

        // 5. sell branch
        if token.status == "bought" && !self.buying_tokens.contains(token_address) {
            let effective_factors = factors.clone();
            let hard_enabled = self.ws.sell_hard_exits_enabled;
            let fb_hit = {
                let view: &mut dyn HardExitView = &mut *self.ports.fa;
                first_block_exit_hit(view, token_address, Some(&effective_factors), hard_enabled)
            };
            if fb_hit.is_some() {
                let _ = self.emit_first_block_exit_sell(
                    token_address,
                    &effective_factors,
                    fb_hit.as_ref(),
                );
                return;
            }
            let nb_hit = {
                let view: &dyn HardExitView = &*self.ports.fa;
                no_buy_exit_hit(view, token_address, Some(&effective_factors), now, hard_enabled)
            };
            if nb_hit.is_some() {
                let _ = self.emit_no_buy_exit_sell(token_address, &effective_factors, nb_hit.as_ref());
                return;
            }
            let slam_hit = {
                let view: &dyn HardExitView = &*self.ports.fa;
                slam_no_cover_exit_hit(view, token_address, Some(&effective_factors), now, hard_enabled)
            };
            if slam_hit.is_some() {
                let _ = self.emit_slam_no_cover_exit_sell(
                    token_address,
                    &effective_factors,
                    slam_hit.as_ref(),
                );
                return;
            }
            let wash_hit = {
                let view: &dyn HardExitView = &*self.ports.fa;
                post_fill_wash_exit_hit(view, token_address, Some(&effective_factors), hard_enabled)
            };
            if wash_hit.is_some() {
                let _ = self.emit_post_fill_wash_exit_sell(
                    token_address,
                    &effective_factors,
                    wash_hit.as_ref(),
                );
                return;
            }
            let rt_hit = {
                let view: &dyn HardExitView = &*self.ports.fa;
                post_fill_rt_wave_exit_hit(
                    view,
                    token_address,
                    Some(&effective_factors),
                    now,
                    hard_enabled,
                )
            };
            if rt_hit.is_some() {
                let _ = self.emit_post_fill_rt_wave_exit_sell(
                    token_address,
                    &effective_factors,
                    rt_hit.as_ref(),
                );
                return;
            }
            let hit = stop_loss_hit(
                self.stop_loss.enabled,
                self.stop_loss.price_stop_pct,
                self.stop_loss.time_stop_sec,
                &effective_factors,
            );
            if let Some(h) = hit {
                let _ = self.emit_stop_loss_sell(
                    token_address,
                    &effective_factors,
                    &h,
                    tick,
                );
                return;
            }
            let sell_outcome = self.evaluate_sell_path(token_address, &effective_factors, tick);
            if !sell_outcome.success
                && self.card_staging.enabled
                && self.staging_add_buy_allowed(token_address, now)
            {
                self.schedule_debounced_buy(token_address, tick);
            }
            return;
        }

        // 6. buy branch
        if self.buying_tokens.contains(token_address) || token.status == "bought" {
            return;
        }
        // 6.1 graduation / graduation-sold guard: stale FA events must never
        // re-enter the buy branch for a token already sold by the graduation
        // exit, or sold and then marked graduated (QA M5 B1 defensive rule;
        // the ordered bridge event stream keeps pre-graduation ticks ahead of
        // graduation). A monitoring token whose FA state is graduated stays
        // buyable to preserve the JS graduation-race post-fill sell parity.
        if self.token_buy_blocked_by_graduation(token_address, &token.status) {
            return;
        }
        if self.tax_filter_rejects(factors) {
            return;
        }
        // 6.1b 全局可交易类别进入时长门槛：不足阈值不评估买腿/不排去抖/不消耗触发
        if self.lifecycle_tradable_age_too_young(token_address, now) {
            return;
        }
        // 6.2 observation signal (default off, explicit enabled only)
        if self.observation_service.is_some() {
            let token_json = crate::r#abstract::lifecycle::pool_token_to_json(&token);
            let factors_json = jsval_to_json(factors);
            let trend = build_factor_values_for_time_series(factors);
            let tick_ts = tick
                .and_then(|t| t.get("timestamp"))
                .and_then(|v| v.as_f64())
                .unwrap_or(now);
            let row = {
                let svc = match self.observation_service.as_mut() {
                    Some(s) => s,
                    None => return,
                };
                svc.evaluate(
                    &token_json,
                    &factors_json,
                    tick_ts,
                    trend,
                    &*self.ports.ids,
                    &*self.ports.clock,
                )
            };
            if let Some(ts) = row {
                match ts.to_database_format() {
                    Ok(db_row) => {
                        if let Some(repo) = self.ports.signal_repo.as_deref() {
                            if let Err(e) = repo.insert_signal(&db_row) {
                                let tag = self.exp_tag();
                                self.log_warn(&tag, &format!("观察信号落库失败: {e}"));
                            }
                        }
                    }
                    Err(e) => {
                        let tag = self.exp_tag();
                        self.log_warn(&tag, &format!("观察信号落库失败: {e}"));
                    }
                }
            }
        }
        // 6.4 per-tick trigger leg evaluation (default off)
        if self.ws.signal_gate_per_tick_eval {
            if let Some(sg_excl) = self.per_tick_excluded_ids() {
                let exhausted = self.signal_gate_excluded_ids_for(token_address, now);
                let excl = match exhausted {
                    Some(mut ex) => {
                        for id in &sg_excl {
                            if !ex.contains(id) {
                                ex.push(id.clone());
                            }
                        }
                        ex
                    }
                    None => sg_excl.clone(),
                };
                let mut fr = self.with_lifecycle_token_type(
                    token_address,
                    factor_results_from_jsval(factors),
                );
                if let Some(lm) = self.ml_model.as_deref() {
                    fr = richer_strategy::ml_score::inject(&fr, &lm.model);
                }
                let token_js = pool_token_to_jsval(&token);
                let eopts = EvalOptions {
                    exclude_strategy_ids: Some(
                        excl.iter().map(|s| JsVal::String(s.clone())).collect(),
                    ),
                };
                let hit = self.strategy_engine.evaluate(
                    &fr,
                    now,
                    Some(&token_js),
                    Some("buy"),
                    Some(&eopts),
                );
                let hit_id = match hit {
                    Ok(Some(s)) => Some(s.id.js_to_string()),
                    _ => None,
                };
                if hit_id.is_some() {
                    self.buy_debouncer
                        .clear_with_scheduler(&mut *self.ports.timer, token_address);
                    let msg = format!(
                        "signalGate 触发腿 per-tick 命中(绕 debounce) | {}",
                        token.symbol.clone().unwrap_or_default()
                    );
                    self.log_info("BuyEval", &msg);
                    let mut opts = ResumeOpts::new();
                    opts.eval_exclude_ids = Some(sg_excl);
                    let prev_override = self.eval_now_override;
                    self.eval_now_override = Some(now);
                    self.eval_burst_start_vt.remove(token_address);
                    let _ = self.evaluate_buy_path(token_address, factors, tick, opts);
                    self.eval_now_override = prev_override;
                    return;
                }
            }
        }
        // 6.5 schedule debounced buy
        self.schedule_debounced_buy(token_address, tick);
    }

    fn schedule_debounced_buy(&mut self, token_address: &str, tick: Option<&Value>) {
        let was_pending = self.buy_debouncer.is_pending(token_address);
        if was_pending {
            self.metrics.debounce_suppressed += 1;
        }
        if !was_pending {
            if let Some(vt) = tick.and_then(|t| t.get("vt")).and_then(|v| v.as_f64()) {
                self.eval_burst_start_vt
                    .insert(token_address.to_string(), vt);
            }
        }
        let now = self.now_ms();
        let events = self.buy_debouncer.touch_real(
            &mut *self.ports.timer,
            token_address,
            tick,
            now,
        );
        for ev in events {
            self.handle_buy_debounce_fire(ev);
        }
    }

    fn handle_buy_debounce_fire(&mut self, ev: TickFireEvent) {
        self.metrics.debounce_fired += 1;
        let token = ev.token.clone();
        let tick = ev.tick.clone();
        // Parity (virtual + live): backtest single-phase ticks always carry
        // complete wallet aggregates. Real-time two-phase feeding emits
        // price-phase factors while sender resolution is pending; evaluating
        // then feeds the model zeroed wallet features (e.g. actTotalBnb /
        // holders / buyWallets). Defer until the token's resolver queue is
        // idle; wallet-phase factorsUpdated events (or this 200ms re-arm)
        // retry evaluation.
        let wallet_pending = self
            .ports
            .sender_resolver
            .as_ref()
            .map(|r| !r.wait_token_idle(&token, self.now_ms()))
            .unwrap_or(false);
        if wallet_pending {
            self.schedule_debounced_buy(&token, tick.as_ref());
            return;
        }
        let mut now_override = None;
        if let Some(vt) = tick.as_ref().and_then(|t| t.get("vt")).and_then(|v| v.as_f64()) {
            let burst_start = self
                .eval_burst_start_vt
                .remove(&token)
                .unwrap_or(vt);
            let due_silent = vt + self.ws.signal_debounce_ms;
            let due_burst = if self.ws.signal_debounce_max_wait_ms > 0.0 {
                burst_start + self.ws.signal_debounce_max_wait_ms
            } else {
                f64::INFINITY
            };
            now_override = Some(due_silent.min(due_burst));
        } else {
            self.eval_burst_start_vt.remove(&token);
        }
        let prev_override = self.eval_now_override;
        if now_override.is_some() {
            self.eval_now_override = now_override;
        }
        let _ = self.run_buy_evaluation(&token, tick.as_ref());
        self.eval_now_override = prev_override;
    }

    pub fn on_buy_debounce_timer(&mut self, fired: &FiredTimer) {
        let ev = self
            .buy_debouncer
            .on_timer_fired(&mut *self.ports.timer, fired);
        if let Some(ev) = ev {
            self.handle_buy_debounce_fire(ev);
        }
    }

    /// Graduated / graduation-sold guard for the buy path (QA M5 B1): block
    /// (re)buying a token already sold by the graduation exit, or a sold token
    /// whose FA state is graduated. A monitoring token with FA state graduated
    /// stays buyable (JS graduation-race parity: buy succeeds then post-fill
    /// graduation sell runs).
    fn token_buy_blocked_by_graduation(&self, token_address: &str, token_status: &str) -> bool {
        if self.graduation_sold_tokens.contains(token_address) {
            return true;
        }
        if token_status == "sold" {
            if let Some(st) = self.ports.fa.token_snapshot(token_address) {
                if st.graduated {
                    return true;
                }
            }
        }
        false
    }

    /// `_runBuyEvaluation(tokenAddress, tick)`.
    pub fn run_buy_evaluation(
        &mut self,
        token_address: &str,
        tick: Option<&Value>,
    ) -> TradeOutcome {
        let now = self.eval_now_ms();
        self.metrics.last_buy_eval_at = Some(now);
        let factors = match self.build_factors_jsval(token_address, now) {
            Some(f) => f,
            None => return TradeOutcome::fail("无因子表"),
        };
        let token = match self.get_token(token_address).cloned() {
            Some(t) => t,
            None => return TradeOutcome::fail("token 不在池中"),
        };
        if self.buying_tokens.contains(token_address) {
            return TradeOutcome::fail("买入评估中");
        }
        if token.status == "bought" {
            if !(self.card_staging.enabled && self.staging_add_buy_allowed(token_address, now)) {
                return TradeOutcome::fail("已持仓");
            }
        }
        if self.token_buy_blocked_by_graduation(token_address, &token.status) {
            return TradeOutcome::fail("已毕业代币不再买入");
        }
        if self.token_locks.contains(token_address) {
            return TradeOutcome::fail("token 已锁定禁止买入");
        }
        if let Some(until) = self.reentry_cooldowns.get(token_address) {
            if now < *until {
                return TradeOutcome::fail("卖出后冷却期内禁止买入");
            }
        }
        if let Some(lock) = self.cumulative_loss_lock_pct {
            let cum = self.cum_loss_totals.get(token_address).copied().unwrap_or(0.0);
            if cum <= lock {
                return TradeOutcome::fail("累计亏损闩锁禁止买入");
            }
        }
        if self.manual_buy_locks.contains(token_address) {
            return TradeOutcome::fail("禁止买入锁定中");
        }
        self.evaluate_buy_path(token_address, &factors, tick, ResumeOpts::new())
    }

    // ── `_evaluateBuyPath` (§5.2) ──

    pub fn evaluate_buy_path(
        &mut self,
        token_address: &str,
        factors: &JsVal,
        tick: Option<&Value>,
        opts: ResumeOpts,
    ) -> TradeOutcome {
        if self.buying_tokens.contains(token_address) {
            return TradeOutcome::fail("买入评估中");
        }
        if let Some(until) = self.reentry_cooldowns.get(token_address) {
            if self.eval_now_ms() < *until {
                return TradeOutcome::fail("卖出后冷却期内禁止买入");
            }
        }
        if self.card_staging.enabled {
            if let Some(tok) = self.get_token(token_address) {
                if tok.status == "bought"
                    && !self.staging_add_buy_allowed(token_address, self.eval_now_ms())
                {
                    return TradeOutcome::fail("分卡加仓条件未满足（卡数上限/买入冷却/卖出中）");
                }
            }
        }
        self.buying_tokens.insert(token_address.to_string());
        let outcome = self.evaluate_buy_path_inner(token_address, factors, tick, &opts);
        self.buying_tokens.shift_remove(token_address);
        self.ports.fa.clear_buy_fire(token_address);
        if self
            .native_balance_prefetch
            .as_ref()
            .map(|p| p.token_address == token_address)
            .unwrap_or(false)
        {
            self.native_balance_prefetch = None;
        }
        outcome
    }

    fn evaluate_buy_path_inner(
        &mut self,
        token_address: &str,
        factors: &JsVal,
        tick: Option<&Value>,
        opts: &ResumeOpts,
    ) -> TradeOutcome {
        let token = match self.get_token(token_address).cloned() {
            Some(t) => t,
            None => return TradeOutcome::fail("token 不在池中"),
        };
        if self.tax_filter_rejects(factors) {
            return TradeOutcome::fail("税率过滤未通过（taxRoundTripBps 缺失或超过实验阈值）");
        }
        let was_bought = token.status == "bought";
        if self.token_buy_blocked_by_graduation(token_address, &token.status) {
            return TradeOutcome::fail("已毕业代币不再买入");
        }
        let tag = self.exp_tag();
        let now = self.eval_now_ms();
        if self.lifecycle_tradable_age_too_young(token_address, now) {
            return TradeOutcome::fail("可交易类别进入时长不足");
        }
        let is_resume = false;
        // 1. init strategy execution map
        if token.strategy_executions.is_empty() {
            let ids: Vec<String> = self
                .strategy_engine
                .strategies()
                .iter()
                .map(|s| s.id.js_to_string())
                .collect();
            self.token_pool.init_strategy_executions(
                &token.token,
                Some(&token.chain),
                &ids,
            );
        }
        // 2. exclusion set
        let excl_base = self.signal_gate_excluded_ids_for(token_address, now);
        let excl: Option<Vec<String>> = match (&excl_base, opts.eval_exclude_ids.as_ref()) {
            (_, Some(e)) if !e.is_empty() => {
                let mut v = excl_base.clone().unwrap_or_default();
                for id in e {
                    if !v.contains(id) {
                        v.push(id.clone());
                    }
                }
                Some(v)
            }
            (Some(base), _) => Some(base.clone()),
            _ => None,
        };
        // 3. strategy evaluation
        let strategy_js: JsVal = {
            let mut fr = self.with_lifecycle_token_type(
                token_address,
                factor_results_from_jsval(factors),
            );
            if let Some(lm) = self.ml_model.as_deref() {
                fr = richer_strategy::ml_score::inject(&fr, &lm.model);
            }
            let token_js = pool_token_to_jsval(&token);
            let eopts = excl.as_ref().map(|ids| EvalOptions {
                exclude_strategy_ids: Some(
                    ids.iter().map(|s| JsVal::String(s.clone())).collect(),
                ),
            });
            let eval = self.strategy_engine.evaluate(
                &fr,
                now,
                Some(&token_js),
                Some("buy"),
                eopts.as_ref(),
            );
            match eval {
                Ok(Some(s)) => strategy_jsval(s),
                Ok(None) => return TradeOutcome::fail("无触发买入策略"),
                Err(e) => {
                    let msg = format!("买入策略评估失败: {}", e.message());
                    self.log_error("BuyEval", &msg);
                    return TradeOutcome::fail(msg);
                }
            }
        };
        let strategy_id = match strategy_js.prop("id") {
            JsVal::String(s) => s,
            _ => String::new(),
        };
        let strategy_name = match strategy_js.prop("name") {
            JsVal::String(s) => s,
            _ => String::new(),
        };
        if self.card_staging.enabled {
            let cur_cards = self.token_cards.get(&token.token).copied().unwrap_or(0) as f64;
            let leg_cards = match strategy_js.prop("cards") {
                JsVal::Number(n) if n.is_finite() && n > 0.0 => n,
                JsVal::Null | JsVal::Undefined => 1.0,
                _ => 1.0,
            };
            if cur_cards + leg_cards > self.card_staging.max_cards + 1e-9 {
                return TradeOutcome::fail("分卡仓位上限：本次买入将超过 maxCards");
            }
        }
        // 5. log
        {
            let price = match factors.prop("currentPrice") {
                JsVal::Number(n) if n.is_finite() => {
                    jsnum::to_exponential(n, Some(&JsValue::Number(4.0)))
                        .unwrap_or_else(|_| js_number_to_string(n))
                }
                JsVal::Undefined => "undefined".to_string(),
                _ => "NaN".to_string(),
            };
            let early = match factors.prop("earlyReturn") {
                JsVal::Number(n) => js_to_fixed(n, 1),
                _ => "NaN".to_string(),
            };
            let age = match factors.prop("age") {
                JsVal::Number(n) => js_to_fixed(n, 2),
                _ => "NaN".to_string(),
            };
            let msg = format!(
                "{} 触发买入策略: {} | price={} earlyReturn={}% age={}min tick={}",
                token.symbol.clone().unwrap_or_default(),
                strategy_name,
                price,
                early,
                age,
                if tick.is_some() { "y" } else { "n" }
            );
            self.log_info("BuyEval", &msg);
        }
        // 7. buy circuit breaker
        if self.buy_blocked_tokens.contains(token_address) {
            return TradeOutcome::fail("买入熔断短路（连续链上买入失败已拉黑）");
        }
        // 9. T110 throttle (skipped on resume)
        if !is_resume {
            let tick_count = match factors.prop("tradeCount") {
                JsVal::Number(n) => Some(n),
                _ => None,
            };
            let admit = self
                .buy_signal_throttle
                .admit(token_address, now, tick_count);
            if !admit.ok {
                self.metrics.buy_signal_throttled += 1;
                let reason = admit.reason.clone().unwrap_or_default();
                let msg = format!(
                    "{} 买信号未发射（节流）: {}",
                    token.symbol.clone().unwrap_or_default(),
                    reason
                );
                self.log_debug("BuyEval", &msg);
                return TradeOutcome::fail(format!("买信号节流拦截: {}", reason));
            }
        }
        // 10. price
        let latest_price = match factors.prop("currentPrice") {
            JsVal::Number(n) if n.is_finite() && n != 0.0 => n,
            _ => 0.0,
        };
        if !(latest_price > 0.0) {
            return TradeOutcome::fail("无有效价格（USD 换算未就绪）");
        }
        // 11. fire anchor
        let fire_price_bnb = match factors.prop("currentPriceBnb") {
            JsVal::Number(n) if n.is_finite() && n > 0.0 => Some(n),
            _ => None,
        };
        let mark_fire = fire_price_bnb.unwrap_or_else(|| {
            match factors.prop("currentPriceBnb") {
                JsVal::Number(n) if n.is_finite() && n != 0.0 => n,
                _ => 0.0,
            }
        });
        self.ports.fa.mark_buy_fire(&token.token, mark_fire);
        // 12. signal object
        let trend = build_factor_values_for_time_series(factors);
        let mut factors_obj = Map::new();
        factors_obj.insert("trendFactors".into(), trend.clone());
        let cards = match strategy_js.prop("cards") {
            JsVal::Null | JsVal::Undefined => None,
            v => Some(jsval_to_json(&v)),
        };
        let chain = if token.chain.is_empty() {
            "bsc".to_string()
        } else {
            token.chain.clone()
        };
        let mut signal = EngineSignal::new_buy(
            token.symbol.as_deref().unwrap_or(""),
            &token.token,
            &chain,
            latest_price,
            &strategy_name,
            Some(&strategy_id),
            Some(&strategy_name),
            cards,
            Value::Object(factors_obj),
            now,
        );
        // 13. save signal (non-resume)
        let mut signal_id: Option<String> = None;
        if !is_resume {
            if self.is_live() {
                self.start_native_balance_prefetch(token_address);
                self.prefetch_live_nonce();
            }
            let mut meta = Map::new();
            meta.insert("price".into(), serde_json::json!(latest_price));
            meta.insert(
                "strategyId".into(),
                match strategy_js.prop("id") {
                    JsVal::String(s) => Value::String(s),
                    _ => Value::Null,
                },
            );
            meta.insert("strategyName".into(), Value::String(strategy_name.clone()));
            let sg = strategy_js.prop("signalGate");
            if sg.is_plain_object() {
                let mut sgm = Map::new();
                sgm.insert("legId".into(), Value::String(strategy_id.clone()));
                sgm.insert(
                    "triggerNo".into(),
                    Value::from(self.sg_trigger_count(token_address, &strategy_id) + 1),
                );
                let max_triggers = match sg.prop("maxTriggers") {
                    JsVal::Null | JsVal::Undefined => JsVal::Number(1.0),
                    v => v,
                };
                sgm.insert("maxTriggers".into(), jsval_to_json(&max_triggers));
                let cd = sg.prop("triggerCooldownSec");
                if cd.js_truthy() {
                    sgm.insert("triggerCooldownSec".into(), jsval_to_json(&cd));
                }
                meta.insert("signalGate".into(), Value::Object(sgm));
            }
            if let Some(Value::Object(f)) = &signal.factors {
                for (k, v) in f {
                    meta.insert(k.clone(), v.clone());
                }
            }
            if let Some(lc) = self.token_lifecycle_meta(token_address) {
                meta.insert("tokenLifecycle".into(), lc);
            }
            if let Some(pt_cfg) = self.pattern_type_config.as_ref() {
                let pt_fr = factor_results_from_jsval(factors);
                let leg_cond = strategy_js.prop("conditionText").as_str().map(|s| s.to_string());
                if let Some(def) = pt_cfg.classify_for_leg(leg_cond.as_deref(), &pt_fr) {
                    meta.insert("patternType".into(), pt_cfg.metadata_json(def));
                }
            }
            let signal_row = TradeSignal::new_basic(
                self.ports.ids.uuid_v4(),
                &self.experiment_id,
                &token.token,
                signal.symbol.as_str(),
                &signal.chain,
                "BUY",
                "buy",
                serde_json::json!(signal.confidence),
                &signal.reason,
                Value::Object(meta),
                signal.timestamp_ms,
            );
            if self.is_live() {
                let id = self.enqueue_signal_insert(signal_row);
                signal_id = Some(id);
            } else {
                match self.save_virtual_signal(&signal_row) {
                    Ok((id, _row)) => signal_id = Some(id),
                    Err(e) => {
                        let msg = format!(
                            "信号保存失败 | {} {e}",
                            token.symbol.clone().unwrap_or_default()
                        );
                        self.log_error("BuyEval", &msg);
                        return TradeOutcome::fail(format!("信号保存失败: {e}"));
                    }
                }
            }
        }
        // 14. 强制因子门（配置驱动 gateLayerEnforcedGates；所有买信号统一过门）
        let t189_sbw_burst = false;
        if strategy_js.prop("signalGate").is_plain_object() && !is_resume {
            self.sg_record_trigger(token_address, &strategy_id, self.eval_now_ms());
        }
        let rules = self.enforced_gate_rules.clone();
        if !rules.is_empty() {
            match evaluate_enforced_gates(&rules, factors, signal_id.as_deref()) {
                Ok(out) => {
                    if let (Some(sid), Some(meta)) =
                        (signal_id.as_deref(), out.meta_update.as_ref())
                    {
                        self.queue_signal_metadata_write(sid, jsval_to_json(meta));
                    }
                    if let (Some(sid), Some(su)) =
                        (signal_id.as_deref(), out.status_update.as_ref())
                    {
                        self.update_signal_status(sid, "failed", Some(&jsval_to_json(su)), None);
                    }
                    let sym = token.symbol.clone().unwrap_or_default();
                    if out.pass {
                        self.log_info(
                            "EnforcedGates",
                            &format!("🧮 强制因子门 | {} 放行", sym),
                        );
                    } else {
                        let code = out.hit_code.clone().unwrap_or_default();
                        self.log_info(
                            "EnforcedGates",
                            &format!("🧮 强制因子门 | {} 拒 {}", sym, code),
                        );
                        return TradeOutcome::fail(
                            out.reason.unwrap_or_else(|| "因子门拒买".to_string()),
                        );
                    }
                }
                Err(e) => {
                    let msg = format!("因子门异常: {}", e);
                    self.log_error("EnforcedGates", &msg);
                    if let Some(sid) = signal_id.as_deref() {
                        let patch = serde_json::json!({
                            "message": format!("因子门异常: {}", e),
                            "reason": format!("因子门异常: {}", e),
                        });
                        self.update_signal_status(sid, "failed", Some(&patch), None);
                    }
                    return TradeOutcome::fail(format!("因子门异常: {}", e));
                }
            }
        }
        // 15-17. legacy preBuy / CD158 cheat / GMGN skipped (Gate 0 fields empty)
        // 18. manual buy lock recheck
        if self.manual_buy_locks.contains(token_address) {
            let msg = format!(
                "🚫 禁止买入拦截（检查窗内上锁，执行前收口） | {}{} {}",
                token
                    .symbol
                    .clone()
                    .unwrap_or_else(|| token.token.chars().take(10).collect()),
                if strategy_name.is_empty() {
                    String::new()
                } else {
                    format!("（策略={strategy_name}）")
                },
                token_address
            );
            self.log_warn("ManualBuyLock", &msg);
            if let Some(sid) = signal_id.as_deref() {
                let patch = serde_json::json!({
                    "message": "预检查通过但禁止买入锁定中（检查窗内上锁）",
                    "reason": "手动买入锁定中（禁止买入）",
                });
                self.update_signal_status(sid, "failed", Some(&patch), None);
            }
            return TradeOutcome::fail("手动买入锁定中（禁止买入）");
        }
        // 20. pass-path metadata write
        if let Some(sid) = signal_id.as_deref() {
            let mut meta = Map::new();
            let token_create_time = if token.created_at != 0.0 && token.created_at.is_finite() {
                Value::from(token.created_at.floor() as i64)
            } else {
                Value::Null
            };
            meta.insert("tokenCreateTime".into(), token_create_time);
            meta.insert("trendFactors".into(), trend.clone());
            meta.insert("narrativeCall".into(), Value::Null);
            meta.insert("narrativeLeaderCheck".into(), Value::Null);
            meta.insert("gmgnCheck".into(), Value::Null);
            meta.insert(
                "preBuyCheckFactors".into(),
                build_pre_buy_check_factor_values_skipped(),
            );
            let mut pbr = Map::new();
            pbr.insert("canBuy".into(), Value::Bool(true));
            pbr.insert("reason".into(), Value::String("跳过购买前检查".into()));
            pbr.insert("failedConditions".into(), Value::Null);
            meta.insert("preBuyCheckResult".into(), Value::Object(pbr));
            self.queue_signal_metadata_write(sid, Value::Object(meta));
        }
        // 21. execute
        let result = match self.process_signal(&signal, signal_id.as_deref()) {
            Ok(r) => r,
            Err(e) => TradeOutcome::fail(e),
        };
        // 22. success branch
        if result.success {
            let exec_price_usd = match result.price_usd {
                Some(p) if p != 0.0 && !p.is_nan() => p,
                _ => latest_price,
            };
            let now_fill = self.now_ms();
            let fa_state2 = self.ports.fa.token_snapshot(&token.token);
            let anchor_fill_price = self
                .execution_model
                .map(|m| m.anchor_fill_price)
                .unwrap_or(false);
            let fill_anchor_bnb = if anchor_fill_price {
                if let Some(pb) = result.price_bnb.filter(|v| v.is_finite() && *v > 0.0) {
                    pb
                } else if let (Some(fire), Some(exec), Some(sig)) =
                    (fire_price_bnb, Some(exec_price_usd), Some(latest_price))
                {
                    if fire > 0.0 && exec > 0.0 && sig > 0.0 {
                        fire * (exec / sig)
                    } else {
                        0.0
                    }
                } else {
                    0.0
                }
            } else {
                0.0
            };
            if was_bought {
                // 分卡加仓：加权平均成本更新锚（不重置首买时间/峰值/首买锚）
                let avg_usd = self
                    .get_holding(&token.token)
                    .map(|h| h.average_price.to_number())
                    .filter(|v| v.is_finite() && *v > 0.0);
                let bnb_per_usd = if anchor_fill_price && fill_anchor_bnb > 0.0 && exec_price_usd > 0.0 {
                    fill_anchor_bnb / exec_price_usd
                } else {
                    match (result.price_bnb, result.price_usd) {
                        (Some(pb), Some(pu)) if pb > 0.0 && pu > 0.0 => pb / pu,
                        _ => {
                            let pb = fire_price_bnb.unwrap_or_else(|| {
                                fa_state2
                                    .as_ref()
                                    .map(|s| s.current_price_bnb)
                                    .filter(|v| *v != 0.0 && !v.is_nan())
                                    .unwrap_or(0.0)
                            });
                            if pb > 0.0 && exec_price_usd > 0.0 {
                                pb / exec_price_usd
                            } else {
                                0.0
                            }
                        }
                    }
                };
                match avg_usd {
                    Some(avg_usd) => {
                        self.token_pool
                            .mark_as_added(&token.token, Some(&chain), avg_usd);
                        let avg_bnb = avg_usd * bnb_per_usd;
                        if avg_bnb.is_finite() && avg_bnb > 0.0 {
                            self.ports
                                .fa
                                .reprice_buy_state(&token.token, avg_bnb, avg_usd, now_fill);
                        } else {
                            self.log_warn(
                                "BuyEval",
                                "分卡加仓均价换算失败（无有效 bnb/usd 比），保持原锚",
                            );
                        }
                    }
                    None => {
                        self.log_warn("BuyEval", "分卡加仓无持仓均价，保持原锚");
                    }
                }
            } else {
                let buy_decision = BuyDecision {
                    buy_price: Some(exec_price_usd),
                    buy_time: Some(now_fill),
                };
                self.token_pool.mark_as_bought(
                    &token.token,
                    Some(&chain),
                    &buy_decision,
                    &*self.ports.clock,
                );
                let signal_anchor_bnb = fire_price_bnb.unwrap_or_else(|| {
                    fa_state2
                        .as_ref()
                        .map(|s| s.current_price_bnb)
                        .filter(|v| *v != 0.0 && !v.is_nan())
                        .unwrap_or(0.0)
                });
                let buy_price_bnb = if anchor_fill_price && fill_anchor_bnb > 0.0 {
                    fill_anchor_bnb
                } else {
                    signal_anchor_bnb
                };
                let executed_bnb = result
                    .price_bnb
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .or(if anchor_fill_price && fill_anchor_bnb > 0.0 {
                        Some(fill_anchor_bnb)
                    } else {
                        None
                    });
                let buy_state = crate::r#abstract::lifecycle::make_buy_state(
                    Some(buy_price_bnb),
                    Some(exec_price_usd),
                    Some(now_fill),
                    Some(signal.timestamp_ms),
                    executed_bnb,
                );
                self.ports
                    .fa
                    .set_buy_state(&token.token, &buy_state, now_fill);
                self.ports
                    .fa
                    .mark_bought_by_point_type(&token.token, None);
                let entry_rsi_life = match factors.prop("rsiLife") {
                    JsVal::Number(n) if n.is_finite() => Some(n),
                    _ => None,
                };
                let entry_drawdown = match factors.prop("drawdownFromHighest") {
                    JsVal::Number(n) if n.is_finite() => Some(n),
                    _ => None,
                };
                self.ports.fa.mark_entry_position_context(
                    &token.token,
                    entry_rsi_life,
                    entry_drawdown,
                );
                let activity_as_of = signal.timestamp_ms;
                self.ports
                    .fa
                    .mark_entry_activity(&token.token, activity_as_of);
                self.ports.fa.mark_entry_weak_zhuang(&token.token, false);
                if matches!(strategy_js.prop("buyPhase"), JsVal::String(ref s) if s == "repeat") {
                    self.ports.fa.mark_rebought(&token.token);
                }
            }
            // record execution count + lastExecuted (cooldown basis) for both first buy & add
            self.token_pool.record_strategy_execution(
                &token.token,
                Some(&chain),
                &strategy_id,
                None,
                &*self.ports.clock,
            );
            self.last_buy_fill_at.insert(token.token.clone(), now_fill);
            if !self.is_live() {
                let graduated = fa_state2.as_ref().map(|s| s.graduated).unwrap_or(false);
                if graduated && !self.graduation_sold_tokens.contains(&token.token) {
                    let funds = fa_state2.as_ref().map(|s| s.last_funds_bnb);
                    let _ = self.emit_graduation_sell(&token.token, funds);
                }
            }
            if let Some(bc) = self.burst_cooldown {
                let _ = bc;
                if t189_sbw_burst {
                    let own = self.own_wallet_addresses();
                    self.ports
                        .fa
                        .arm_burst_cooldown(token_address, self.now_ms(), &own);
                } else {
                    let msg = format!(
                        "⏭️ sbw 未确认 burst → 不 arm 承接冷盘 | {}（买点门链 sbw=none/缺席）",
                        token.symbol.clone().unwrap_or_default()
                    );
                    self.log_info("BurstCooldown", &msg);
                }
                if let Some(sid) = signal_id.as_deref() {
                    let patch = serde_json::json!({"burstCooldownArm": {"armed": t189_sbw_burst}});
                    self.update_signal_metadata(sid, &patch, None);
                }
            }
            if !was_bought {
                let _ = self.write_token_status(&token.token, "bought");
            }
            let amount = self.buy_amount_for_signal(&signal);
            let balance = self.current_balance();
            let price_str = jsnum::to_exponential(exec_price_usd, Some(&JsValue::Number(4.0)))
                .unwrap_or_else(|_| js_number_to_string(exec_price_usd));
            let cards_suffix = if self.cards_enabled {
                let n = match &signal.cards {
                    Some(v) => to_js_number(v),
                    None => 1.0,
                };
                format!("({}卡)", js_number_to_string(n))
            } else {
                String::new()
            };
            let msg = format!(
                "✅ 买入成功{} | {} price={} amount={}{} 余额={}",
                if self.is_live() { "(live)" } else { "" },
                token.symbol.clone().unwrap_or_default(),
                price_str,
                js_number_to_string(amount),
                cards_suffix,
                js_to_fixed(balance, 4)
            );
            self.log_info("BuyEval", &msg);
            return TradeOutcome::ok();
        }
        // 23. failure
        let reason = result
            .reason
            .or(result.message)
            .unwrap_or_else(|| "交易执行失败".to_string());
        TradeOutcome::fail(reason)
    }
}

/// `buildPreBuyCheckFactorValues({canBuy:true, checkReason:'跳过购买前检查'})`.
pub fn build_pre_buy_check_factor_values_skipped() -> Value {
    let mut m = Map::new();
    let mut ins = |k: &str, v: Value| {
        m.insert(k.to_string(), v);
    };
    ins("earlyTraderBlacklistCount", Value::from(0));
    ins("earlyTraderWhitelistCount", Value::from(0));
    ins("earlyTraderUniqueParticipants", Value::from(0));
    ins("earlyTraderBlacklistRatio", Value::from(0));
    ins("earlyTraderCanBuy", Value::Null);
    ins("earlyTradesChecked", Value::from(0));
    ins("earlyTradesCheckTimestamp", Value::Null);
    ins("earlyTradesCheckDuration", Value::Null);
    ins("earlyTradesCheckTime", Value::Null);
    ins("earlyTradesWindow", Value::Null);
    ins("earlyTradesExpectedFirstTime", Value::Null);
    ins("earlyTradesExpectedLastTime", Value::Null);
    ins("earlyTradesDataFirstTime", Value::Null);
    ins("earlyTradesDataLastTime", Value::Null);
    ins("earlyTradesDataCoverage", Value::from(0));
    ins("earlyTradesActualSpan", Value::from(0));
    ins("earlyTradesRateCalcWindow", Value::from(1));
    ins("earlyTradesNoInnerData", Value::from(0));
    ins("earlyTradesVolumePerMin", Value::from(0));
    ins("earlyTradesCountPerMin", Value::from(0));
    ins("earlyTradesWalletsPerMin", Value::from(0));
    ins("earlyTradesHighValuePerMin", Value::from(0));
    ins("earlyTradesTotalCount", Value::from(0));
    ins("earlyTradesVolume", Value::from(0));
    ins("earlyTradesUniqueWallets", Value::from(0));
    ins("earlyTradesHighValueCount", Value::from(0));
    ins("earlyTradesFilteredCount", Value::from(0));
    ins("earlyTradesFinalLiquidity", Value::Null);
    ins("earlyTradesDrawdownFromHighest", Value::Null);
    ins("earlyTradesNetBuyRatio", Value::Null);
    ins("earlyTradesNetBuyCovered", Value::from(0));
    ins("earlyTradesUniformBuyWallets", Value::from(0));
    ins("earlyTradesUniformBuyClusterN", Value::from(0));
    ins("earlyTradesUniformBuyClusterRatio", Value::from(0));
    ins("earlyTradesUniformBuyCovered", Value::from(0));
    ins("earlyTradesPerWallet", Value::from(0));
    ins("earlyTradesMaxWalletTrades", Value::from(0));
    ins("gmgnUserPct", Value::Null);
    ins("earlyTradesSniperHoldingPct", Value::from(0));
    ins("earlyTradesSniperWallets", Value::from(0));
    ins("earlyTradesSniperHolders", Value::from(0));
    ins("earlyTradesSniperCovered", Value::from(0));
    ins("earlyTradesTop1BuySharePct", Value::from(0));
    ins("earlyTradesTop1BuyBnb", Value::from(0));
    ins("earlyTradesBuyBnb", Value::from(0));
    ins("earlyTradesTop1BuyCovered", Value::from(0));
    ins("earlyTradesRouterPct", Value::from(0));
    ins("earlyTradesRouterCovered", Value::from(0));
    ins("earlyTradesRouterLowSideSeen", Value::Null);
    ins("earlyTradesRouterRejectCount", Value::Null);
    ins("walletTop3VolumeRatio", Value::from(0));
    ins("walletTop1VolumeRatio", Value::from(0));
    ins("walletTop3TradeRatio", Value::from(0));
    ins("walletTop1TradeRatio", Value::from(0));
    ins("walletDiversityIndex", Value::from(0));
    ins("oneShotBuyerRatio", Value::from(0));
    ins("maxBlockBuyRatio", Value::from(0));
    ins("maxBlockNumber", Value::Null);
    ins("maxBlockBuyAmount", Value::from(0));
    ins("walletLabelHasFresh", Value::from(0));
    ins("walletLabelProfitableRatio", Value::from(0));
    ins("walletLabelBuySellRatio", Value::from(0));
    ins("walletLabelMatchCount", Value::from(0));
    ins("walletLabelOnlyBuyRatio", Value::from(0));
    ins("creatorIsNotBadDevWallet", Value::Null);
    ins("drawdownFromHighest", Value::Null);
    ins("buyRound", Value::from(1));
    ins("lastPairReturnRate", Value::from(0));
    ins("platform", Value::Null);
    ins("strongTraderNetPositionRatio", Value::from(0));
    ins("strongTraderTotalBuyRatio", Value::from(0));
    ins("strongTraderTotalSellRatio", Value::from(0));
    ins("strongTraderWalletCount", Value::from(0));
    ins("strongTraderTradeCount", Value::from(0));
    ins("strongTraderSellIntensity", Value::from(0));
    ins("narrativeRating", Value::from(9));
    ins("narrativeCorpusLagSec", Value::Null);
    ins("earlyReturn", Value::Null);
    ins("narrativeLeaderHot", Value::from(0));
    ins("narrativeLeaderCount", Value::from(0));
    ins("narrativeLeaderMaxMultiple", Value::from(0));
    ins("gmgnIssuerTokenCount", Value::from(0));
    ins("gmgnBundlerWalletRatio", Value::from(0));
    ins("gmgnRiskCovered", Value::from(0));
    ins("gmgnVisitingCount", Value::from(0));
    ins("tweetAuthorType", Value::from(0));
    ins("dataCollectionRound", Value::from(0));
    ins("strictSameNameTokenCount", Value::from(0));
    ins("strictSameNameSearchCount", Value::from(0));
    ins("strictSameNameFilteredCount", Value::from(0));
    ins("strictSameNameMaxFDV", Value::from(0));
    Value::Object(m)
}

// LAT-8 live nonce prefetch: forwards to the primary trader adapter.
impl AbstractEngine {
    pub fn prefetch_live_nonce(&mut self) {
        if let Some(key) = self.primary_live_platform() {
            if let Some(trader) = self.live_traders.get_mut(&key) {
                trader.prefetch_pending_nonce();
            }
        }
    }
}
