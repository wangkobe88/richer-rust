//! M2-T5/T6/T7 production loop runtime: real buy path (T110, pointType, unified
//! v2 gate layer via M3 services, signal rows/metadata, execution), real sell
//! execution core (`_emitSellSignal`/`_forceSellAllRemaining`), and integration
//! with `BacktestExecution` + `ReplaySink` (WriteBuffer seam).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use richer_core::sell_debounce::{
    resolve_sell_leg_debounce, sell_debounce_bypass_trace, sell_debounce_fire_trace, FireInfo,
};
use richer_core::sell_confirm_debouncer::SellLegOpts;
use richer_engine::factor_adapter::{adapter_for_frame, adapter_for_frame_with_token_type, with_rsi_factors};
use richer_engine::ledger::sell_card_sizing;
use richer_engine::token_pool::PoolToken;
use richer_strategy::condition_evaluator::KnownKeys;
use richer_strategy::strategy::value::JsVal;
use richer_strategy::strategy::{EvalOptions, Strategy, StrategyEngine};
use richer_strategy::strategy::token_lifecycle::{
    compile_token_lifecycle_config, LifecycleSegmentBuilder, LifecycleSegment,
    TokenLifecycleConfig, TokenLifecycleTracker,
};
use richer_strategy::strategy::pattern_type::{
    compile_pattern_type_config, default_pattern_known_factor_keys as pattern_known_factor_keys,
    PatternTypeConfig,
};
use richer_strategy::FactorKeySet;
use serde_json::{json, Map, Value};

use crate::backtest_exec::{build_signal_row, BacktestExecution, ExecutionConfig};
use crate::backtest_io::{build_signal_status_update, decimal_from_f64};
use crate::config::{BacktestConfig, ParsedStopLoss};
use richer_engine::config::CardStagingConfig;
use crate::determinism::{Clock, ClockSite, IdGenerator};
use crate::init::BacktestStrategyBundle;
use crate::js_json::{self, JsonValue};
use crate::logging::LogLevel;
use crate::prebuy::{
    build_pre_buy_check_factor_values, default_pre_buy_check_metadata,
    default_pre_buy_check_projection,
};
use crate::pure::{stop_loss_hit, StopLossKind};
use crate::replay::{
    ForceSellOutcome, ForceSellRequest, HardExitKind, LoopFa, LoopRuntime, ReplayCtx, ReplayState,
};
use crate::engine_load::ReplayTick;
use crate::write_disabled::js_truthy_pub;
use richer_engine::r#abstract::gate_orchestrator::{evaluate_enforced_gates, EnforcedGateRule};
use richer_engine::r#abstract::lifecycle::{
    build_factor_values_for_time_series, jsval_to_json,
    pool_token_eligibility_jsval,
    pool_token_fsf_jsval,
};
use richer_engine::r#abstract::signals::TradeOutcome;
use richer_engine::r#abstract::hard_exit::{
    first_block_exit_strategy, is_stall_sell_leg, stop_loss_price_strategy, stop_loss_time_strategy,
};
use richer_fa::types::FactorMap;
use richer_analysis::engine_contract::stall_trigger_context;
use richer_engine::r#abstract::sell_gate_wrapper::SellGateWrapper;
use richer_engine::r#abstract::scans::burst_cooldown_desc;
use richer_engine::r#abstract::hard_exit::{
    burst_cooldown_strategy, first_block_exit_hit, no_buy_exit_hit, no_buy_exit_strategy,
    post_fill_rt_wave_exit_hit, post_fill_rt_wave_exit_strategy, post_fill_wash_exit_hit,
    post_fill_wash_exit_strategy, slam_no_cover_exit_hit, slam_no_cover_exit_strategy,
    HardExitView,
};
use richer_engine::r#abstract::lifecycle::factor_map_to_jsval;

struct CtxClock<'a> {
    clock: &'a dyn Clock,
    site: ClockSite,
}
impl richer_engine::traits::Clock for CtxClock<'_> {
    fn now_ms(&self) -> f64 {
        self.clock.now_ms(self.site).map(|v| v as f64).unwrap_or(0.0)
    }
}

fn extract_sell_gate(fsf: &JsVal) -> Option<Value> {
    let gl = fsf.prop("gateLayer");
    if !gl.js_truthy() {
        return None;
    }
    Some(jsval_to_json(&gl))
}

struct RuntimeHardView<'a> {
    fa: &'a mut dyn LoopFa,
    _state: &'a ReplayState,
}
impl HardExitView for RuntimeHardView<'_> {
    fn first_block_buyer_exit(&self, token: &str) -> Option<richer_fa::types::FirstBlockExit> {
        self.fa.get_first_block_buyer_exit(token)
    }
    fn clear_first_block_buyer_exit(&mut self, token: &str) {
        self.fa.clear_first_block_buyer_exit(token);
    }
    fn entry_premise(&self, token: &str) -> Option<richer_fa::types::EntryPremise> {
        self.fa.get_entry_premise(token)
    }
    fn post_fill_buy_stats(&self, token: &str) -> Option<richer_fa::types::PostFillBuyStats> {
        self.fa.get_post_fill_buy_stats(token, "default", 0.0)
    }
    fn post_fill_wash_stats(&self, token: &str) -> Option<richer_fa::types::PostFillWashStats> {
        self.fa.get_post_fill_wash_stats(token, "default", 0.0)
    }
    fn post_fill_rt_wave_stats(
        &self,
        token: &str,
        now_ms: Option<f64>,
    ) -> Option<richer_fa::types::PostFillRtWaveStats> {
        self.fa.get_post_fill_rt_wave_stats(token, "default", now_ms.unwrap_or(0.0))
    }
    fn slam_no_cover_exit(&self, token: &str, now_ms: f64) -> Option<richer_fa::types::SlamHit> {
        self.fa.get_slam_no_cover_exit(token, now_ms)
    }
}

fn jsval_to_serde(v: &JsVal) -> Value {
    jsval_to_json(v)
}

fn parse_block_number_value(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite() && *x > 0.0),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|x| x.is_finite() && *x > 0.0),
        _ => None,
    }
}

fn tick_block_number_from_value(v: &Value) -> Option<f64> {
    v.get("block_number").and_then(parse_block_number_value)
}

fn replay_tick_block_number(t: &ReplayTick) -> Option<f64> {
    if t.block_number.is_finite() && t.block_number > 0.0 {
        Some(t.block_number)
    } else {
        None
    }
}

/// Experiment-level tax filter check for backtest buy evaluation.
fn tax_filter_allows_factors(
    filter: Option<richer_core::tax_filter::TaxFilterConfig>,
    factors: &FactorMap,
) -> bool {
    match filter {
        None => true,
        Some(f) => {
            let trip = factors.get("taxRoundTripBps").and_then(|v| v.as_f64());
            f.allows(trip)
        }
    }
}

pub struct RuntimeInit {
    pub experiment_id: String,
    pub initial_balance: f64,
    pub trade_amount: f64,
    pub per_card_bnb: Option<f64>,
    pub card_staging: CardStagingConfig,
    pub write_normal_signals: bool,
    pub signal_gate_real: bool,
    pub ws_cfg_raw: Value,
    pub enforced_gate_rules: Vec<EnforcedGateRule>,
    pub factor_sell_filter: Option<Value>,
    pub stop_loss: ParsedStopLoss,
    pub sell_hard_exits_enabled: bool,
    pub burst_cooldown: bool,
    pub burst_cooldown_config: Option<richer_core::fa_shared_constants::BurstCooldownConfig>,
    pub stalled_sell_leg_scan_enabled: bool,
    pub stalled_scan_after_sec: f64,
    pub max_sell_debounce_ms: f64,
    pub cum_loss_lock_pct: Option<f64>,
    pub strategy_engine: StrategyEngine,
    pub buy_trigger_keys: Option<Vec<String>>,
    pub trigger_cheap_keys: Option<Vec<String>>,
    pub sg_excluded_ids: Option<Vec<String>>,
    /// 实验配置 `config.mlModel` 加载的外部模型（启用时买路径注入 mlEarlyScore）。
    pub ml_model: Option<Arc<richer_strategy::ml_score::LoadedModel>>,
    /// 实验级税率过滤（`config.taxFilter.maxRoundTripBps`；缺失/超线 fail-closed）。
    pub tax_filter: Option<richer_core::tax_filter::TaxFilterConfig>,
    /// 实验级执行价模型（`config.executionModel`）。
    pub execution_model: Option<richer_core::execution_model::ExecutionModelConfig>,
}

impl RuntimeInit {
    pub fn from_backtest(base: &BacktestConfig, bundle: &BacktestStrategyBundle) -> Result<Self, String> {
        let init_bal = base.initial_balance.js_to_number();
        let initial_balance = if init_bal.is_finite() { init_bal } else { 100.0 };
        let ws_cfg_raw = jsval_to_serde(&JsVal::from_json_value(&{
            let s = base.ws_cfg_raw.stringify();
            serde_json::from_str(&s).unwrap_or(Value::Object(Map::new()))
        }));
        let enforced_gate_rules =
            richer_engine::r#abstract::gate_orchestrator::parse_enforced_gates(&ws_cfg_raw)
                .map_err(|e| format!("gateLayerEnforcedGates 配置非法: {e}"))?;
        Ok(Self {
            experiment_id: base.experiment_id.clone().unwrap_or_default(),
            initial_balance,
            trade_amount: base.trade_amount,
            per_card_bnb: base.per_card_bnb,
            card_staging: base.card_staging,
            write_normal_signals: base.write_normal_signals,
            signal_gate_real: base.signal_gate_real,
            ws_cfg_raw,
            enforced_gate_rules,
            factor_sell_filter: base.factor_sell_filter.as_ref().map(|v| {
                serde_json::from_str(&v.stringify()).unwrap_or(Value::Null)
            }),
            stop_loss: base.stop_loss.clone(),
            sell_hard_exits_enabled: base.sell_hard_exits_enabled,
            burst_cooldown: bundle.burst_cooldown.is_some(),
            burst_cooldown_config: bundle.burst_cooldown.clone(),
            stalled_sell_leg_scan_enabled: bundle.stalled_sell_leg_scan_enabled,
            stalled_scan_after_sec: bundle.stalled_scan_after_sec,
            max_sell_debounce_ms: bundle.max_sell_debounce_ms,
            cum_loss_lock_pct: bundle.cum_loss_lock_pct,
            strategy_engine: build_engine_from_bundle(bundle)?,
            buy_trigger_keys: bundle.buy_trigger_keys.clone(),
            trigger_cheap_keys: bundle.trigger_cheap_keys.clone(),
            sg_excluded_ids: bundle.sg_excluded_ids.clone(),
            ml_model: base.ml_model.clone(),
            tax_filter: base.tax_filter,
            execution_model: base.execution_model,
        })
    }
}

/// 分卡联动：加仓容量/冷却检查（卖确认 pending 由调用方按各自 debouncer 补检）。
pub fn staging_add_buy_capacity(
    cfg: &CardStagingConfig,
    state: &ReplayState,
    token_address: &str,
    now_ms: f64,
) -> bool {
    if !cfg.enabled {
        return false;
    }
    let cards = state.token_cards.get(token_address).copied().unwrap_or(0.0);
    if cards <= 0.0 || cards >= cfg.max_cards {
        return false;
    }
    if state.selling_tokens.contains(token_address)
        || state.buying_tokens.contains(token_address)
    {
        return false;
    }
    let last = match state
        .last_buy_fill_at
        .get(token_address)
        .copied()
        .or_else(|| {
            state
                .get_pool_token(token_address, Some("bsc"))
                .and_then(|t| t.buy_time)
        }) {
        Some(v) if v.is_finite() => v,
        _ => return false,
    };
    now_ms - last >= cfg.buy_cooldown_ms
}

/// StrategyEngine has no Clone; rebuild an equivalent engine from the resolved
/// backtest strategy config (same assembled legs the bundle loaded).
fn build_engine_from_bundle(
    bundle: &crate::init::BacktestStrategyBundle,
) -> Result<StrategyEngine, String> {
    let legs = richer_engine::r#abstract::strategy_pack::assemble_backtest_strategy_array(
        &bundle.strategy_config,
    );
    let mut eng = StrategyEngine::new();
    eng.load_strategies(&legs, None, None, None)
        .map_err(|e| e.message().to_string())?;
    Ok(eng)
}

// ───────────────────────────── memory pull ticks ─────────────────────────────

pub fn js_json_to_jsval(v: &JsonValue) -> JsVal {
    match v {
        JsonValue::Null => JsVal::Null,
        JsonValue::Bool(b) => JsVal::Bool(*b),
        JsonValue::Number(n) => JsVal::Number(*n),
        JsonValue::String(s) => JsVal::String(s.clone()),
        JsonValue::Array(items) => JsVal::array(items.iter().map(js_json_to_jsval).collect()),
        JsonValue::Object(entries) => JsVal::object_from(
            entries
                .iter()
                .map(|(k, v)| (k.clone(), js_json_to_jsval(v)))
                .collect(),
        ),
        JsonValue::Raw(raw) => js_json::parse_json(raw)
            .map(|x| js_json_to_jsval(&x))
            .unwrap_or(JsVal::Undefined),
    }
}

fn lowercase_key(s: &str) -> std::borrow::Cow<'_, str> {
    if s.bytes().all(|b| b < 0x80 && !b.is_ascii_uppercase()) {
        std::borrow::Cow::Borrowed(s)
    } else {
        std::borrow::Cow::Owned(s.to_lowercase())
    }
}

fn tick_num_json(x: f64) -> JsonValue {
    if !x.is_finite() {
        JsonValue::Null
    } else if x == 0.0 {
        JsonValue::Number(0.0)
    } else {
        JsonValue::Number(x)
    }
}

fn tick_num_jsval(x: f64) -> JsVal {
    if !x.is_finite() {
        JsVal::Null
    } else if x == 0.0 {
        JsVal::Number(0.0)
    } else {
        JsVal::Number(x)
    }
}

fn replay_tick_block_time(t: &ReplayTick, synth: bool) -> Option<String> {
    if let Some(bt) = &t.block_time {
        return Some(bt.clone());
    }
    if synth {
        if let Ok(iso) = crate::time_iso::to_iso_string(t.timestamp) {
            return Some(iso);
        }
    }
    None
}

/// Direct `ReplayTick` -> `JsonValue` row (exact mirror of the historical
/// `to_json()` + optional `vt`/`block_time` insert + stringify/parse round-trip).
fn replay_tick_to_jsonvalue(t: &ReplayTick, synth_block_time: bool) -> JsonValue {
    let mut out: Vec<(String, JsonValue)> = Vec::with_capacity(18);
    out.push(("token_address".into(), JsonValue::String(t.token_address.clone())));
    out.push(("trade_type".into(), JsonValue::String(t.trade_type.clone())));
    out.push(("trader_address".into(), JsonValue::String(t.trader_address.clone())));
    out.push((
        "sender_address".into(),
        match &t.sender_address {
            Some(s) => JsonValue::String(s.clone()),
            None => JsonValue::Null,
        },
    ));
    out.push(("price_bnb".into(), tick_num_json(t.price_bnb)));
    out.push((
        "price_usd".into(),
        match t.price_usd {
            Some(x) => tick_num_json(x),
            None => JsonValue::Null,
        },
    ));
    out.push(("bnb_amount".into(), tick_num_json(t.bnb_amount)));
    out.push(("token_amount".into(), tick_num_json(t.token_amount)));
    out.push(("block_number".into(), js_json::from_serde_value(&t.block_number_raw)));
    out.push(("timestamp".into(), tick_num_json(t.timestamp)));
    out.push(("tx_hash".into(), JsonValue::String(t.tx_hash.clone())));
    out.push(("log_index".into(), js_json::from_serde_value(&t.log_index_raw)));
    out.push(("price_outlier".into(), js_json::from_serde_value(&t.price_outlier)));
    out.push(("platform".into(), JsonValue::String(t.platform.clone())));
    out.push((
        "quote_token".into(),
        match &t.quote_token {
            Some(s) => JsonValue::String(s.clone()),
            None => JsonValue::Null,
        },
    ));
    if let Some(vt) = t.vt {
        out.push(("vt".into(), tick_num_json(vt)));
    }
    if let Some(bt) = replay_tick_block_time(t, synth_block_time) {
        out.push(("block_time".into(), JsonValue::String(bt)));
    }
    JsonValue::Object(out)
}

/// Direct `ReplayTick` -> `JsVal` mirror of the tick_vals path
/// (`to_json()` + synth block_time + `JsVal::from_json_value`).
fn replay_tick_to_jsval(t: &ReplayTick, synth_block_time: bool) -> JsVal {
    let mut out: Vec<(String, JsVal)> = Vec::with_capacity(18);
    out.push(("token_address".into(), JsVal::String(t.token_address.clone())));
    out.push(("trade_type".into(), JsVal::String(t.trade_type.clone())));
    out.push(("trader_address".into(), JsVal::String(t.trader_address.clone())));
    out.push((
        "sender_address".into(),
        match &t.sender_address {
            Some(s) => JsVal::String(s.clone()),
            None => JsVal::Null,
        },
    ));
    out.push(("price_bnb".into(), tick_num_jsval(t.price_bnb)));
    out.push((
        "price_usd".into(),
        match t.price_usd {
            Some(x) => tick_num_jsval(x),
            None => JsVal::Null,
        },
    ));
    out.push(("bnb_amount".into(), tick_num_jsval(t.bnb_amount)));
    out.push(("token_amount".into(), tick_num_jsval(t.token_amount)));
    out.push(("block_number".into(), JsVal::from_json_value(&t.block_number_raw)));
    out.push(("timestamp".into(), tick_num_jsval(t.timestamp)));
    out.push(("tx_hash".into(), JsVal::String(t.tx_hash.clone())));
    out.push(("log_index".into(), JsVal::from_json_value(&t.log_index_raw)));
    out.push(("price_outlier".into(), JsVal::from_json_value(&t.price_outlier)));
    out.push(("platform".into(), JsVal::String(t.platform.clone())));
    out.push((
        "quote_token".into(),
        match &t.quote_token {
            Some(s) => JsVal::String(s.clone()),
            None => JsVal::Null,
        },
    ));
    if let Some(vt) = t.vt {
        out.push(("vt".into(), tick_num_jsval(vt)));
    }
    if let Some(bt) = replay_tick_block_time(t, synth_block_time) {
        out.push(("block_time".into(), JsVal::String(bt)));
    }
    JsVal::object_from(out)
}

fn build_pull_index(ticks: &[ReplayTick]) -> Vec<(String, Vec<JsonValue>)> {
    let mut out: Vec<(String, Vec<JsonValue>)> = Vec::new();
    let mut pos: HashMap<String, usize> = HashMap::new();
    for t in ticks {
        let jv = replay_tick_to_jsonvalue(t, false);
        let key = lowercase_key(&t.token_address).into_owned();
        if let Some(&idx) = pos.get(&key) {
            out[idx].1.push(jv);
        } else {
            let idx = out.len();
            pos.insert(key.clone(), idx);
            out.push((key, vec![jv]));
        }
    }
    out
}

// ───────────────────────────── runtime ─────────────────────────────

#[derive(Clone)]
struct EligTokenCache {
    pairs: usize,
    execs: Vec<(String, u64, Option<u64>)>,
    js: JsVal,
}

pub struct BacktestRuntime {
    pub init: RuntimeInit,
    pub exec: BacktestExecution,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdGenerator>,
    pub cards_enabled: bool,
    pub per_card_bnb: f64,
    fsf: SellGateWrapper,
    trigger_counts: HashMap<String, HashMap<String, u64>>,
    trigger_last_at: HashMap<String, HashMap<String, f64>>,
    /// Precomputed `FactorKeySet` for `init.trigger_cheap_keys` (avoids rebuilding
    /// a ~108-key HashSet on every buy fire in `run_buy_evaluation`).
    cheap_key_set: Option<FactorKeySet>,
    /// Same key set plus `tokenType` (生命周期分类开启时 cheap 预筛也能按当前
    /// tokenType 直接否决不匹配的买腿，避免把大量 fire 放进完整触发构建)。
    cheap_key_set_with_token_type: Option<FactorKeySet>,
    pub buy_eval_count: u64,
    /// Cached minimal eligibility token-data JsVal (`pool_token_eligibility_jsval`)
    /// keyed by token: rebuilt only when completed_pairs / strategy_executions
    /// change. The shared empty object covers the common no-executions case.
    elig_empty_js: std::cell::RefCell<Option<JsVal>>,
    elig_cache: std::cell::RefCell<HashMap<String, EligTokenCache>>,
    pub buy_skipped_cheap: u64,
    pub buy_signal_rows: u64,
    /// 代币生命周期分类（类别定义来自 config/token-lifecycle/default.json；
    /// 实验 config.tokenLifecycle 只作开关；None=关闭）。
    lifecycle_config: Option<TokenLifecycleConfig>,
    lifecycle_tracker: TokenLifecycleTracker,
    lifecycle_segments: LifecycleSegmentBuilder,
    lifecycle_last: HashMap<String, (i64, f64)>,
    lifecycle_run_id: Option<i64>,
    /// 已闭合但尚未批量落库的生命周期段（避免逐区块逐 token 同步 HTTP 写库）。
    lifecycle_pending: Vec<LifecycleSegment>,
    /// 生命周期表达式引用的因子键并集（持仓期逐块推进只物化这些键）。
    lifecycle_needed_keys: Vec<String>,
    /// 所有策略 id（`do_evaluate_buy_path` 初始化 strategy_executions 用；预计算避免每次分配）。
    strategy_ids: Vec<String>,
    /// 点位模式类型配置（`config/pattern-types/default.json` 解析产物；None=不产出 patternType 元数据）。
    pattern_type_config: Option<PatternTypeConfig>,
    /// 执行价模型：token → 按链上顺序的 tick 价格点（仅 executionModel 启用时构建）。
    exec_ticks: HashMap<String, Vec<richer_core::execution_model::ExecutionTickPoint>>,
}

/// 生命周期段落库批大小（PostgREST 一次 upsert 的段数上限）。
const LIFECYCLE_FLUSH_ROWS: usize = 200;

impl BacktestRuntime {
    pub fn new(
        init: RuntimeInit,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> Result<Self, String> {
        let cards_enabled = init.per_card_bnb.is_some();
        let per_card_bnb = init.per_card_bnb.unwrap_or(0.0);
        let exec = BacktestExecution::new(
            ExecutionConfig {
                experiment_id: init.experiment_id.clone(),
                initial_balance: decimal_from_f64(init.initial_balance),
                cards_enabled,
                per_card_bnb,
                trade_amount: init.trade_amount,
            },
            clock.clone(),
            ids.clone(),
        )?;
        let cheap_key_set = init
            .trigger_cheap_keys
            .as_ref()
            .map(|keys| FactorKeySet::from_strings(keys.iter().cloned()));
        let mut fsf = SellGateWrapper::new();
        let raw_cfg_js = init
            .factor_sell_filter
            .as_ref()
            .map(JsVal::from_json_value);
        let fsf_logs = fsf
            .init(raw_cfg_js.as_ref(), &init.experiment_id)
            .map_err(|e| format!("因子卖出过滤配置非法: {}", e.message))?;
        let mut init = init;
        init.factor_sell_filter = None;
        let _ = fsf_logs;
        let strategy_ids: Vec<String> = init
            .strategy_engine
            .strategies()
            .iter()
            .map(|s| s.id.js_to_string())
            .collect();
        Ok(Self {
            init,
            exec,
            clock,
            ids,
            cards_enabled,
            per_card_bnb,
            fsf,
            trigger_counts: HashMap::new(),
            trigger_last_at: HashMap::new(),
            cheap_key_set,
            cheap_key_set_with_token_type: None,
            buy_eval_count: 0,
            elig_empty_js: std::cell::RefCell::new(None),
            elig_cache: std::cell::RefCell::new(HashMap::new()),
            buy_skipped_cheap: 0,
            buy_signal_rows: 0,
            lifecycle_config: None,
            lifecycle_tracker: TokenLifecycleTracker::default(),
            lifecycle_segments: LifecycleSegmentBuilder::default(),
            lifecycle_last: HashMap::new(),
            lifecycle_run_id: None,
            lifecycle_pending: Vec::new(),
            lifecycle_needed_keys: Vec::new(),
            strategy_ids,
            pattern_type_config: None,
            exec_ticks: HashMap::new(),
        })
    }

    /// 装载代币生命周期分类配置（调用方按实验开关 + 默认
    /// `config/token-lifecycle/default.json` 解析后传入）；未知因子或
    /// 点位判据引用未定义类别时启动 fail-fast。
    /// 注入代币级实际扣费率（lowercase addr → (buyRate, sellRate)），回测成交按此扣费。
    pub fn set_token_tax_fees(&mut self, fees: std::collections::HashMap<String, (f64, f64)>) {
        self.exec.set_token_tax_fees(fees);
    }

    /// 执行价模型：预索引每笔 token 的 tick 价格（按链上真序），供 next-block 成交查价。
    pub fn set_execution_ticks(&mut self, ticks: &[crate::engine_load::ReplayTick]) {
        if self.init.execution_model.is_none() {
            return;
        }
        let mut filters: HashMap<String, richer_core::execution_model::ExecutionPriceFilter> =
            HashMap::new();
        let mut map: HashMap<String, Vec<richer_core::execution_model::ExecutionTickPoint>> =
            HashMap::new();
        for t in ticks {
            if !(t.block_number.is_finite() && t.block_number > 0.0 && t.price_bnb > 0.0) {
                continue;
            }
            let ok = filters
                .entry(t.token_address.clone())
                .or_default()
                .accept(t.price_bnb);
            if !ok {
                continue;
            }
            map.entry(t.token_address.clone()).or_default().push(
                richer_core::execution_model::ExecutionTickPoint {
                    block: t.block_number,
                    price_bnb: t.price_bnb,
                    price_usd: t.price_usd.filter(|v| v.is_finite() && *v > 0.0),
                },
            );
        }
        self.exec_ticks = map;
    }

    /// 执行价模型：以触发 tick 所在区块为锚，取同 token 后续区块首笔 tick 价格
    /// （`delayBlocks` 缺省 1），再叠加买卖不利冲击 bps；无后续可成交 tick 或
    /// 触发区块缺失时回落信号价 + 冲击 bps（真实挂单仍会对曲线成交）。
    fn execution_fill_price(
        &self,
        token_address: &str,
        trigger_block: Option<f64>,
        is_buy: bool,
        raw_price_usd: f64,
        raw_price_bnb: f64,
    ) -> (f64, f64) {
        let points = self.exec_ticks.get(token_address).map(|v| v.as_slice());
        richer_core::execution_model::resolve_execution_fill(
            points,
            trigger_block,
            self.init.execution_model,
            is_buy,
            raw_price_usd,
            raw_price_bnb,
        )
    }

    pub fn set_token_lifecycle_config(&mut self, raw: &Value) -> Result<(), String> {
        let known_keys: HashSet<String> = richer_strategy::FactorKeySets::baseline()
            .fa
            .iter()
            .filter_map(|v| match v {
                richer_strategy::js_value::JsValue::String(s) => Some(s.to_string()),
                _ => None,
            })
            .collect();
        let cfg = compile_token_lifecycle_config(raw, Some(&known_keys))?;
        self.lifecycle_config = cfg;
        self.lifecycle_tracker = TokenLifecycleTracker::default();
        self.lifecycle_segments = LifecycleSegmentBuilder::default();
        self.lifecycle_last.clear();
        self.lifecycle_run_id = None;
        self.lifecycle_pending.clear();
        // 生命周期分类表达式引用的因子键必须并进 buy 触发因子子集（触发条件里的
        // tokenType 由分类器产出；若因子子集不含这些键，分类会因缺键恒落 fallback）。
        if let Some(c) = self.lifecycle_config.as_ref() {
            let mut lc_keys: Vec<String> = c
                .classes
                .iter()
                .flat_map(|cl| cl.refs.iter().cloned())
                .collect();
            lc_keys.sort();
            lc_keys.dedup();
            self.lifecycle_needed_keys = lc_keys.clone();
            match self.init.buy_trigger_keys.as_mut() {
                Some(keys) => {
                    for k in lc_keys {
                        if !keys.iter().any(|x| x == &k) {
                            keys.push(k);
                        }
                    }
                }
                None => {
                    self.init.buy_trigger_keys = Some(lc_keys);
                }
            }
        } else {
            self.lifecycle_needed_keys.clear();
        }
        self.cheap_key_set_with_token_type = if self.lifecycle_config.is_some() {
            self.init.trigger_cheap_keys.as_ref().map(|cheap| {
                let mut set = FactorKeySet::from_strings(cheap.iter().cloned());
                set.insert_str("tokenType");
                set
            })
        } else {
            None
        };
        Ok(())
    }

    /// 装载点位模式类型定义（`config/pattern-types/default.json`）；未知因子/非法表达式 fail-fast。
    pub fn set_pattern_type_config(&mut self, raw: &Value) -> Result<(), String> {
        let known = pattern_known_factor_keys();
        self.pattern_type_config = Some(compile_pattern_type_config(raw, Some(&known))?);
        Ok(())
    }

    pub fn token_lifecycle_meta(&self, token: &str) -> Option<Value> {
        self.lifecycle_tracker.metadata_for(token)
    }

    /// 批量落库一批已闭合生命周期段（每批 ≤ LIFECYCLE_FLUSH_ROWS；失败只告警不阻断）。
    fn persist_lifecycle_batch(&mut self, segs: &[LifecycleSegment], ctx: &mut ReplayCtx) {
        if segs.is_empty() {
            return;
        }
        let Some(cfg) = self.lifecycle_config.as_ref() else {
            return;
        };
        if self.lifecycle_run_id.is_none() {
            match ctx.sink.ensure_lifecycle_run(
                &self.init.experiment_id,
                &cfg.version,
                &cfg.definitions_json(),
                "engine",
            ) {
                Ok(id) => self.lifecycle_run_id = Some(id),
                Err(e) => {
                    ctx.logger.log(
                        LogLevel::Warn,
                        Some(&self.init.experiment_id),
                        "TokenLifecycle",
                        &format!("生命周期分类 run 初始化失败（不阻断回测）: {e}"),
                    );
                    return;
                }
            }
        }
        let run_id = self.lifecycle_run_id.unwrap_or(-1);
        if run_id < 0 {
            return;
        }
        for chunk in segs.chunks(LIFECYCLE_FLUSH_ROWS) {
            let rows: Vec<Value> = chunk
                .iter()
                .map(|s| lifecycle_segment_row(run_id, s))
                .collect();
            if let Err(e) = ctx.sink.upsert_lifecycle_segments(run_id, &rows) {
                ctx.logger.log(
                    LogLevel::Warn,
                    Some(&self.init.experiment_id),
                    "TokenLifecycle",
                    &format!("生命周期分类段落库失败（不阻断回测）: {e}"),
                );
            }
        }
    }



    /// 全局可交易类别进入时长门槛（`tokenLifecycle.minTradableAgeSec`）：
    /// 当前类型属于买腿引用集合且连续进入时长不足 → 阻止买入（不写信号、不耗触发）。
    fn lifecycle_tradable_age_too_young(
        &self,
        token: &str,
        token_type: &str,
        now_ms: f64,
    ) -> bool {
        let Some(cfg) = self.lifecycle_config.as_ref() else {
            return false;
        };
        if cfg.min_tradable_age_sec <= 0.0 {
            return false;
        }
        let is_tradable = self
            .lifecycle_tracker
            .tradable_types
            .as_ref()
            .map(|s| s.contains(token_type))
            .unwrap_or(false);
        if !is_tradable {
            return false;
        }
        let age = self
            .lifecycle_tracker
            .tradable_age_ms(token, now_ms.round() as i64)
            .unwrap_or(0);
        age < (cfg.min_tradable_age_sec * 1000.0).ceil() as i64
    }

    /// 懒推进生命周期分类：只有到达买入评估/需要点位的 token 才计算 tokenType
    /// （代币类别就是一个因子；无买入交易的票不再逐 tick/逐区块生成）。
    fn ensure_lifecycle_for_eval(
        &mut self,
        factors: &richer_strategy::FactorResults,
        token: &str,
    ) {
        let Some(cfg) = self.lifecycle_config.as_ref() else {
            return;
        };
        if self.lifecycle_tracker.tradable_types.is_none() {
            let ids = self.init.strategy_engine.buy_token_type_ids();
            self.lifecycle_tracker.set_tradable_types(ids);
        }
        let Some((block, ts)) = self.lifecycle_last.get(token).copied() else {
            return;
        };
        if block <= 0 {
            return;
        }
        if let Some(st) = self.lifecycle_tracker.get(token) {
            if block <= st.last_block {
                return;
            }
        }
        let (tracker, segments, pending) = (
            &mut self.lifecycle_tracker,
            &mut self.lifecycle_segments,
            &mut self.lifecycle_pending,
        );
        let st = tracker.observe_ref_at(token, cfg, block, ts.round() as i64, factors);
        segments.observe(token, block, ts.round() as i64, st);
        let completed = segments.take_completed();
        pending.extend(completed);
    }

    /// 复现 `do_evaluate_buy_path` 第 1 步：token 的 strategy_executions 为空时初始化
    /// （与完整评估路径逐字同序，供被预筛跳过的 fire 保持状态一致）。
    fn ensure_strategy_executions(&self, state: &mut ReplayState, token_address: &str) {
        let empty = state
            .get_pool_token(token_address, Some("bsc"))
            .map(|t| t.strategy_executions.is_empty())
            .unwrap_or(false);
        if empty {
            state
                .token_pool
                .init_strategy_executions(token_address, Some("bsc"), &self.strategy_ids);
        }
    }

    /// 取当前 token 的生命周期 tokenType（懒推进分类后用当前因子结果返回）。
    fn lifecycle_token_type_for_eval(
        &mut self,
        factors: &richer_strategy::FactorResults,
        token: &str,
    ) -> Option<String> {
        if self.lifecycle_config.is_none() {
            return None;
        }
        self.ensure_lifecycle_for_eval(factors, token);
        self.lifecycle_tracker
            .get(token)
            .map(|s| s.token_type.clone())
    }

    fn eligibility_token_jsval(&self, token_address: &str, token: &PoolToken) -> JsVal {
        let pairs = token.completed_pairs.len();
        let n_exec = token.strategy_executions.len();
        if n_exec == 0 && pairs == 0 {
            let mut empty = self.elig_empty_js.borrow_mut();
            if empty.is_none() {
                *empty = Some(pool_token_eligibility_jsval(token));
            }
            if let Some(v) = empty.as_ref() {
                return v.clone();
            }
        }
        {
            let cache = self.elig_cache.borrow();
            if let Some(c) = cache.get(token_address) {
                if c.pairs == pairs
                    && c.execs.len() == n_exec
                    && c.execs.iter().zip(token.strategy_executions.iter()).all(
                        |((id, count, last), (k, ex))| {
                            id == k
                                && *count == ex.count
                                && *last == ex.last_executed.map(f64::to_bits)
                        },
                    )
                {
                    return c.js.clone();
                }
            }
        }
        let js = pool_token_eligibility_jsval(token);
        let execs = token
            .strategy_executions
            .iter()
            .map(|(k, ex)| (k.clone(), ex.count, ex.last_executed.map(f64::to_bits)))
            .collect();
        self.elig_cache.borrow_mut().insert(
            token_address.to_string(),
            EligTokenCache {
                pairs,
                execs,
                js: js.clone(),
            },
        );
        js
    }

    #[allow(dead_code)]
    fn all_strategies_jsval(&self) -> Vec<JsVal> {
        self.init
            .strategy_engine
            .strategies()
            .iter()
            .map(|s| JsVal::from_json_value(&s.to_fixture_json()))
            .collect()
    }

    fn signal_gate_excluded_ids(&self, token_address: &str, now_ms: f64) -> Option<Vec<String>> {
        // Hot path (called on every buy fire): bail out on the trigger-count map
        // BEFORE touching any leg metadata, and read normalized SignalGate fields
        // straight from the loaded strategies instead of converting all strategies
        // to JsVal (to_fixture_json) on every call.
        let counts = self.trigger_counts.get(token_address)?;
        if counts.is_empty() {
            return None;
        }
        let last_at = self.trigger_last_at.get(token_address);
        let mut out = Vec::new();
        for s in self.init.strategy_engine.strategies() {
            let sg = match &s.signal_gate {
                Some(sg) => sg,
                None => continue,
            };
            let id = match &s.id {
                JsVal::String(id) => id,
                _ => continue,
            };
            let count = counts.get(id.as_str()).copied().unwrap_or(0) as f64;
            if count >= sg.max_triggers {
                out.push(id.clone());
                continue;
            }
            let cd_sec = sg.trigger_cooldown_sec;
            if cd_sec.is_finite() && cd_sec > 0.0 && now_ms.is_finite() {
                if let Some(last) = last_at.and_then(|m| m.get(id.as_str())) {
                    if now_ms - *last < cd_sec * 1000.0 {
                        out.push(id.clone());
                    }
                }
            }
        }
        if out.is_empty() {
            None
        } else {
            Some(out)
        }
    }

    fn trigger_count(&self, token: &str, leg_id: &str) -> u64 {
        self.trigger_counts
            .get(token)
            .and_then(|m| m.get(leg_id))
            .copied()
            .unwrap_or(0)
    }

    fn record_trigger(&mut self, token: &str, leg_id: &str, now_ms: f64) {
        let c = self
            .trigger_counts
            .entry(token.to_string())
            .or_default()
            .entry(leg_id.to_string())
            .or_insert(0);
        *c += 1;
        self.trigger_last_at
            .entry(token.to_string())
            .or_default()
            .insert(leg_id.to_string(), now_ms);
    }

    fn sync_state_from_exec(&self, state: &mut ReplayState) {
        state.cash = self.exec.current_balance().to_number();
        state.cash_decimal = Some(self.exec.current_balance().value_of());
        state.total_value_decimal = Some(self.exec.total_value().value_of());
        let positions = self.exec.positions();
        let mut new_holdings = indexmap::IndexMap::new();
        for (addr, amount, avg_price) in positions {
            let token = state.get_pool_token(&addr, Some("bsc")).cloned();
            let symbol = token
                .as_ref()
                .and_then(|t| t.symbol.clone())
                .unwrap_or_default();
            let buy_time = token.as_ref().and_then(|t| t.buy_time);
            new_holdings.insert(
                addr.clone(),
                crate::replay::Holding {
                    token_address: addr,
                    token_symbol: symbol,
                    amount: amount.to_number(),
                    entry_price: avg_price.to_number(),
                    buy_time,
                },
            );
        }
        state.holdings = new_holdings;
    }

    /// `_evaluateBuyPath` implementation (non-resume path + core resume).
    fn evaluate_buy_path(
        &mut self,
        token_address: &str,
        token: &PoolToken,
        factors: &FactorMap,
        tick: Option<&Value>,
        now_ts: f64,
        trigger_only: bool,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) {
        if state.buying_tokens.contains(token_address) {
            return;
        }
        if !tax_filter_allows_factors(self.init.tax_filter, factors) {
            return;
        }
        if state.token_blacklist.contains(token_address)
            || state.token_locks.contains(token_address)
        {
            return;
        }
        if let Some(until) = state.reentry_cooldowns.get(token_address) {
            if now_ts < *until {
                return;
            }
        }
        if let Some(lock) = self.init.cum_loss_lock_pct {
            let total = state.cum_loss_totals.get(token_address).copied().unwrap_or(0.0);
            if total <= lock {
                return;
            }
        }
        if self.init.card_staging.enabled && token.status == "bought" {
            if !staging_add_buy_capacity(&self.init.card_staging, state, token_address, now_ts)
                || ctx.sell_confirm_debouncer.pending_strategy_id(token_address).is_some()
            {
                return;
            }
        }
        state.buying_tokens.insert(token_address.to_string());
        let _ = self.do_evaluate_buy_path(token_address, token, factors, tick, now_ts, trigger_only, ctx, state);
        state.buying_tokens.shift_remove(token_address);
        ctx.fa.clear_buy_fire(token_address);
    }

    #[allow(clippy::too_many_arguments)]
    fn do_evaluate_buy_path(
        &mut self,
        token_address: &str,
        token: &PoolToken,
        factors: &FactorMap,
        tick: Option<&Value>,
        now_ts: f64,
        trigger_only: bool,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) -> Result<(), String> {
        // 1. init strategy executions when empty
        self.ensure_strategy_executions(state, token_address);
        // 2. exclude ids
        let mut excl: Vec<String> = Vec::new();
        if self.init.signal_gate_real {
            if let Some(ids) = self.signal_gate_excluded_ids(token_address, now_ts) {
                excl.extend(ids);
            }
        } else if let Some(ids) = &self.init.sg_excluded_ids {
            excl.extend(ids.iter().cloned());
        }
        let opts = if excl.is_empty() {
            None
        } else {
            Some(EvalOptions::with_exclude_ids(excl.clone()))
        };

        // 3. strategy eval (fresh adapter frame + 当前生命周期 tokenType 因子)
        let rsi_snapshot = ctx.fa.rsi_factors(token_address);
        let mut factor_results = with_rsi_factors(adapter_for_frame(factors), rsi_snapshot.as_ref());
        let lifecycle_token_type = self.lifecycle_token_type_for_eval(&factor_results, token_address);
        // 生命周期累计可交易类别时长（秒，as-of；买腿条件可引用 tradableTotalSec）
        let tradable_total_sec = self
            .lifecycle_tracker
            .tradable_total_ms(token_address, now_ts.round() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let tradable_age_sec = self
            .lifecycle_tracker
            .tradable_age_ms(token_address, now_ts.round() as i64)
            .map(|ms| ms as f64 / 1000.0);
        factor_results = factor_results.with_extra_numbers([
            (
                richer_core::synthetic::TRADABLE_TOTAL_SEC_KEY,
                tradable_total_sec,
            ),
            (
                richer_core::synthetic::TRADABLE_AGE_SEC_KEY,
                tradable_age_sec,
            ),
        ]);
        if let Some(tt) = lifecycle_token_type.as_deref() {
            if self.lifecycle_tradable_age_too_young(token_address, tt, now_ts) {
                return Ok(());
            }
            factor_results = factor_results.with_token_type(tt);
        }
        if let Some(lm) = self.init.ml_model.as_deref() {
            factor_results = richer_strategy::ml_score::inject(&factor_results, &lm.model);
        }
        let was_bought = token.status == "bought";
        let strategy: Strategy = {
            let token_js = self.eligibility_token_jsval(token_address, token);
            match self.init.strategy_engine.evaluate(
                &factor_results,
                now_ts,
                Some(&token_js),
                Some("buy"),
                opts.as_ref(),
            ) {
                Ok(Some(s)) => s.clone(),
                Ok(None) => return Ok(()),
                Err(e) => {
                    ctx.logger.log(
                        LogLevel::Error,
                        Some(&self.init.experiment_id),
                        "BuyEval",
                        &format!("买入策略评估失败: {}", e.message()),
                    );
                    return Ok(());
                }
            }
        };
        if self.init.card_staging.enabled {
            let cur_cards = state.token_cards.get(token_address).copied().unwrap_or(0.0);
            let leg_cards = match strategy.to_fixture_json().get("cards") {
                Some(Value::Number(n)) => n.as_f64().filter(|v| v.is_finite() && *v > 0.0).unwrap_or(1.0),
                _ => 1.0,
            };
            if cur_cards + leg_cards > self.init.card_staging.max_cards + 1e-9 {
                ctx.logger.log(
                    LogLevel::Warn,
                    Some(&self.init.experiment_id),
                    "BuyEval",
                    &format!(
                        "分卡仓位上限：本次买入将超过 maxCards（当前 {} 卡 + 本腿 {} 卡 > {}）| {}",
                        cur_cards,
                        leg_cards,
                        self.init.card_staging.max_cards,
                        token.symbol.clone().unwrap_or_default()
                    ),
                );
                return Ok(());
            }
        }

        // 4. triggerOnly full rebuild
        let mut factor_results_current = factor_results;
        let mut factors_current_owned: Option<FactorMap> = None;
        if trigger_only {
            if let Some(full) = ctx.fa.build_factor_map(token_address, now_ts) {
                let full_fr = with_rsi_factors(adapter_for_frame(&full), rsi_snapshot.as_ref())
                    .with_extra_numbers([
                        (
                            richer_core::synthetic::TRADABLE_TOTAL_SEC_KEY,
                            tradable_total_sec,
                        ),
                        (
                            richer_core::synthetic::TRADABLE_AGE_SEC_KEY,
                            tradable_age_sec,
                        ),
                    ]);
                factor_results_current = match lifecycle_token_type.as_deref() {
                    Some(tt) => full_fr.with_token_type(tt),
                    None => full_fr,
                };
                if let Some(lm) = self.init.ml_model.as_deref() {
                    factor_results_current = richer_strategy::ml_score::inject(
                        &factor_results_current,
                        &lm.model,
                    );
                }
                factors_current_owned = Some(full);
            }
        }
        let factors_ref: &FactorMap = factors_current_owned.as_ref().unwrap_or(factors);

        // 6. log
        let price = factor_field_number(factors_ref, "currentPrice").unwrap_or(0.0);
        let strat_name = strategy.name.js_to_string();
        ctx.logger.log(
            LogLevel::Info,
            Some(&self.init.experiment_id),
            "BuyEval",
            &format!("触发买入策略(回放): {} | price={:.4e}", strat_name, price),
        );

        // 8. T110 throttle
        let trade_count = factor_field_number(factors_ref, "tradeCount");
        let admission = ctx.buy_signal_throttle.admit(token_address, now_ts, trade_count);
        if !admission.ok {
            return Ok(());
        }

        // 9. price
        let latest_price = price;
        if !(latest_price > 0.0) {
            return Ok(());
        }
        // 10. mark buy fire
        let fire_price_bnb = factor_field_number(factors_ref, "currentPriceBnb").unwrap_or(0.0);
        ctx.fa.mark_buy_fire(token_address, fire_price_bnb);
        let trigger_block = tick.and_then(tick_block_number_from_value);
        let (exec_price_usd, exec_price_bnb) = self.execution_fill_price(
            token_address,
            trigger_block,
            true,
            latest_price,
            fire_price_bnb,
        );
        let anchor_fill_price = self
            .init
            .execution_model
            .map(|m| m.anchor_fill_price)
            .unwrap_or(false);

        // 12. signal construction / insert
        // 合成因子（tokenType + RSI 系列）进入信号因子快照/trendFactors，信号卡才能展示实际分类与 RSI 值
        let factors_val = richer_engine::factor_adapter::inject_synthetic_into_jsval(
            &factor_map_to_jsval(factors_ref),
            lifecycle_token_type.as_deref(),
            rsi_snapshot.as_ref(),
        );
        // 生命周期累计可交易类别时长（秒，as-of；强制因子门豁免条件用；不来自 FA 因子表）
        let tradable_age_sec = self
            .lifecycle_tracker
            .tradable_total_ms(token_address, now_ts.round() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let factors_val = richer_engine::factor_adapter::inject_tradable_total_sec(
            &factors_val,
            tradable_age_sec,
        );
        // 连续可交易时长注入信号快照/强制门（与实时 buy_path 对齐）
        let tradable_age_sec_strict = self
            .lifecycle_tracker
            .tradable_age_ms(token_address, now_ts.round() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let factors_val = richer_engine::factor_adapter::inject_tradable_age_sec(
            &factors_val,
            tradable_age_sec_strict,
        );
        let trend_factors = build_factor_values_for_time_series(&factors_val);
        let mut metadata = Map::new();
        metadata.insert("price".into(), Value::from(latest_price));
        metadata.insert(
            "strategyId".into(),
            jsval_to_serde(&strategy.id),
        );
        metadata.insert(
            "strategyName".into(),
            Value::String(strat_name.clone()),
        );
        let mut signal_gate_obj: Option<Value> = None;
        if let Some(sg) = &strategy.signal_gate {
            if self.init.signal_gate_real {
                let trigger_no = self.trigger_count(token_address, &strategy.id.js_to_string()) + 1;
                let sg_val = json!({
                    "legId": strategy.id.js_to_string(),
                    "triggerNo": trigger_no,
                    "maxTriggers": sg.max_triggers,
                    "triggerCooldownSec": sg.trigger_cooldown_sec,
                });
                metadata.insert("signalGate".into(), sg_val.clone());
                signal_gate_obj = Some(sg_val);
            }
        }
        metadata.insert("trendFactors".into(), trend_factors.clone());
        let lifecycle_meta = self.token_lifecycle_meta(token_address);
        if let Some(lc) = &lifecycle_meta {
            metadata.insert("tokenLifecycle".into(), lc.clone());
        }
        if let Some(pt_cfg) = self.pattern_type_config.as_ref() {
            let pt_fr = richer_strategy::FactorResults::from_js_value(&factors_val.to_js_value());
            if let Some(def) = pt_cfg.classify_for_leg(Some(&strategy.condition_text), &pt_fr) {
                metadata.insert("patternType".into(), pt_cfg.metadata_json(def));
            }
        }

        let signal_id: Option<String>;
        {
            let signal_type = "BUY";
            let row = build_signal_row(
                &*self.ids,
                &self.init.experiment_id,
                token_address,
                token
                    .symbol
                    .as_deref()
                    .unwrap_or_default(),
                signal_type,
                "buy",
                80.0,
                &strat_name,
                Value::Object(metadata),
                now_ts,
            )?;
            let id = row
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            signal_id = Some(id.clone());
            ctx.sink.add_signal_insert(row);
            state.metrics.total_signals += 1;
            self.buy_signal_rows += 1;
        }

        // 13. 强制因子门（配置驱动 gateLayerEnforcedGates；所有买信号统一过门）
        let t189_sbw_burst = false;
        if strategy.signal_gate.is_some() && self.init.signal_gate_real {
            self.record_trigger(token_address, &strategy.id.js_to_string(), now_ts);
        }
        let rules = self.init.enforced_gate_rules.clone();
        if !rules.is_empty() {
            match evaluate_enforced_gates(&rules, &factors_val, signal_id.as_deref()) {
                Ok(out) => {
                    if let (Some(sid), Some(meta)) = (&signal_id, out.meta_update.as_ref()) {
                        ctx.sink.add_signal_update(
                            Value::String(sid.clone()),
                            json!({"metadata": jsval_to_serde(meta)}),
                        );
                    }
                    if let (Some(sid), Some(su)) = (&signal_id, out.status_update.as_ref()) {
                        let su_json = jsval_to_serde(su);
                        ctx.sink.add_signal_update(
                            Value::String(sid.clone()),
                            build_signal_status_update("failed", Some(&su_json)),
                        );
                    }
                    if !out.pass {
                        let code = out.hit_code.clone().unwrap_or_default();
                        ctx.logger.log(
                            LogLevel::Info,
                            Some(&self.init.experiment_id),
                            "EnforcedGates",
                            &format!(
                                "🧮 强制因子门 | {} 拒 {}",
                                token.symbol.clone().unwrap_or_default(),
                                code
                            ),
                        );
                        return Ok(());
                    }
                    ctx.logger.log(
                        LogLevel::Info,
                        Some(&self.init.experiment_id),
                        "EnforcedGates",
                        &format!(
                            "🧮 强制因子门 | {} 放行",
                            token.symbol.clone().unwrap_or_default()
                        ),
                    );
                }
                Err(e) => {
                    ctx.logger.log(
                        LogLevel::Warn,
                        Some(&self.init.experiment_id),
                        "EnforcedGates",
                        &format!("因子门异常: {}", e),
                    );
                    if let Some(sid) = &signal_id {
                        ctx.sink.add_signal_update(
                            Value::String(sid.clone()),
                            build_signal_status_update(
                                "failed",
                                Some(&json!({
                                    "message": format!("因子门异常: {}", e),
                                    "reason": format!("因子门异常: {}", e),
                                })),
                            ),
                        );
                    }
                    return Ok(());
                }
            }
        }

        // 16. pass metadata default projection
        let prebuy_proj = default_pre_buy_check_projection();
        let prebuy_meta = default_pre_buy_check_metadata();
        let prebuy_factors_js = build_pre_buy_check_factor_values(Some(
            &js_json::parse_json(&prebuy_proj.to_json().stringify()).unwrap_or(JsonValue::Null),
        ));
        let prebuy_factors_val =
            serde_json::from_str(&prebuy_factors_js.stringify()).unwrap_or(Value::Object(Map::new()));
        let token_create_time = token.created_at;
        if let Some(sid) = &signal_id {
            let md = json!({
                "tokenCreateTime": token_create_time,
                "trendFactors": trend_factors,
                "narrativeCall": Value::Null,
                "narrativeLeaderCheck": Value::Null,
                "gmgnCheck": Value::Null,
                "preBuyCheckFactors": prebuy_factors_val,
                "preBuyCheckResult": json!({"canBuy": prebuy_meta.can_buy, "reason": prebuy_meta.reason}),
            });
            ctx.sink.add_signal_update(
                Value::String(sid.clone()),
                json!({"metadata": md}),
            );
        }

        // 17. execute buy
        let timestamp_str = crate::time_iso::to_iso_string(now_ts).unwrap_or_default();
        let mut trade_meta = Map::new();
        trade_meta.insert(
            "signalId".into(),
            signal_id
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        trade_meta.insert("loopCount".into(), json!(ctx.loop_count));
        trade_meta.insert("timestamp".into(), Value::String(timestamp_str));
        trade_meta.insert("factors".into(), json!({"trendFactors": trend_factors}));
        let signal_cards = strategy.to_fixture_json().get("cards").cloned();
        let result = self.exec.execute_buy(
            token_address,
            token.symbol.as_deref().unwrap_or_default(),
            exec_price_usd,
            signal_id.as_deref(),
            signal_cards.as_ref(),
            Value::Object(trade_meta),
            Some(now_ts),
            ctx.sink,
        );
        if result.executed_attempt {
            state.metrics.total_trades += 1;
            if result.success {
                state.metrics.successful_trades += 1;
            } else {
                state.metrics.failed_trades += 1;
                if let Some(pm) = &result.pm_error {
                    ctx.logger.log(
                        LogLevel::Error,
                        Some(&self.init.experiment_id),
                        "BacktestEngine",
                        &format!(
                            "PM 交易异常(回放) | {} buy {}",
                            token.symbol.clone().unwrap_or_default(),
                            pm
                        ),
                    );
                }
                ctx.logger.log(
                    LogLevel::Error,
                    Some(&self.init.experiment_id),
                    "BacktestEngine",
                    &format!(
                        "买入失败(回放) | {} reason={}",
                        token.symbol.clone().unwrap_or_default(),
                        result.reason.clone().unwrap_or_default()
                    ),
                );
            }
        }
        if result.success {
            // 18. success side effects
            let avg_usd_opt = if was_bought {
                self.exec
                    .holding_average_price(token_address)
                    .filter(|v| v.is_finite() && *v > 0.0)
            } else {
                None
            };
            if was_bought {
                if let Some(avg_usd) = avg_usd_opt {
                    state.mark_token_added(token_address, Some("bsc"), avg_usd);
                }
            } else {
                state.mark_token_bought(
                    token_address,
                    Some("bsc"),
                    Some(exec_price_usd),
                    Some(now_ts),
                );
            }
            sync_token_cards(state, token_address, self.exec.cards.get(token_address), self.cards_enabled);
            self.sync_state_from_exec(state);
            let clk = CtxClock { clock: &*ctx.clock, site: ClockSite::TokenPoolScanNow };
            state
                .token_pool
                .record_strategy_execution(
                    token_address,
                    Some("bsc"),
                    &strategy.id.js_to_string(),
                    Some(now_ts),
                    &clk,
                );
            if !was_bought {
                ctx.sink
                    .add_token_status_update_direct(token_address, "bought");
            }
            if was_bought {
                match avg_usd_opt {
                    Some(avg_usd) => {
                        let bnb_per_usd = if anchor_fill_price
                            && exec_price_usd > 0.0
                            && exec_price_bnb > 0.0
                        {
                            exec_price_bnb / exec_price_usd
                        } else if fire_price_bnb > 0.0 && latest_price > 0.0 {
                            fire_price_bnb / latest_price
                        } else {
                            0.0
                        };
                        let avg_bnb = avg_usd * bnb_per_usd;
                        if avg_bnb.is_finite() && avg_bnb > 0.0 {
                            ctx.fa.reprice_buy_state_default(
                                token_address,
                                avg_bnb,
                                avg_usd,
                                now_ts,
                            );
                        } else {
                            ctx.logger.log(
                                LogLevel::Warn,
                                Some(&self.init.experiment_id),
                                "BuyEval",
                                "分卡加仓均价换算失败（无有效 bnb/usd 比），保持原锚",
                            );
                        }
                    }
                    None => {
                        ctx.logger.log(
                            LogLevel::Warn,
                            Some(&self.init.experiment_id),
                            "BuyEval",
                            "分卡加仓无持仓均价，保持原锚",
                        );
                    }
                }
            } else {
                let fa_state = ctx.fa.get_state(token_address);
                let fire_bnb = fa_state
                    .as_ref()
                    .map(|s| s.current_price_bnb)
                    .unwrap_or(0.0);
                let buy_price_bnb = if anchor_fill_price
                    && exec_price_bnb.is_finite()
                    && exec_price_bnb > 0.0
                {
                    exec_price_bnb
                } else {
                    fire_bnb
                };
                ctx.fa
                    .set_buy_state_default(token_address, buy_price_bnb, exec_price_usd, now_ts, now_ts, now_ts);
                ctx.fa.mark_bought_by_point_type(token_address, None);
                let entry_rsi_life = rsi_snapshot.as_ref().and_then(|s| s.rsi_life);
                let entry_drawdown = factor_field_number(factors, "drawdownFromHighest");
                ctx.fa.mark_entry_position_context(
                    token_address,
                    entry_rsi_life,
                    entry_drawdown,
                );
                ctx.fa.mark_entry_activity(token_address, now_ts);
                ctx.fa.mark_entry_weak_zhuang(token_address, false);
            }
            state.last_buy_fill_at.insert(token_address.to_string(), now_ts);
            if strategy.buy_phase.as_str() == Some("repeat") {
                ctx.fa.mark_rebought(token_address);
            }
            if self.init.burst_cooldown {
                if t189_sbw_burst {
                    ctx.fa.arm_burst_cooldown(token_address, now_ts, &[]);
                } else {
                    ctx.logger.log(
                        LogLevel::Info,
                        Some(&self.init.experiment_id),
                        "BurstCooldown",
                        &format!(
                            "⏭️ sbw 未确认 burst → 不 arm 承接冷盘 | {}",
                            token.symbol.clone().unwrap_or_default()
                        ),
                    );
                }
                if let Some(sid) = &signal_id {
                    ctx.sink.add_signal_update(
                        Value::String(sid.clone()),
                        json!({"metadata": {"burstCooldownArm": {"armed": t189_sbw_burst}}}),
                    );
                }
            }
            if let Some(sid) = &signal_id {
                ctx.sink.add_signal_update(
                    Value::String(sid.clone()),
                    build_signal_status_update("executed", None),
                );
            }
            state.metrics.executed_signals += 1;
            ctx.logger.log(
                LogLevel::Info,
                Some(&self.init.experiment_id),
                "BacktestEngine",
                &format!(
                    "✅ 买入成功(回放) | {} price={} amount={}",
                    token.symbol.clone().unwrap_or_default(),
                    exec_price_usd,
                    result.amount_in_bnb.unwrap_or(0.0)
                ),
            );
            let graduated_now = ctx
                .fa
                .get_state(token_address)
                .map(|s| s.graduated)
                .unwrap_or(false)
                || state.graduated_tokens.contains(token_address);
            if graduated_now && !state.graduation_sold_tokens.contains(token_address) {
                if let Some(gfactors) = ctx.fa.build_factor_map(token_address, now_ts) {
                    let gstrategy = json!({
                        "id": "graduationSell",
                        "name": "毕业事件全清",
                        "action": "sell",
                        "sellPercentage": 1,
                        "cards": "all",
                        "bypassDebounce": true,
                        "priority": 0,
                        "lockTokenAfterSell": false,
                        "maxExecutions": null,
                        "cumulativeLossLockPct": null,
                    });
                    let token_now = state
                        .get_pool_token(token_address, Some("bsc"))
                        .cloned()
                        .unwrap_or_else(|| token.clone());
                    let gres = self.emit_sell_signal_inner(
                        &token_now,
                        &gstrategy,
                        None,
                        &gfactors,
                        now_ts,
                        tick.and_then(tick_block_number_from_value),
                        None,
                        None,
                        ctx,
                        state,
                    );
                    if gres.success {
                        state.graduation_sold_tokens.insert(token_address.to_string());
                    }
                }
            }
        } else {
            let trade_result_json = result.to_signal_trade_result();
            if let Some(sid) = &signal_id {
                ctx.sink.add_signal_update(
                    Value::String(sid.clone()),
                    json!({
                        "executed": false,
                        "metadata": {
                            "execution_status": "failed",
                            "tradeResult": trade_result_json
                        }
                    }),
                );
            }
        }
        let _ = tick;
        Ok(())
    }

    // ── T6 sell path helpers ──

    #[allow(clippy::too_many_arguments)]
    fn fsf_eval(
        &mut self,
        token: &PoolToken,
        strategy_js: &JsVal,
        factors: &FactorMap,
        factors_js_pre: Option<&JsVal>,
        now_ts: f64,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) -> JsVal {
        let detection = matches!(strategy_js.prop("sellKind"), JsVal::String(ref s) if s == "detection");
        if !self.fsf.cfg_present() && !detection {
            return JsVal::object_pairs([
                ("blocked", JsVal::Bool(false)),
                ("rule", JsVal::Null),
                ("info", JsVal::Null),
            ]);
        }
        // Factor-sell-filter + blocked-signal shape only read token/symbol;
        // skip projecting raw_api_data/executions/completed pairs per held tick.
        let token_js = pool_token_fsf_jsval(token);
        let factors_js_owned;
        let factors_js: &JsVal = match factors_js_pre {
            Some(v) => v,
            None => {
                factors_js_owned = factor_map_to_jsval(factors);
                &factors_js_owned
            }
        };
        let outcome = self.fsf.evaluate(
            &token_js,
            strategy_js,
            factors_js,
            now_ts,
            &self.init.experiment_id,
        );
        for l in &outcome.logs {
            ctx.logger.log(
                LogLevel::Info,
                Some(&self.init.experiment_id),
                "SellEval",
                l,
            );
        }
        if let Some(_persisted) = &outcome.persisted {
            let fallback = now_ts;
            let now_js = JsVal::Number(now_ts);
            let shape = SellGateWrapper::blocked_signal_shape(
                &JsVal::String(self.init.experiment_id.clone()),
                &token_js,
                strategy_js,
                factors_js,
                &outcome.result,
                &now_js,
                fallback,
            );
            let mut meta = Map::new();
            for (k, v) in &shape.metadata {
                if matches!(v, JsVal::Undefined) {
                    continue;
                }
                meta.insert(k.clone(), jsval_to_json(v));
            }
            let row = build_signal_row(
                &*self.ids,
                &self.init.experiment_id,
                &token.token,
                token.symbol.as_deref().unwrap_or_default(),
                "SELL",
                "sell",
                0.0,
                &shape.reason,
                Value::Object(meta),
                shape.created_at_ms,
            );
            match row {
                Ok(r) => ctx.sink.direct_signal_insert(r),
                Err(e) => {
                    ctx.logger.log(
                        LogLevel::Warn,
                        Some(&self.init.experiment_id),
                        "SellEval",
                        &format!("因子卖出过滤拦截行构造失败（已吞）: {}", e),
                    );
                }
            }
        }
        let _ = state;
        outcome.result
    }

    fn start_sell_leg_cooldown(
        &self,
        token: &PoolToken,
        strategy_js: &JsVal,
        now_ms: f64,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) {
        let cd = strategy_js.prop("cooldownSec");
        if matches!(cd, JsVal::Null | JsVal::Undefined) {
            return;
        }
        if let JsVal::String(id) = strategy_js.prop("id") {
            let clk = CtxClock { clock: &*ctx.clock, site: ClockSite::TokenPoolScanNow };
            state.token_pool.touch_strategy_cooldown(
                &token.token,
                Some(&token.chain),
                &id,
                Some(now_ms),
                &clk,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_sell_path_at(
        &mut self,
        token_address: &str,
        pre_token: Option<&PoolToken>,
        factors: &FactorMap,
        now_ts: f64,
        tick: Option<&ReplayTick>,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) -> TradeOutcome {
        let token_owned;
        let token: &PoolToken = match pre_token {
            Some(t) => t,
            None => {
                let Some(t) = state.get_pool_token(token_address, Some("bsc")).cloned() else {
                    return TradeOutcome::fail("非持有状态");
                };
                token_owned = t;
                &token_owned
            }
        };
        if token.status != "bought" {
            return TradeOutcome::fail("非持有状态");
        }
        if state.selling_tokens.contains(token_address) {
            return TradeOutcome::fail("卖出执行中");
        }
        if self.init.card_staging.enabled && self.init.card_staging.sell_cooldown_ms > 0.0 {
            if let Some(until) = state.staged_sell_cooldown_until.get(token_address).copied() {
                if now_ts < until {
                    return TradeOutcome::fail("分卡卖出冷却中");
                }
            }
        }
        let rsi_snapshot = ctx.fa.rsi_factors(token_address);
        let out_of_tradable_sec = self
            .lifecycle_tracker
            .out_of_tradable_ms(token_address, now_ts.round() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let token_type = self
            .lifecycle_tracker
            .get(token_address)
            .map(|s| s.token_type.clone());
        let tradable_total_sec = self
            .lifecycle_tracker
            .tradable_total_ms(token_address, now_ts.round() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let tradable_age_sec = self
            .lifecycle_tracker
            .tradable_age_ms(token_address, now_ts.round() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let token_cards = state.token_cards.get(token_address).copied();
        let mut factor_results =
            with_rsi_factors(adapter_for_frame(factors), rsi_snapshot.as_ref()).with_extra_numbers([
                (
                    richer_core::synthetic::OUT_OF_TRADABLE_SEC_KEY,
                    out_of_tradable_sec,
                ),
                (
                    richer_core::synthetic::TRADABLE_TOTAL_SEC_KEY,
                    tradable_total_sec,
                ),
                (
                    richer_core::synthetic::TRADABLE_AGE_SEC_KEY,
                    tradable_age_sec,
                ),
                (richer_core::synthetic::TOKEN_CARDS_KEY, token_cards),
            ]);
        if let Some(tt) = token_type.as_deref() {
            factor_results = factor_results.with_token_type(tt);
        }
        let token_js = self.eligibility_token_jsval(token_address, token);
        let strategy: Strategy = match self.init.strategy_engine.evaluate(
            &factor_results,
            now_ts,
            Some(&token_js),
            Some("sell"),
            None,
        ) {
            Ok(Some(s)) => s.clone(),
            Ok(None) => {
                ctx.sell_confirm_debouncer.clear(token_address);
                return TradeOutcome::fail("无触发卖出策略");
            }
            Err(e) => {
                let msg = format!("卖出策略评估失败: {}", e.message());
                ctx.logger.log(
                    LogLevel::Error,
                    Some(&self.init.experiment_id),
                    "SellEval",
                    &msg,
                );
                return TradeOutcome::fail(msg);
            }
        };
        let leg_value = strategy.to_fixture_json();
        let leg_js = JsVal::from_json_value(&leg_value);
        // One FactorMap -> JsVal conversion per held tick, shared by the
        // factor-sell-filter gate and the sell-debounce type-key classifier.
        let factors_js = factor_map_to_jsval(factors);
        let fsf = self.fsf_eval(token, &leg_js, factors, Some(&factors_js), now_ts, ctx, state);
        if matches!(fsf.prop("blocked"), JsVal::Bool(true)) {
            // 门拒：只清本腿武装的确认窗，不打断其它卖腿在途确认进度。
            match leg_js.prop("id") {
                JsVal::String(sid) => {
                    ctx.sell_confirm_debouncer.clear_if_strategy(token_address, &sid);
                }
                _ => {
                    ctx.sell_confirm_debouncer.clear(token_address);
                }
            }
            self.start_sell_leg_cooldown(token, &leg_js, now_ts, ctx, state);
            let rule = match fsf.prop("rule") {
                JsVal::String(s) => s,
                _ => String::new(),
            };
            return TradeOutcome::fail(format!("因子卖出过滤拦截（{}）", rule));
        }
        let sd = match resolve_sell_leg_debounce(Some(&leg_value), None) {
            Ok(sd) => sd,
            Err(e) => {
                let msg = format!("卖出腿去抖配置非法: {}", e);
                ctx.logger.log(
                    LogLevel::Error,
                    Some(&self.init.experiment_id),
                    "SellEval",
                    &msg,
                );
                return TradeOutcome::fail(msg);
            }
        };
        let gate_layers = extract_sell_gate(&fsf);
        if sd.immediate {
            ctx.sell_confirm_debouncer.clear(token_address);
            let trace = serde_json::to_value(sell_debounce_bypass_trace()).unwrap_or(Value::Null);
            return self.emit_sell_signal_inner(
                token,
                &leg_value,
                Some(&strategy),
                factors,
                now_ts,
                tick.and_then(replay_tick_block_number),
                gate_layers.as_ref(),
                Some(trace),
                ctx,
                state,
            );
        }
        let params = match &sd.params {
            Some(p) => p,
            None => return TradeOutcome::fail("卖出确认去抖中"),
        };
        let strat_id_str = match leg_js.prop("id") {
            JsVal::String(s) => Some(s),
            _ => None,
        };
        let opts = SellLegOpts::from_f64s(
            Some(params.debounce_ms),
            Some(params.min_ticks),
            Some(params.max_wait_ms),
            None,
        )
        .with_strategy_id(strat_id_str.as_deref());
        let tick_val = tick.map(|t| t.to_json());
        if let Ok(events) = ctx
            .sell_confirm_debouncer
            .touch_virtual(token_address, tick_val.as_ref(), Some(&opts))
        {
            for ev in events {
                let info = ev.info.clone();
                let fire_ts = ev.fire_ts.to_number();
                let _ = self.reconfirm_and_sell_at(
                    token_address,
                    fire_ts,
                    info.as_ref(),
                    tick.and_then(replay_tick_block_number),
                    ctx,
                    state,
                );
            }
        }
        TradeOutcome::fail("卖出确认去抖中")
    }

    fn reconfirm_and_sell_at(
        &mut self,
        token_address: &str,
        now_ts: f64,
        fire_info: Option<&FireInfo>,
        trigger_block: Option<f64>,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) -> TradeOutcome {
        let Some(token) = state.get_pool_token(token_address, Some("bsc")).cloned() else {
            return TradeOutcome::fail("非持有状态");
        };
        if token.status != "bought" {
            return TradeOutcome::fail("非持有状态");
        }
        if state.selling_tokens.contains(token_address) {
            return TradeOutcome::fail("卖出执行中");
        }
        if self.init.card_staging.enabled && self.init.card_staging.sell_cooldown_ms > 0.0 {
            if let Some(until) = state.staged_sell_cooldown_until.get(token_address).copied() {
                if now_ts < until {
                    return TradeOutcome::fail("分卡卖出冷却中");
                }
            }
        }
        let Some(factors) = ctx.fa.build_factor_map(token_address, now_ts) else {
            return TradeOutcome::fail("无有效因子");
        };
        let rsi_snapshot = ctx.fa.rsi_factors(token_address);
        let out_of_tradable_sec = self
            .lifecycle_tracker
            .out_of_tradable_ms(token_address, now_ts.round() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let token_type = self
            .lifecycle_tracker
            .get(token_address)
            .map(|s| s.token_type.clone());
        let tradable_total_sec = self
            .lifecycle_tracker
            .tradable_total_ms(token_address, now_ts.round() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let tradable_age_sec = self
            .lifecycle_tracker
            .tradable_age_ms(token_address, now_ts.round() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let token_cards = state.token_cards.get(token_address).copied();
        let mut factor_results =
            with_rsi_factors(adapter_for_frame(&factors), rsi_snapshot.as_ref()).with_extra_numbers([
                (
                    richer_core::synthetic::OUT_OF_TRADABLE_SEC_KEY,
                    out_of_tradable_sec,
                ),
                (
                    richer_core::synthetic::TRADABLE_TOTAL_SEC_KEY,
                    tradable_total_sec,
                ),
                (
                    richer_core::synthetic::TRADABLE_AGE_SEC_KEY,
                    tradable_age_sec,
                ),
                (richer_core::synthetic::TOKEN_CARDS_KEY, token_cards),
            ]);
        if let Some(tt) = token_type.as_deref() {
            factor_results = factor_results.with_token_type(tt);
        }
        let token_js = self.eligibility_token_jsval(token_address, &token);
        let strategy: Strategy = match self.init.strategy_engine.evaluate(
            &factor_results,
            now_ts,
            Some(&token_js),
            Some("sell"),
            None,
        ) {
            Ok(Some(s)) => s.clone(),
            Ok(None) => return TradeOutcome::fail("条件恢复，不卖"),
            Err(e) => {
                return TradeOutcome::fail(format!("卖出策略评估失败: {}", e.message()));
            }
        };
        let leg_value = strategy.to_fixture_json();
        let leg_js = JsVal::from_json_value(&leg_value);
        let fsf = self.fsf_eval(&token, &leg_js, &factors, None, now_ts, ctx, state);
        if matches!(fsf.prop("blocked"), JsVal::Bool(true)) {
            self.start_sell_leg_cooldown(&token, &leg_js, now_ts, ctx, state);
            let rule = match fsf.prop("rule") {
                JsVal::String(s) => s,
                _ => String::new(),
            };
            return TradeOutcome::fail(format!("因子卖出过滤拦截（{}）", rule));
        }
        let trace = fire_info.map(|info| {
            serde_json::to_value(sell_debounce_fire_trace(info, now_ts)).unwrap_or(Value::Null)
        });
        let gate_layers = extract_sell_gate(&fsf);
        self.emit_sell_signal_inner(
            &token,
            &leg_value,
            Some(&strategy),
            &factors,
            now_ts,
            trigger_block,
            gate_layers.as_ref(),
            trace,
            ctx,
            state,
        )
    }

    // ── sell signal / execution core (T6 base + T7 rows) ──

    #[allow(clippy::too_many_arguments)]
    fn emit_sell_signal_inner(
        &mut self,
        token: &PoolToken,
        strategy_val: &Value,
        strategy: Option<&Strategy>,
        factors: &FactorMap,
        now_ts: f64,
        trigger_block: Option<f64>,
        sell_gate_layers: Option<&Value>,
        debounce_trace: Option<Value>,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) -> TradeOutcome {
        let addr = token.token.clone();
        if state.selling_tokens.contains(&addr) {
            return TradeOutcome::fail("卖出执行中");
        }
        state.selling_tokens.insert(addr.clone());
        let res = self.emit_sell_signal_body(
            token,
            strategy_val,
            strategy,
            factors,
            now_ts,
            trigger_block,
            sell_gate_layers,
            debounce_trace,
            ctx,
            state,
        );
        state.selling_tokens.shift_remove(&addr);
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_sell_signal_body(
        &mut self,
        token: &PoolToken,
        strategy_val: &Value,
        strategy: Option<&Strategy>,
        factors: &FactorMap,
        now_ts: f64,
        trigger_block: Option<f64>,
        sell_gate_layers: Option<&Value>,
        debounce_trace: Option<Value>,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) -> TradeOutcome {
        let addr = token.token.clone();
        let strat_name = strategy_val
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let strat_id = strategy_val.get("id").cloned().unwrap_or(Value::Null);
        let latest_price = factor_field_number(factors, "currentPrice").unwrap_or(0.0);
        if !(latest_price > 0.0) {
            return TradeOutcome::fail("无有效价格");
        }
        ctx.logger.log(
            LogLevel::Info,
            Some(&self.init.experiment_id),
            "SellEval",
            &format!("触发卖出策略(回放): {}", strat_name),
        );
        let buy_price = token.buy_price;
        let profit_percent = match (buy_price, latest_price) {
            (Some(bp), p) if bp != 0.0 && js_truthy_f64(p) => Some((p - bp) / bp * 100.0),
            _ => None,
        };
        let hold_duration = token.buy_time.map(|bt| (now_ts - bt) / 1000.0);
        let cards_val = strategy_val.get("cards").cloned();
        let token_cards = state.token_cards.get(&addr).copied().unwrap_or(0.0);
        let (sell_pct, card_trade) =
            sell_card_sizing(self.cards_enabled, cards_val.as_ref(), token_cards);

        let rsi_snapshot = ctx.fa.rsi_factors(&addr);
        let lifecycle_meta = self.token_lifecycle_meta(&addr);
        let token_type = lifecycle_meta
            .as_ref()
            .and_then(|m| m.get("tokenType"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let factors_val = richer_engine::factor_adapter::inject_synthetic_into_jsval(
            &factor_map_to_jsval(factors),
            token_type.as_deref(),
            rsi_snapshot.as_ref(),
        );
        // 卖信号快照补齐 tradable 系列合成键（与实时 build_factors_jsval 对齐）
        let out_of_tradable_sec = self
            .lifecycle_tracker
            .out_of_tradable_ms(&addr, now_ts.round() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let tradable_total_sec = self
            .lifecycle_tracker
            .tradable_total_ms(&addr, now_ts.round() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let tradable_age_sec = self
            .lifecycle_tracker
            .tradable_age_ms(&addr, now_ts.round() as i64)
            .map(|ms| ms as f64 / 1000.0);
        let factors_val = richer_engine::factor_adapter::inject_tradable_total_sec(
            &factors_val,
            tradable_total_sec,
        );
        let factors_val = richer_engine::factor_adapter::inject_tradable_age_sec(
            &factors_val,
            tradable_age_sec,
        );
        let factors_val = richer_engine::factor_adapter::inject_out_of_tradable_sec(
            &factors_val,
            out_of_tradable_sec,
        );
        let token_cards_now = state.token_cards.get(&addr).copied();
        let factors_val = richer_engine::factor_adapter::inject_token_cards(
            &factors_val,
            token_cards_now,
        );
        let trend_factors = build_factor_values_for_time_series(&factors_val);
        let strategy_js = JsVal::from_json_value(strategy_val);
        let mut metadata = Map::new();
        metadata.insert("price".into(), Value::from(latest_price));
        metadata.insert("strategyId".into(), strat_id.clone());
        metadata.insert("strategyName".into(), Value::String(strat_name.clone()));
        metadata.insert(
            "buyPrice".into(),
            buy_price.map(Value::from).unwrap_or(Value::Null),
        );
        metadata.insert(
            "profitPercent".into(),
            profit_percent.map(Value::from).unwrap_or(Value::Null),
        );
        metadata.insert(
            "holdDuration".into(),
            hold_duration.map(Value::from).unwrap_or(Value::Null),
        );
        metadata.insert("trendFactors".into(), trend_factors);
        if let Some(lc) = &lifecycle_meta {
            metadata.insert("tokenLifecycle".into(), lc.clone());
        }
        if let Some(pt_cfg) = self.pattern_type_config.as_ref() {
            let pt_fr = richer_strategy::FactorResults::from_js_value(&factors_val.to_js_value());
            let leg_cond = strategy
                .map(|s| s.condition_text.as_str())
                .or_else(|| strategy_val.get("conditionText").and_then(|v| v.as_str()));
            if let Some(def) =
                pt_cfg.classify_sell_for_leg(Some(strat_name.as_str()), leg_cond, &pt_fr)
            {
                metadata.insert("patternType".into(), pt_cfg.sell_metadata_json(def));
            }
        }
        if is_stall_sell_leg(Some(&strategy_js)) {
            if let Some(sc) = stall_trigger_context(Some(&factors_val), Some(&strategy_js)) {
                metadata.insert("stallClose".into(), jsval_to_json(&sc));
            }
        }
        if let Some(gl) = sell_gate_layers {
            metadata.insert("sellGateLayer".into(), gl.clone());
        }
        if let Some(trace) = &debounce_trace {
            metadata.insert("sellDebounce".into(), trace.clone());
        }
        let row = match build_signal_row(
            &*self.ids,
            &self.init.experiment_id,
            &addr,
            token.symbol.as_deref().unwrap_or_default(),
            "SELL",
            "sell",
            80.0,
            &strat_name,
            Value::Object(metadata),
            now_ts,
        ) {
            Ok(r) => r,
            Err(e) => {
                ctx.logger.log(
                    LogLevel::Error,
                    Some(&self.init.experiment_id),
                    "BacktestEngine",
                    &format!("信号保存失败 | {} {}", token.symbol.clone().unwrap_or_default(), e),
                );
                return TradeOutcome::fail(format!("信号保存失败: {}", e));
            }
        };
        let signal_id = row
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        ctx.sink.add_signal_insert(row);
        state.metrics.total_signals += 1;

        let timestamp_str = crate::time_iso::to_iso_string(now_ts).unwrap_or_default();
        let mut tmeta = Map::new();
        tmeta.insert("signalId".into(), Value::String(signal_id.clone()));
        tmeta.insert("loopCount".into(), json!(ctx.loop_count));
        tmeta.insert("timestamp".into(), Value::String(timestamp_str));
        tmeta.insert(
            "buyPrice".into(),
            buy_price.map(Value::from).unwrap_or(Value::Null),
        );
        tmeta.insert(
            "profitPercent".into(),
            profit_percent.map(Value::from).unwrap_or(Value::Null),
        );
        tmeta.insert(
            "holdDuration".into(),
            hold_duration.map(Value::from).unwrap_or(Value::Null),
        );
        tmeta.insert("sellPercentage".into(), Value::from(sell_pct));
        if let Some(ct) = card_trade.as_ref() {
            tmeta.insert("cardTrade".into(), ct.to_json());
        }
        let signal_price_bnb = factor_field_number(factors, "currentPriceBnb").unwrap_or(0.0);
        let (exec_price_usd, _exec_price_bnb) = self.execution_fill_price(
            &addr,
            trigger_block,
            false,
            latest_price,
            signal_price_bnb,
        );
        let result = self.exec.execute_sell(
            &addr,
            token.symbol.as_deref().unwrap_or_default(),
            exec_price_usd,
            sell_pct,
            Some(&signal_id),
            card_trade,
            Value::Object(tmeta),
            Some(now_ts),
            ctx.sink,
        );
        if result.executed_attempt {
            state.metrics.total_trades += 1;
            if result.success {
                state.metrics.successful_trades += 1;
            } else {
                state.metrics.failed_trades += 1;
                if let Some(pm) = &result.pm_error {
                    ctx.logger.log(
                        LogLevel::Error,
                        Some(&self.init.experiment_id),
                        "BacktestEngine",
                        &format!(
                            "PM 交易异常(回放) | {} sell {}",
                            token.symbol.clone().unwrap_or_default(),
                            pm
                        ),
                    );
                }
                ctx.logger.log(
                    LogLevel::Error,
                    Some(&self.init.experiment_id),
                    "BacktestEngine",
                    &format!(
                        "卖出失败(回放) | {} reason={}",
                        token.symbol.clone().unwrap_or_default(),
                        result.reason.clone().unwrap_or_default()
                    ),
                );
            }
        }
        if result.success {
            if self.init.card_staging.enabled && self.init.card_staging.sell_cooldown_ms > 0.0 {
                if result.fully_closed {
                    state.staged_sell_cooldown_until.remove(&addr);
                } else {
                    state.staged_sell_cooldown_until.insert(
                        addr.clone(),
                        now_ts + self.init.card_staging.sell_cooldown_ms,
                    );
                }
            }
            // success side effects
            let clk = CtxClock { clock: &*ctx.clock, site: ClockSite::TokenPoolScanNow };
            state.token_pool.record_strategy_execution(
                &addr,
                Some("bsc"),
                &strategy_val
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
                Some(now_ts),
                &clk,
            );
            ctx.sell_confirm_debouncer.clear(&addr);
            let exit_kind = richer_engine::r#abstract::hard_exit::classify_exit_kind(&strategy_js);
            ctx.fa.mark_last_exit_kind(&addr, exit_kind, Some(now_ts));
            if exit_kind == "stall" {
                let wz_hit = sell_gate_layers
                    .as_ref()
                    .map(|gl| {
                        gl.get("rows")
                            .and_then(|r| r.as_array())
                            .map(|rows| {
                                rows.iter().any(|r| {
                                    r.get("id").and_then(|v| v.as_str()) == Some("weak_zhuang")
                                        && r.get("hit").and_then(|v| v.as_bool()) == Some(true)
                                })
                            })
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                ctx.fa.mark_last_exit_weak_zhuang(&addr, wz_hit);
            }
            // cumulative loss lock
            if let Some(lock) = self.init.cum_loss_lock_pct {
                let cur = state.cum_loss_totals.get(&addr).copied().unwrap_or(0.0);
                let pct = profit_percent.unwrap_or(f64::NAN);
                let new_total = if pct.is_finite() {
                    cur + pct * sell_pct
                } else {
                    cur
                };
                state.cum_loss_totals.insert(addr.clone(), new_total);
                if new_total <= lock {
                    ctx.logger.log(
                        LogLevel::Info,
                        Some(&self.init.experiment_id),
                        "cumLossLock",
                        &format!("累计亏损达到锁定线，禁止买入 | {}", addr),
                    );
                }
            }
            let lock_after_sell = strategy
                .map(|s| s.lock_token_after_sell)
                .unwrap_or_else(|| {
                    strategy_val
                        .get("lockTokenAfterSell")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                });
            if lock_after_sell {
                state.token_locks.insert(addr.clone());
                ctx.logger.log(
                    LogLevel::Info,
                    Some(&self.init.experiment_id),
                    "stopLossLock",
                    &format!("卖出后锁定代币禁止买入 | {}", addr),
                );
            }
            let reentry_cd_sec = strategy.and_then(|s| s.reentry_cooldown_sec);
            if let Some(sec) = reentry_cd_sec {
                state.reentry_cooldowns.insert(addr.clone(), now_ts + sec * 1000.0);
                ctx.logger.log(
                    LogLevel::Info,
                    Some(&self.init.experiment_id),
                    "reentryCooldown",
                    &format!("卖出后冷却禁止再买 {:.0}s | {}", sec, addr),
                );
            }
            sync_token_cards(
                state,
                &addr,
                self.exec.cards.get(&addr),
                self.cards_enabled,
            );
            self.sync_state_from_exec(state);
            if result.fully_closed {
                let chain = Some(token.chain.as_str());
                if let Some(bt) = token.buy_time {
                    let (ret, pnl) = result.close_return.unwrap_or((0.0, 0.0));
                    state.token_pool.add_completed_pair(
                        &addr,
                        chain,
                        richer_engine::token_pool::CompletedPair {
                            buy_time: Some(bt),
                            sell_time: Some(now_ts),
                            return_rate: Some(ret),
                            pnl: Some(pnl),
                        },
                    );
                    ctx.logger.log(
                        LogLevel::Info,
                        Some(&self.init.experiment_id),
                        "BacktestEngine",
                        &format!(
                            "已完成交易对(回放，全清归并) | {} returnRate={}%",
                            token.symbol.clone().unwrap_or_default(),
                            ret
                        ),
                    );
                }
                let clk2 = CtxClock { clock: &*ctx.clock, site: ClockSite::TokenPoolSoldAt };
                state.token_pool.mark_as_sold(&addr, chain, &clk2);
                state.holdings.shift_remove(&addr);
                ctx.sink.add_token_status_update_direct(&addr, "sold");
                ctx.fa.clear_buy_state(&addr, "default");
            } else {
                ctx.logger.log(
                    LogLevel::Info,
                    Some(&self.init.experiment_id),
                    "BacktestEngine",
                    &format!(
                        "部分卖出(回放) {}% | {} 腿所得={} 余仓={}{}",
                        sell_pct * 100.0,
                        token.symbol.clone().unwrap_or_default(),
                        result.proceeds_usd,
                        self.exec.holding_amount(&addr).to_number(),
                        card_trade
                            .map(|c| format!(" [余卡={}]", c.after))
                            .unwrap_or_default()
                    ),
                );
            }
            ctx.sink.add_signal_update(
                Value::String(signal_id.clone()),
                build_signal_status_update("executed", None),
            );
            state.metrics.executed_signals += 1;
            TradeOutcome::ok()
        } else {
            let tr_json = result.to_signal_trade_result();
            ctx.sink.add_signal_update(
                Value::String(signal_id.clone()),
                json!({
                    "executed": false,
                    "metadata": {
                        "execution_status": "failed",
                        "tradeResult": tr_json
                    }
                }),
            );
            TradeOutcome::fail(result.reason.clone().unwrap_or_else(|| "卖出执行失败".to_string()))
        }
    }
}

fn sync_token_cards(state: &mut ReplayState, addr: &str, cards: f64, enabled: bool) {
    if !enabled {
        return;
    }
    if cards > 0.0 {
        state.token_cards.insert(addr.to_string(), cards);
    } else {
        state.token_cards.remove(addr);
    }
}

fn js_truthy_f64(x: f64) -> bool {
    x.is_finite() && x != 0.0
}

fn factor_field_number(map: &FactorMap, key: &str) -> Option<f64> {
    match map.get(key) {
        Some(richer_fa::types::FactorValue::Number(n)) => Some(*n),
        _ => None,
    }
}

fn factor_field_str<'a>(map: &'a FactorMap, key: &str) -> Option<&'a str> {
    match map.get(key) {
        Some(richer_fa::types::FactorValue::Str(s)) => Some(*s),
        Some(richer_fa::types::FactorValue::StrOwned(s)) => Some(s.as_str()),
        _ => None,
    }
}

/// 5 个引擎级硬出口（firstBlock/noBuy/slamNoCover/postFillWash/postFillRtWave）
/// 的首个子句都按 `boughtByPointType` 判断：非做市系/非 slam 类型一律早退。
/// 在转换整张因子表为 JsVal 之前先用 FactorMap 读该键做资格短路 —— 不满足时
/// 跳过 490 键转换（行为与逐谓词早退逐位一致）。
fn hard_exit_type_eligible(factors: &FactorMap) -> bool {
    match factor_field_str(factors, "boughtByPointType") {
        Some(p) => {
            richer_core::fa_shared_constants::is_market_maker_buy_type(p)
                || richer_engine::r#abstract::hard_exit::SLAM_NO_COVER_TYPES.contains(&p)
        }
        None => false,
    }
}

// ───────────────────────────── LoopRuntime impl ─────────────────────────────

impl BacktestRuntime {
    /// Shared hard-exit predicate implementation. `f_js` is the precomputed
    /// JsVal view of `factors` for non-stop-loss kinds (None skips without
    /// conversion when hard exits are disabled or kind is StopLoss).
    #[allow(clippy::too_many_arguments)]
    fn hard_exit_hit_with_js(
        &mut self,
        kind: HardExitKind,
        token_address: &str,
        factors: &FactorMap,
        f_js: Option<&JsVal>,
        tick_ts: f64,
        tick_now: f64,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) -> bool {
        match kind {
            HardExitKind::StopLoss => {
                if !(self.init.stop_loss.price_pct.is_some()
                    || self.init.stop_loss.time_sec.is_some())
                {
                    return false;
                }
                let cfg = self.init.stop_loss.hit_config();
                let profit = factor_field_number(factors, "profitPercent");
                let real_hold = factor_field_number(factors, "realHoldDuration");
                stop_loss_hit(&cfg, profit, real_hold).is_some()
            }
            _ => {
                if !self.init.sell_hard_exits_enabled {
                    return false;
                }
                let Some(f_js) = f_js else {
                    return false;
                };
                let f_opt = Some(f_js);
                let mut view = RuntimeHardView { fa: ctx.fa, _state: state };
                match kind {
                    HardExitKind::FirstBlock => first_block_exit_hit(
                        &mut view,
                        token_address,
                        f_opt,
                        self.init.sell_hard_exits_enabled,
                    )
                    .is_some(),
                    HardExitKind::NoBuy => no_buy_exit_hit(
                        &view,
                        token_address,
                        f_opt,
                        tick_ts,
                        self.init.sell_hard_exits_enabled,
                    )
                    .is_some(),
                    HardExitKind::SlamNoCover => slam_no_cover_exit_hit(
                        &view,
                        token_address,
                        f_opt,
                        tick_ts,
                        self.init.sell_hard_exits_enabled,
                    )
                    .is_some(),
                    HardExitKind::PostFillWash => post_fill_wash_exit_hit(
                        &view,
                        token_address,
                        f_opt,
                        self.init.sell_hard_exits_enabled,
                    )
                    .is_some(),
                    HardExitKind::PostFillRtWave => post_fill_rt_wave_exit_hit(
                        &view,
                        token_address,
                        f_opt,
                        tick_now,
                        self.init.sell_hard_exits_enabled,
                    )
                    .is_some(),
                    HardExitKind::StopLoss => false,
                }
            }
        }
    }
}

fn lifecycle_segment_row(run_id: i64, seg: &LifecycleSegment) -> Value {
    let mut ev = Map::new();
    for (k, v) in &seg.evidence {
        ev.insert(k.clone(), v.clone());
    }
    json!({
        "run_id": run_id,
        "token_address": seg.token_address,
        "token_type": seg.token_type,
        "label": seg.label,
        "family": seg.family,
        "start_block": seg.start_block,
        "start_time": richer_engine::traits::iso_from_ms(seg.start_time as f64),
        "end_block": seg.end_block,
        "end_time": richer_engine::traits::iso_from_ms(seg.end_time as f64),
        "rule": seg.rule,
        "evidence": Value::Object(ev),
    })
}

impl LoopRuntime for BacktestRuntime {
    fn staging_add_buy_allowed(
        &self,
        state: &ReplayState,
        token_address: &str,
        now_ms: f64,
        sell_confirm_pending: bool,
    ) -> bool {
        self.init.card_staging.enabled
            && !sell_confirm_pending
            && staging_add_buy_capacity(
                &self.init.card_staging,
                state,
                token_address,
                now_ms,
            )
    }
    fn needs_buy_tick_json(&self) -> bool {
        // 旧口径下 `do_evaluate_buy_path` 不读 tick JSON（可跳过序列化）；
        // executionModel 启用时需要 tick.block_number 作为 next-block 执行价锚。
        self.init.execution_model.is_some()
    }

    fn pre_lifecycle_tick(
        &mut self,
        _token_address: &str,
        _block_number: i64,
        _tick_ts: f64,
        _ctx: &mut ReplayCtx,
        _state: &mut ReplayState,
    ) {
        // 折中口径：不再要求「进入区块 N 用 N-1 因子」的上一区块快照，
        // 统一在 process_tick 之后用当前 tick 的因子推进（见 observe_lifecycle_tick）。
    }

    fn observe_lifecycle_tick(
        &mut self,
        token_address: &str,
        block_number: i64,
        tick_ts: f64,
        ctx: &mut ReplayCtx,
        _state: &mut ReplayState,
    ) {
        let Some(cfg) = self.lifecycle_config.as_ref() else {
            return;
        };
        if self.lifecycle_tracker.tradable_types.is_none() {
            let ids = self.init.strategy_engine.buy_token_type_ids();
            self.lifecycle_tracker.set_tradable_types(ids);
        }
        if block_number <= 0 {
            return;
        }
        // 每个 token 每个新区块都用当前因子推进（买入前/持仓期/卖出后都完整留段；
        // 只物化生命周期表达式引用的因子子集，未持仓走 FastKeySet 快路径）。
        if let Some(st) = self.lifecycle_tracker.get(token_address) {
            if block_number <= st.last_block {
                return;
            }
        }
        let Some(fr) = ctx
            .fa
            .build_lifecycle_factor_map(
                token_address,
                tick_ts,
                Some(self.lifecycle_needed_keys.as_slice()),
            )
            .map(|m| adapter_for_frame(&m))
        else {
            return;
        };
        let (tracker, segments, pending, last) = (
            &mut self.lifecycle_tracker,
            &mut self.lifecycle_segments,
            &mut self.lifecycle_pending,
            &mut self.lifecycle_last,
        );
        let st = tracker.observe_ref_at(token_address, cfg, block_number, tick_ts.round() as i64, &fr);
        segments.observe(token_address, block_number, tick_ts.round() as i64, st);
        match last.get_mut(token_address) {
            Some(v) => *v = (block_number, tick_ts),
            None => {
                last.insert(token_address.to_string(), (block_number, tick_ts));
            }
        }
        let completed = segments.take_completed();
        pending.extend(completed);
    }

    fn finalize_lifecycle(&mut self, ctx: &mut ReplayCtx, _state: &mut ReplayState) {
        let mut segs = std::mem::take(&mut self.lifecycle_pending);
        segs.extend(self.lifecycle_segments.close_all());
        self.persist_lifecycle_batch(&segs, ctx);
    }

    fn run_buy_evaluation(
        &mut self,
        token_address: &str,
        tick: Option<&Value>,
        fire_ts: f64,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) {
        self.buy_eval_count += 1;
        // Cheap pre-screen borrows the pool token; the full PoolToken clone is
        // deferred until we actually enter evaluate_buy_path (cheap-rejected
        // fires used to clone the entire token every time).
        let use_trigger_map: bool;
        let is_bought: bool;
        let staging_add: bool;
        {
            let Some(token) = state.get_pool_token(token_address, Some("bsc")) else {
                return;
            };
            is_bought = token.status == "bought";
            staging_add = is_bought
                && self.init.card_staging.enabled
                && staging_add_buy_capacity(&self.init.card_staging, state, token_address, fire_ts)
                && ctx.sell_confirm_debouncer.pending_strategy_id(token_address).is_none();
            if state.buying_tokens.contains(token_address)
                || state.token_blacklist.contains(token_address)
                || state.token_locks.contains(token_address)
            {
                return;
            }
            if let Some(until) = state.reentry_cooldowns.get(token_address) {
                if fire_ts < *until {
                    return;
                }
            }
            if let Some(lock) = self.init.cum_loss_lock_pct {
                let total = state.cum_loss_totals.get(token_address).copied().unwrap_or(0.0);
                if total <= lock {
                    return;
                }
            }
            use_trigger_map = self
                .init
                .buy_trigger_keys
                .as_ref()
                .map(|k| !k.is_empty())
                .unwrap_or(false)
                && !is_bought
                // 外部 ML 模型条件需要完整因子表（80 特征）才能算分，跳过廉价预筛子集。
                && self.init.ml_model.is_none();
            // cheap pre-screen
            if use_trigger_map {
                if let Some(cheap) = self.init.trigger_cheap_keys.as_ref() {
                    let fa_cheap: Vec<String> = cheap
                        .iter()
                        .filter(|k| !richer_core::synthetic::is_synthetic_factor_key(k))
                        .cloned()
                        .collect();
                    if fa_cheap.is_empty() {
                        // 只有合成键（RSI/tokenType）可用作预筛：无 FA 键则不做 cheap 构建，
                        // 直接走下面完整触发因子构建（避免传入非法空键集合）。
                    } else {
                    let cheap_factors = ctx.fa.build_trigger_factor_map(
                        token_address,
                        fire_ts,
                        Some(fa_cheap.as_slice()),
                    );
                    let Some(cf) = cheap_factors else {
                        return;
                    };
                    // 生命周期开启时注入当前 tokenType（与完整评估注入值严格
                    // 同源：仅在 tracker 已推进到 lifecycle_last 最新块时使用；
                    // 否则不注入，退回保守三值评估）。
                    let cheap_token_type: Option<&str> = if self.lifecycle_config.is_some() {
                        self.lifecycle_tracker.get(token_address).and_then(|st| {
                            let fresh = match self.lifecycle_last.get(token_address) {
                                Some((b, _)) => *b <= st.last_block,
                                None => true,
                            };
                            if fresh {
                                Some(st.token_type.as_str())
                            } else {
                                None
                            }
                        })
                    } else {
                        None
                    };
                    let cheap_rsi = ctx.fa.rsi_factors(token_address);
                    let cheap_tradable_total_sec = self
                        .lifecycle_tracker
                        .tradable_total_ms(token_address, fire_ts.round() as i64)
                        .map(|ms| ms as f64 / 1000.0);
                    let cheap_tradable_age_sec = self
                        .lifecycle_tracker
                        .tradable_age_ms(token_address, fire_ts.round() as i64)
                        .map(|ms| ms as f64 / 1000.0);
                    let fr = with_rsi_factors(
                        adapter_for_frame_with_token_type(&cf, cheap_token_type),
                        cheap_rsi.as_ref(),
                    )
                    .with_extra_numbers([
                        (
                            richer_core::synthetic::TRADABLE_TOTAL_SEC_KEY,
                            cheap_tradable_total_sec,
                        ),
                        (
                            richer_core::synthetic::TRADABLE_AGE_SEC_KEY,
                            cheap_tradable_age_sec,
                        ),
                    ]);
                    let excl = if self.init.signal_gate_real {
                        self.signal_gate_excluded_ids(token_address, fire_ts)
                    } else {
                        self.init.sg_excluded_ids.clone()
                    };
                    let key_set_owned;
                    let key_set: &FactorKeySet = match if cheap_token_type.is_some() {
                        self.cheap_key_set_with_token_type
                            .as_ref()
                            .or(self.cheap_key_set.as_ref())
                    } else {
                        self.cheap_key_set.as_ref()
                    } {
                        Some(s) => s,
                        None => {
                            key_set_owned = FactorKeySet::from_strings(cheap.iter().cloned());
                            &key_set_owned
                        }
                    };
                    let opts = excl.as_ref().filter(|v| !v.is_empty()).map(|v| {
                        EvalOptions::with_exclude_ids(v.clone())
                    });
                    let token_js = self.eligibility_token_jsval(token_address, token);
                    let possible = self.init.strategy_engine.may_trigger(
                        &fr,
                        fire_ts,
                        Some(&token_js),
                        Some("buy"),
                        opts.as_ref(),
                        KnownKeys::Set(key_set),
                    );
                    if !possible {
                        if cheap_token_type.is_some() {
                            // 无 tokenType 的旧预筛是否本会放行？只有旧预筛会放行时，
                            // 原路径才会做完整触发构建并进入 evaluate_buy_path；
                            // 这里必须复现那些对外部状态可见的副作用，否则后续
                            // 因子值（market snapshot 分钟桶 memo 等）会漂移。
                            let old_fr = with_rsi_factors(
                                adapter_for_frame(&cf),
                                cheap_rsi.as_ref(),
                            )
                            .with_extra_numbers([
                                (
                                    richer_core::synthetic::TRADABLE_TOTAL_SEC_KEY,
                                    cheap_tradable_total_sec,
                                ),
                                (
                                    richer_core::synthetic::TRADABLE_AGE_SEC_KEY,
                                    cheap_tradable_age_sec,
                                ),
                            ]);
                            let old_key_set_owned;
                            let old_key_set: &FactorKeySet =
                                match self.cheap_key_set.as_ref() {
                                    Some(s) => s,
                                    None => {
                                        old_key_set_owned = FactorKeySet::from_strings(
                                            cheap.iter().cloned(),
                                        );
                                        &old_key_set_owned
                                    }
                                };
                            let old_possible = self.init.strategy_engine.may_trigger(
                                &old_fr,
                                fire_ts,
                                Some(&token_js),
                                Some("buy"),
                                opts.as_ref(),
                                KnownKeys::Set(old_key_set),
                            );
                            if old_possible {
                                let trigger_keys = self
                                    .init
                                    .buy_trigger_keys
                                    .as_deref()
                                    .unwrap_or(&[]);
                                let can_skip = ctx.fa.replicate_skipped_trigger_build(
                                    token_address,
                                    fire_ts,
                                    trigger_keys,
                                );
                                if can_skip {
                                    self.ensure_strategy_executions(state, token_address);
                                    ctx.fa.clear_buy_fire(token_address);
                                    self.buy_skipped_cheap += 1;
                                    return;
                                }
                                // 形状不满足快路径（有持仓/非快键/cheat 锚）：落入原完整构建
                            } else {
                                self.buy_skipped_cheap += 1;
                                return;
                            }
                        } else {
                            self.buy_skipped_cheap += 1;
                            return;
                        }
                    }
                    }
                }
            }
        }
        if is_bought && !staging_add {
            // Historical order: bought tokens skipped cheap screen and still
            // performed the full factor build before returning.
            if !use_trigger_map {
                let _ = ctx.fa.build_factor_map(token_address, fire_ts);
            }
            return;
        }
        // full / trigger factor build
        let factors = if use_trigger_map {
            ctx.fa
                .build_trigger_factor_map(token_address, fire_ts, self.init.buy_trigger_keys.as_deref())
        } else {
            ctx.fa.build_factor_map(token_address, fire_ts)
        };
        let Some(factors) = factors else {
            return;
        };
        let Some(token) = state.get_pool_token(token_address, Some("bsc")).cloned() else {
            return;
        };
        if token.status == "bought" && !staging_add {
            return;
        }
        self.evaluate_buy_path(
            token_address,
            &token,
            &factors,
            tick,
            fire_ts,
            use_trigger_map,
            ctx,
            state,
        );
    }

    fn hard_exit_hit_chain(
        &mut self,
        token_address: &str,
        factors: &FactorMap,
        tick_ts: f64,
        tick_now: f64,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) -> Option<HardExitKind> {
        // Convert the 490-key factor map to JsVal at most once per held tick
        // and reuse across all five non-stop-loss kinds (was one full
        // conversion per kind = 5× per held tick). When hard exits are
        // disabled the conversion is skipped entirely.
        let f_js = if self.init.sell_hard_exits_enabled
            && hard_exit_type_eligible(factors)
        {
            Some(factor_map_to_jsval(factors))
        } else {
            None
        };
        for kind in [
            HardExitKind::FirstBlock,
            HardExitKind::NoBuy,
            HardExitKind::SlamNoCover,
            HardExitKind::PostFillWash,
            HardExitKind::PostFillRtWave,
            HardExitKind::StopLoss,
        ] {
            if self.hard_exit_hit_with_js(
                kind,
                token_address,
                factors,
                f_js.as_ref(),
                tick_ts,
                tick_now,
                ctx,
                state,
            ) {
                return Some(kind);
            }
        }
        None
    }

    fn hard_exit_hit(
        &mut self,
        kind: HardExitKind,
        token_address: &str,
        factors: &FactorMap,
        tick_ts: f64,
        tick_now: f64,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) -> bool {
        let f_js = if matches!(kind, HardExitKind::StopLoss)
            || !self.init.sell_hard_exits_enabled
        {
            None
        } else {
            Some(factor_map_to_jsval(factors))
        };
        self.hard_exit_hit_with_js(
            kind,
            token_address,
            factors,
            f_js.as_ref(),
            tick_ts,
            tick_now,
            ctx,
            state,
        )
    }

    fn emit_hard_exit_sell(
        &mut self,
        kind: HardExitKind,
        token: &PoolToken,
        factors: &FactorMap,
        now_ts: f64,
        tick: Option<&ReplayTick>,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) -> TradeOutcome {
        let f_js = factor_map_to_jsval(factors);
        let strategy = match kind {
            HardExitKind::StopLoss => {
                let profit = factor_field_number(factors, "profitPercent").unwrap_or(f64::NAN);
                let cfg = self.init.stop_loss.hit_config();
                let hit = stop_loss_hit(&cfg, Some(profit), factor_field_number(factors, "realHoldDuration"));
                match hit.map(|h| h.kind) {
                    Some(StopLossKind::Price) => stop_loss_price_strategy(cfg.price_pct.unwrap_or(0.0)),
                    Some(StopLossKind::Time) => {
                        let mins = (self.init.stop_loss.time_sec.unwrap_or(0.0) / 60.0).round();
                        stop_loss_time_strategy(mins)
                    }
                    None => return TradeOutcome::fail("止损条件不满足"),
                }
            }
            HardExitKind::FirstBlock => {
                let mut view = RuntimeHardView { fa: ctx.fa, _state: state };
                let hit = first_block_exit_hit(
                    &mut view,
                    &token.token,
                    Some(&f_js),
                    self.init.sell_hard_exits_enabled,
                );
                if hit.is_none() {
                    return TradeOutcome::fail("首块清仓条件不满足");
                }
                first_block_exit_strategy()
            }
            HardExitKind::NoBuy => {
                let view = RuntimeHardView { fa: ctx.fa, _state: state };
                let hit = no_buy_exit_hit(
                    &view,
                    &token.token,
                    Some(&f_js),
                    now_ts,
                    self.init.sell_hard_exits_enabled,
                );
                let stats = view.post_fill_buy_stats(&token.token);
                match hit {
                    Some(h) => no_buy_exit_strategy(Some(&h), Some(h.elapsed_ms), Some(h.cum_buy_bnb)),
                    None => {
                        let _ = stats;
                        return TradeOutcome::fail("无新买盘条件不满足");
                    }
                }
            }
            HardExitKind::SlamNoCover => {
                let view = RuntimeHardView { fa: ctx.fa, _state: state };
                let hit = slam_no_cover_exit_hit(
                    &view,
                    &token.token,
                    Some(&f_js),
                    now_ts,
                    self.init.sell_hard_exits_enabled,
                );
                match hit {
                    Some(h) => slam_no_cover_exit_strategy(Some(&h)),
                    None => return TradeOutcome::fail("砸盘无承接条件不满足"),
                }
            }
            HardExitKind::PostFillWash => {
                let view = RuntimeHardView { fa: ctx.fa, _state: state };
                let hit = post_fill_wash_exit_hit(
                    &view,
                    &token.token,
                    Some(&f_js),
                    self.init.sell_hard_exits_enabled,
                );
                let stats = view.post_fill_wash_stats(&token.token);
                match hit {
                    Some(h) => post_fill_wash_exit_strategy(Some(&h), Some(h.pair_count_delta)),
                    None => {
                        let _ = stats;
                        return TradeOutcome::fail("对倒洗盘条件不满足");
                    }
                }
            }
            HardExitKind::PostFillRtWave => {
                let view = RuntimeHardView { fa: ctx.fa, _state: state };
                let hit = post_fill_rt_wave_exit_hit(
                    &view,
                    &token.token,
                    Some(&f_js),
                    now_ts,
                    self.init.sell_hard_exits_enabled,
                );
                let stats = view.post_fill_rt_wave_stats(&token.token, Some(now_ts));
                match hit {
                    Some(h) => post_fill_rt_wave_exit_strategy(Some(&h), Some(h.rt_wave_max)),
                    None => {
                        let _ = stats;
                        return TradeOutcome::fail("原数对倒波条件不满足");
                    }
                }
            }
        };
        let sv = strategy.to_jsval();
        let val = jsval_to_serde(&sv);
        self.emit_sell_signal_inner(
            token,
            &val,
            None,
            factors,
            now_ts,
            tick.and_then(replay_tick_block_number),
            None,
            None,
            ctx,
            state,
        )
    }

    fn evaluate_sell_path(
        &mut self,
        token: &PoolToken,
        factors: &FactorMap,
        tick: &ReplayTick,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) -> TradeOutcome {
        self.evaluate_sell_path_at(&token.token, Some(token), factors, tick.timestamp, Some(tick), ctx, state)
    }

    fn on_sell_debounce_fire(
        &mut self,
        token_address: &str,
        tick: Option<&Value>,
        fire_ts: f64,
        info: Option<&richer_core::sell_debounce::FireInfo>,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) {
        let Some(token) = state.get_pool_token(token_address, Some("bsc")).cloned() else {
            return;
        };
        if token.status != "bought" || state.buying_tokens.contains(token_address) {
            return;
        }
        let _ = self.reconfirm_and_sell_at(
            token_address,
            fire_ts,
            info,
            tick.and_then(tick_block_number_from_value),
            ctx,
            state,
        );
    }

    fn scan_stalled_sell_legs(&mut self, tick_ts: f64, ctx: &mut ReplayCtx, state: &mut ReplayState) {
        if !self.init.stalled_sell_leg_scan_enabled {
            return;
        }
        let pre_scan_ms = self.init.stalled_scan_after_sec * 1000.0;
        let holdings: Vec<String> = state.holdings.keys().cloned().collect();
        for addr in holdings {
            if state.selling_tokens.contains(&addr) || state.buying_tokens.contains(&addr) {
                continue;
            }
            let Some(token) = state.get_pool_token(&addr, Some("bsc")).cloned() else {
                continue;
            };
            if token.status != "bought" {
                continue;
            }
            let Some(st) = ctx.fa.get_state(&addr) else {
                continue;
            };
            let water = match (st.last_substantial_tick_at, st.last_tick_at) {
                (Some(a), _) => Some(a),
                (None, Some(b)) => Some(b),
                _ => None,
            };
            let Some(water_at) = water else {
                continue;
            };
            if tick_ts - water_at <= pre_scan_ms {
                continue;
            }
            if let Some(factors) = ctx.fa.build_factor_map(&addr, tick_ts) {
                let _ = self.evaluate_sell_path_at(&addr, None, &factors, tick_ts, None, ctx, state);
            }
        }
    }

    fn scan_burst_cooldown(&mut self, now_ts: f64, ctx: &mut ReplayCtx, state: &mut ReplayState) {
        let Some(cfg) = self.init.burst_cooldown_config.clone() else {
            return;
        };
        let holdings: Vec<String> = state.holdings.keys().cloned().collect();
        for addr in holdings {
            if state.selling_tokens.contains(&addr) || state.buying_tokens.contains(&addr) {
                continue;
            }
            let Some(token) = state.get_pool_token(&addr, Some("bsc")).cloned() else {
                continue;
            };
            if token.status != "bought" {
                continue;
            }
            let view = ctx.fa.burst_cooldown_view(&addr, Some(&cfg));
            let Some(verdict) = richer_core::fa_pure_monitors::evaluate_burst_cooldown(
                view.as_ref(),
                now_ts,
                &cfg,
            ) else {
                continue;
            };
            match verdict {
                richer_core::fa_pure_monitors::BurstCooldownVerdict::Release { .. } => {
                    ctx.fa.clear_burst_cooldown(&addr);
                }
                richer_core::fa_pure_monitors::BurstCooldownVerdict::Sell {
                    batch,
                    reason,
                    info,
                } => {
                    let Some(factors) = ctx.fa.build_factor_map(&addr, now_ts) else {
                        continue;
                    };
                    let desc = burst_cooldown_desc(&batch, &cfg, &info);
                    let mut burst_info = Map::new();
                    burst_info.insert("batch".into(), Value::String(info.batch.clone()));
                    burst_info.insert("w1Bnb".into(), json!(info.w1_bnb));
                    burst_info.insert("w2Bnb".into(), json!(info.w2_bnb));
                    burst_info.insert("crewSize".into(), Value::from(info.crew_size));
                    burst_info.insert("elapsedSec".into(), Value::from(info.elapsed_sec));
                    burst_info.insert("reason".into(), Value::String(reason.clone()));
                    let info_val = Value::Object(burst_info);
                    let strat = burst_cooldown_strategy(
                        &desc,
                        JsVal::from_json_value(&info_val),
                    )
                    .to_jsval();
                    let val = jsval_to_serde(&strat);
                    let _ = self.emit_sell_signal_inner(
                        &token,
                        &val,
                        None,
                        &factors,
                        now_ts,
                        None,
                        None,
                        None,
                        ctx,
                        state,
                    );
                }
            }
        }
    }

    fn scan_holdings_stop_loss(&mut self, now_ts: f64, ctx: &mut ReplayCtx, state: &mut ReplayState) {
        if !(self.init.stop_loss.price_pct.is_some() || self.init.stop_loss.time_sec.is_some()) {
            return;
        }
        let holdings: Vec<String> = state
            .holdings
            .keys()
            .cloned()
            .collect();
        for addr in holdings {
            if state.selling_tokens.contains(&addr) || state.buying_tokens.contains(&addr) {
                continue;
            }
            let Some(token) = state.get_pool_token(&addr, Some("bsc")).cloned() else {
                continue;
            };
            if token.status != "bought" {
                continue;
            }
            let Some(factors) = ctx.fa.build_factor_map(&addr, now_ts) else {
                continue;
            };
            if self.hard_exit_hit(
                HardExitKind::StopLoss,
                &addr,
                &factors,
                now_ts,
                now_ts,
                ctx,
                state,
            ) {
                let _ = self.emit_hard_exit_sell(
                    HardExitKind::StopLoss,
                    &token,
                    &factors,
                    now_ts,
                    None,
                    ctx,
                    state,
                );
            }
        }
    }

    fn emit_sell_signal(
        &mut self,
        token: &PoolToken,
        strategy: &Value,
        factors: &FactorMap,
        now_ts: f64,
        tick: Option<&ReplayTick>,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) -> TradeOutcome {
        self.emit_sell_signal_inner(
            token,
            strategy,
            None,
            factors,
            now_ts,
            tick.and_then(replay_tick_block_number),
            None,
            None,
            ctx,
            state,
        )
    }

    fn force_sell_one(
        &mut self,
        request: &ForceSellRequest,
        ctx: &mut ReplayCtx,
        state: &mut ReplayState,
    ) -> ForceSellOutcome {
        let addr = request.token_address.clone();
        let mut metadata = Map::new();
        metadata.insert("price".into(), Value::from(request.price));
        metadata.insert("reason".into(), Value::String("回放结束强平".into()));
        metadata.insert("strategyId".into(), Value::String("force_sell".into()));
        metadata.insert("strategyName".into(), Value::String("回放结束强平".into()));
        let base_factors_val = request
            .factors
            .as_ref()
            .map(|f| factor_map_to_jsval(f))
            .unwrap_or(JsVal::Object(Arc::new(Vec::new())));
        let rsi_snapshot = ctx.fa.rsi_factors(&addr);
        let lifecycle_meta = self.token_lifecycle_meta(&addr);
        let token_type = lifecycle_meta
            .as_ref()
            .and_then(|m| m.get("tokenType"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let factors_val = richer_engine::factor_adapter::inject_synthetic_into_jsval(
            &base_factors_val,
            token_type.as_deref(),
            rsi_snapshot.as_ref(),
        );
        let trend = build_factor_values_for_time_series(&factors_val);
        metadata.insert("trendFactors".into(), trend);
        if let Some(lc) = &lifecycle_meta {
            metadata.insert("tokenLifecycle".into(), lc.clone());
        }
        let symbol = if request.symbol.is_empty() {
            addr.clone()
        } else {
            request.symbol.clone()
        };
        let row = match build_signal_row(
            &*self.ids,
            &self.init.experiment_id,
            &addr,
            &symbol,
            "SELL",
            "sell",
            80.0,
            "回放结束强平",
            Value::Object(metadata),
            request.last_ts,
        ) {
            Ok(r) => r,
            Err(e) => {
                ctx.logger.log(
                    LogLevel::Error,
                    Some(&self.init.experiment_id),
                    "BacktestEngine",
                    &format!("强平信号保存失败 | {} {}", symbol, e),
                );
                return ForceSellOutcome::default();
            }
        };
        let signal_id = row
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        ctx.sink.add_signal_insert(row);
        let timestamp_str = crate::time_iso::to_iso_string(request.last_ts).unwrap_or_default();
        let mut tmeta = Map::new();
        tmeta.insert("signalId".into(), Value::String(signal_id.clone()));
        tmeta.insert("timestamp".into(), Value::String(timestamp_str));
        tmeta.insert(
            "buyPrice".into(),
            request
                .buy_price
                .map(Value::from)
                .unwrap_or(Value::Null),
        );
        tmeta.insert(
            "profitPercent".into(),
            request
                .profit_percent
                .map(Value::from)
                .unwrap_or(Value::Null),
        );
        tmeta.insert(
            "holdDuration".into(),
            request
                .hold_duration
                .map(Value::from)
                .unwrap_or(Value::Null),
        );
        tmeta.insert("sellPercentage".into(), Value::from(request.sell_percentage));
        let (exec_price_usd, _exec_price_bnb) =
            self.execution_fill_price(&addr, None, false, request.price, 0.0);
        let result = self.exec.execute_sell(
            &addr,
            &symbol,
            exec_price_usd,
            request.sell_percentage,
            Some(&signal_id),
            None,
            Value::Object(tmeta),
            Some(request.last_ts),
            ctx.sink,
        );
        if result.executed_attempt {
            state.metrics.total_trades += 1;
            if result.success {
                state.metrics.successful_trades += 1;
            } else {
                state.metrics.failed_trades += 1;
            }
        }
        if result.success {
            sync_token_cards(state, &addr, 0.0, self.cards_enabled);
            self.sync_state_from_exec(state);
            if result.fully_closed {
                let chain = Some("bsc");
                if let Some(bt) = state
                    .get_pool_token(&addr, Some("bsc"))
                    .and_then(|t| t.buy_time)
                {
                    let (ret, pnl) = result.close_return.unwrap_or((0.0, 0.0));
                    state.token_pool.add_completed_pair(
                        &addr,
                        chain,
                        richer_engine::token_pool::CompletedPair {
                            buy_time: Some(bt),
                            sell_time: Some(request.last_ts),
                            return_rate: Some(ret),
                            pnl: Some(pnl),
                        },
                    );
                }
                let clk = CtxClock { clock: &*ctx.clock, site: ClockSite::TokenPoolSoldAt };
                state.token_pool.mark_as_sold(&addr, chain, &clk);
                state.holdings.shift_remove(&addr);
                ctx.sink.add_token_status_update_direct(&addr, "sold");
                ctx.fa.clear_buy_state(&addr, "default");
            }
            ctx.sink.add_signal_update(
                Value::String(signal_id),
                build_signal_status_update("executed", None),
            );
            ForceSellOutcome {
                signal_saved: true,
                executed: true,
            }
        } else {
            ForceSellOutcome {
                signal_saved: true,
                executed: false,
            }
        }
    }

    fn drain_inflight(&mut self, _state: &mut ReplayState) {}
}

#[cfg(test)]
mod round3_runtime_tests {
    use super::*;

    fn rtick(token: &str, i: usize) -> ReplayTick {
        ReplayTick {
            token_address: token.to_string(),
            trade_type: if i % 2 == 0 { "buy".into() } else { "sell".into() },
            trader_address: format!("0xtrader{}", i % 7),
            sender_address: if i % 3 == 0 { None } else { Some(format!("0xsender{}", i % 5)) },
            price_bnb: if i % 11 == 0 { -0.0 } else { 0.001 + (i as f64) * 0.0001 },
            price_usd: if i % 4 == 0 { None } else { Some(1.5 + i as f64) },
            bnb_amount: if i % 17 == 0 { f64::NAN } else { 0.05 + i as f64 },
            token_amount: (i as f64) * 100.5,
            block_number: if i % 13 == 0 { f64::NAN } else { 1000.0 + i as f64 },
            block_number_raw: if i % 13 == 0 { Value::Null } else { json!(1000 + i as i64) },
            timestamp: 1_797_234_600_000.0 + (i as f64) * 37.0,
            tx_hash: format!("0x{:064x}", i + 1),
            log_index: if i % 9 == 0 { f64::NAN } else { (i % 5) as f64 },
            log_index_raw: if i % 9 == 0 { Value::Null } else { json!(i % 5) },
            price_outlier: if i % 6 == 0 { json!("yes") } else { json!(false) },
            platform: if i % 2 == 0 { "flap".into() } else { "fourmeme".into() },
            quote_token: if i % 5 == 0 { Some("0xquote".into()) } else { None },
            vt: if i % 8 == 0 { None } else if i % 8 == 1 { Some(f64::NAN) } else { Some(1_797_234_599_900.0 + i as f64 * 5.0) },
            block_time: if i % 7 == 0 { None } else { Some(format!("2026-12-23T00:00:{:02}.000Z", i % 60)) },
        }
    }

    fn legacy_row(t: &ReplayTick, synth_block_time: bool) -> JsonValue {
        let mut v = t.to_json();
        if let Some(vt) = t.vt {
            if let Some(m) = v.as_object_mut() {
                m.insert(
                    "vt".into(),
                    if vt.is_finite() {
                        serde_json::Number::from_f64(vt).map(Value::Number).unwrap_or(Value::Null)
                    } else {
                        Value::Null
                    },
                );
            }
        }
        if let Some(bt) = &t.block_time {
            if let Some(m) = v.as_object_mut() {
                m.insert("block_time".into(), Value::String(bt.clone()));
            }
        }
        if synth_block_time && t.block_time.is_none() {
            if let Some(obj) = v.as_object_mut() {
                if let Ok(iso) = crate::time_iso::to_iso_string(t.timestamp) {
                    obj.insert("block_time".into(), Value::String(iso));
                }
            }
        }
        js_json::parse_json(&v.to_string()).unwrap_or(JsonValue::Null)
    }

    fn assert_jsval_eq(a: &JsVal, b: &JsVal, path: &str) {
        match (a, b) {
            (JsVal::Undefined, JsVal::Undefined) | (JsVal::Null, JsVal::Null) => {}
            (JsVal::Bool(x), JsVal::Bool(y)) => assert_eq!(x, y, "{path}"),
            (JsVal::Number(x), JsVal::Number(y)) => {
                assert_eq!(x.to_bits(), y.to_bits(), "{path} bits {x} vs {y}")
            }
            (JsVal::String(x), JsVal::String(y)) => assert_eq!(x, y, "{path}"),
            (JsVal::Array(x), JsVal::Array(y)) => {
                assert_eq!(x.len(), y.len(), "{path}");
                for (i, (xi, yi)) in x.iter().zip(y.iter()).enumerate() {
                    assert_jsval_eq(xi, yi, &format!("{path}[{i}]"));
                }
            }
            (JsVal::Object(x), JsVal::Object(y)) => {
                assert_eq!(x.len(), y.len(), "{path}");
                for (i, ((kx, vx), (ky, vy))) in x.iter().zip(y.iter()).enumerate() {
                    assert_eq!(kx, ky, "{path} key[{i}]");
                    assert_jsval_eq(vx, vy, &format!("{path}.{kx}"));
                }
            }
            _ => assert!(
                false,
                "kind mismatch {path}: {a:?} vs {b:?}"
            ),
        }
    }

    #[test]
    fn tick_json_and_jsval_helpers_match_legacy_pipeline() {
        for i in 0..300 {
            let t = rtick(&format!("0x{:040x}", i % 17), i);
            let legacy_json = legacy_row(&t, false);
            let fast_json = replay_tick_to_jsonvalue(&t, false);
            assert_eq!(format!("{fast_json:?}"), format!("{legacy_json:?}"), "json synth=false i={i}");

            let legacy_json_bt = legacy_row(&t, true);
            let legacy_q = js_json_to_jsval(&legacy_json_bt);
            let fast_q = replay_tick_to_jsval(&t, true);
            assert_jsval_eq(&fast_q, &legacy_q, &format!("jsval i={i}"));
        }
    }

    #[test]
    fn build_pull_index_matches_linear_reference_order_and_rows() {
        let mut ticks = Vec::new();
        for i in 0..900 {
            let tok = format!("0x{:040x}", ((i * 37) % 61) as usize);
            ticks.push(rtick(&tok, i));
        }
        // include an uppercase-address tick (lowercase_key path)
        let mut up = rtick("0xAbCdEf", 901);
        up.token_address = "0xAbCdEf".into();
        ticks.push(up);

        let mut expected: Vec<(String, Vec<JsonValue>)> = Vec::new();
        for t in &ticks {
            let jv = legacy_row(t, false);
            let key = t.token_address.to_lowercase();
            if let Some((_, rows)) = expected.iter_mut().find(|(k, _)| *k == key) {
                rows.push(jv);
            } else {
                expected.push((key, vec![jv]));
            }
        }
        let got = build_pull_index(&ticks);
        assert_eq!(got.len(), expected.len());
        for (gi, ei) in got.iter().zip(expected.iter()) {
            assert_eq!(gi.0, ei.0);
            assert_eq!(gi.1.len(), ei.1.len());
            for (gr, er) in gi.1.iter().zip(ei.1.iter()) {
                assert_eq!(format!("{gr:?}"), format!("{er:?}"));
            }
        }
    }
}

#[cfg(test)]
mod perf_guard_tests {
    use super::*;

    #[test]
    fn hard_exit_type_eligible_matches_predicate_type_gates() {
        let mut m = FactorMap::new();
        assert!(!hard_exit_type_eligible(&m)); // missing → false
        m.fields.insert(
            "boughtByPointType".into(),
            richer_fa::types::FactorValue::StrOwned("high_hold_retail".into()),
        );
        assert!(!hard_exit_type_eligible(&m));
        m.fields.insert(
            "boughtByPointType".into(),
            richer_fa::types::FactorValue::StrOwned("market_maker_regular_pit".into()),
        );
        assert!(hard_exit_type_eligible(&m));
        m.fields.insert(
            "boughtByPointType".into(),
            richer_fa::types::FactorValue::StrOwned("market_maker_low_pit".into()),
        );
        assert!(hard_exit_type_eligible(&m));
        m.fields.insert(
            "boughtByPointType".into(),
            richer_fa::types::FactorValue::Null,
        );
        assert!(!hard_exit_type_eligible(&m));
    }
}


#[cfg(test)]
mod tax_filter_runtime_tests {
    use super::*;
    use richer_core::tax_filter::TaxFilterConfig;
    use richer_fa::types::FactorMap;

    #[test]
    fn tax_filter_allows_missing_rejects_fail_closed() {
        let filter = Some(TaxFilterConfig { max_round_trip_bps: 600.0 });
        let empty = FactorMap::new();
        assert!(!tax_filter_allows_factors(filter, &empty));
        let mut m = FactorMap::new();
        m.insert_number("taxRoundTripBps", 600.0);
        assert!(tax_filter_allows_factors(filter, &m));
        let mut m2 = FactorMap::new();
        m2.insert_number("taxRoundTripBps", 600.1);
        assert!(!tax_filter_allows_factors(filter, &m2));
        assert!(tax_filter_allows_factors(None, &empty));
    }
}
