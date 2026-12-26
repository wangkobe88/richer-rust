//! Unified v2 gate-layer orchestration (`_gateLayerEvaluate`, §5.3).
//!
//! Shared with M2 (frozen path `richer-engine::abstract::gate_orchestrator`).
//!
//! Production adapters (landed after M3 factor-checks owner):
//! - [`FactorChecksGateKernel`] delegates `GateDecisionKernel` to
//!   `richer_analysis::factor_checks::gate_layer::*` + `tpa_gate::build_tpa_factors_snapshot_val`.
//! - [`AnalysisGateServices`] wraps the landed M3 `BuyPointCheckService` /
//!   `CheatCheckService` / optional `TpaGateService`.
//! Tests script the ports for service-side edge cases and also exercise the real
//! kernel + real services (zero DB/network/clock).
//!
//! Locks: service call order/counts, usage pruning (unused gates are never
//! called), TPA laziness, FP arm options, cheat `{}` args, BP plan flags,
//! `deferWriteRow` (live only), five-section + gateLayer metadata payload.

use richer_strategy::strategy::value::JsVal;
use serde_json::Value;

/// Dynamic `GateServices` construction seam. When injected and
/// `ports.gate_services` is `None`, the engine calls [`Self::create`] once
/// after resolving the strategy pack, passing the resolved `modules` object
/// (or `None` when the pack declares no modules). Production uses this to
/// derive `GateModuleFlags` from the real pack instead of build-time defaults.
pub trait GateServicesFactory {
    fn create(
        &self,
        ws_merged: &Value,
        modules: Option<&JsVal>,
        experiment_config: &Value,
    ) -> Result<Box<dyn GateServices>, String>;
}

/// Gate-layer service call surface (M3 `BuyPointCheckService` / `CheatCheckService` / `TpaGateService`).
pub trait GateServices {
    fn prepare_gate_layer(
        &mut self,
        token_address: &str,
        meta: &JsVal,
        context: &JsVal,
        opts: &JsVal,
    ) -> JsVal;

    fn evaluate_factor_pre_buy(
        &mut self,
        token_address: &str,
        meta: &JsVal,
        context: &JsVal,
        opts: &JsVal,
    ) -> Result<JsVal, String>;

    fn evaluate_act_front(
        &mut self,
        token_address: &str,
        meta: &JsVal,
        context: &JsVal,
        opts: &JsVal,
    ) -> JsVal;

    fn gate_buy_point(
        &mut self,
        token_address: &str,
        arg1: &JsVal,
        arg2: &JsVal,
        arg3: &JsVal,
    ) -> Result<JsVal, String>;

    fn tpa_evaluate(&mut self, input: &JsVal) -> Result<JsVal, String>;

    fn evaluate_factor_bp(
        &mut self,
        prep: &JsVal,
        context: &JsVal,
        opts: &JsVal,
    ) -> Result<JsVal, String>;

    /// Whether a TPA service instance is wired (JS `_tpaGateService` present).
    /// When false the orchestrator emits `{status:'fail',reason:'tpa_service_absent',lines:null}`
    /// without calling `tpa_evaluate`.
    fn has_tpa_service(&self) -> bool {
        true
    }
    /// Engine-side memory ring pull wiring: BP gate (`_gateLayerPullTicks`).
    fn set_pull_ticks(
        &mut self,
        _pull: Option<Box<dyn richer_analysis::buy_point::service::PullTicks>>,
    ) {
    }
    /// Engine-side memory ring pull wiring: cheat gate (`_cheatRingPull`).
    fn set_cheat_pull_ticks(
        &mut self,
        _pull: Option<Box<dyn richer_analysis::cheat_service::types::PullTicksSource>>,
    ) {
    }
}

/// Side-effect sink for the gate layer's coupled writes/projections (§5.3 step 13).
pub trait GateLayerEffects {
    fn queue_signal_metadata_write(&mut self, signal_id: &str, metadata: &JsVal);
    fn update_signal_status_failed(
        &mut self,
        signal_id: Option<&str>,
        status_update: &JsVal,
    );
    fn set_factor_pre_buy_factors(&mut self, token_address: &str, projection: &JsVal);
}

/// No-op effects sink.
pub struct NoopGateLayerEffects;

impl GateLayerEffects for NoopGateLayerEffects {
    fn queue_signal_metadata_write(&mut self, _signal_id: &str, _metadata: &JsVal) {}
    fn update_signal_status_failed(&mut self, _signal_id: Option<&str>, _update: &JsVal) {}
    fn set_factor_pre_buy_factors(&mut self, _token_address: &str, _projection: &JsVal) {}
}

/// Pure decision kernel port (to be backed by `richer-analysis::factor_checks::gate_layer`).
pub trait GateDecisionKernel {
    fn resolve_activation(&self, policy: &JsVal) -> JsVal;
    fn gate_usage(&self, activation: &JsVal) -> JsVal;
    fn fp_effective_pass(&self, activation: &JsVal, prep: &JsVal, fp: &JsVal) -> bool;
    fn bp_plan(
        &self,
        activation: &JsVal,
        prep: &JsVal,
        fp: &JsVal,
        tpa: &JsVal,
        af: &JsVal,
        cheat: &JsVal,
    ) -> JsVal;
    fn decide(
        &self,
        activation: &JsVal,
        prep: &JsVal,
        fp: &JsVal,
        tpa: &JsVal,
        af: &JsVal,
        cheat: &JsVal,
        bp: &JsVal,
        pass_levels: &JsVal,
    ) -> Result<JsVal, String>;
    fn build_section(
        &self,
        activation: &JsVal,
        prep: &JsVal,
        rows: &JsVal,
        primary: &JsVal,
        pass: bool,
        point_type_info: &JsVal,
    ) -> JsVal;

    /// Optional `buildTpaFactorsSnapshot(tpa)` (only `assessed` yields a value).
    fn tpa_factors_snapshot(&self, _tpa: &JsVal) -> Option<JsVal> {
        None
    }
}

#[derive(Debug, Clone)]
pub struct GateLayerContext {
    pub anchor_ms: Option<f64>,
    pub fire_price_bnb: Option<f64>,
    pub strategy_name: Option<String>,
    pub signal_created_at: Option<f64>,
    pub point_type_policy: JsVal,
    pub fire_factors: JsVal,
    pub point_type_info: JsVal,
}

impl GateLayerContext {
    pub fn new(point_type_policy: JsVal, fire_factors: JsVal) -> Self {
        Self {
            anchor_ms: None,
            fire_price_bnb: None,
            strategy_name: None,
            signal_created_at: None,
            point_type_policy,
            fire_factors,
            point_type_info: JsVal::Null,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GateLayerOutcome {
    pub pass: bool,
    pub reason: JsVal,
    pub primary: JsVal,
    pub t189_sbw_burst: bool,
    pub activation: JsVal,
    pub gate_layer: JsVal,
    pub sections: JsVal,
    /// `dec.statusUpdate` (present only when the decision produced one, e.g. FP
    /// reject / AF reject / BP fail) — caller/effects must write signal failed.
    pub status_update: Option<JsVal>,
    /// `dec.faProjection` (present only when FP was assessed) — FA projection
    /// `{blocked:0|1, reason}`; must reach FA `setFactorPreBuyFactors`.
    pub fa_projection: Option<JsVal>,
    /// five sections + `gateLayer` (+ optional `tpaFactors`) combined metadata
    /// payload, gated by `if (signalId)` (JS): `None` when `signal_id` is None.
    pub meta_update: Option<JsVal>,
}

/// 门层观察模式激活策略：FP 全部臂（regular + 全部显式激活臂）都算，AF1/作弊/BP 全开，
/// 让信号页能看到所有因子门在这个场景上的命中情况。
pub fn observe_only_policy() -> JsVal {
    let mut seen = std::collections::HashSet::new();
    let arms: Vec<JsVal> = richer_analysis::factor_checks::arm_codes()
        .into_iter()
        .filter(|c| seen.insert(*c))
        .map(JsVal::str)
        .collect();
    JsVal::object_pairs([
        ("factorCheckArms", JsVal::str("all")),
        ("factorCheckArmActivate", JsVal::array(arms)),
        ("actFront", JsVal::str("active")),
        ("cheatCheck", JsVal::str("active")),
        ("buyPoint", JsVal::str("full")),
    ])
}

/// 门层观察模式：保留统一门层的全部计算结果/门行（gateLayer 原 pass/primary/rows 如实留痕），
/// 但把决策改为放行、清掉 failed 状态更新与 FA 归因投影，并写入 observeOnly 标记供信号页识别。
pub fn mark_gate_observe_only(mut outcome: GateLayerOutcome) -> GateLayerOutcome {
    let set_bool = |v: &JsVal, key: &str, val: JsVal| -> JsVal {
        match v {
            JsVal::Object(arc) => {
                let mut entries = arc.as_ref().clone();
                if let Some(pos) = entries.iter().position(|(k, _)| k == key) {
                    entries[pos].1 = val;
                } else {
                    entries.push((key.to_string(), val));
                }
                JsVal::Object(std::sync::Arc::new(entries))
            }
            other => other.clone(),
        }
    };
    outcome.gate_layer = set_bool(&outcome.gate_layer, "observeOnly", JsVal::Bool(true));
    if let Some(meta) = outcome.meta_update.as_ref() {
        let mut updated = meta.clone();
        if let JsVal::Object(arc) = meta {
            let mut entries = arc.as_ref().clone();
            if let Some(pos) = entries.iter().position(|(k, _)| k == "gateLayer") {
                entries[pos].1 = outcome.gate_layer.clone();
            }
            if let Some(pos) = entries.iter().position(|(k, _)| k == "gateLayerObserveOnly") {
                entries[pos].1 = JsVal::Bool(true);
            } else {
                entries.push(("gateLayerObserveOnly".to_string(), JsVal::Bool(true)));
            }
            updated = JsVal::Object(std::sync::Arc::new(entries));
        }
        outcome.meta_update = Some(updated);
    }
    outcome.pass = true;
    outcome.status_update = None;
    outcome.fa_projection = None;
    outcome
}

/// 实验配置 `fourmemeWs.gateLayerEnforcedGates` 条目：在标准门层（含观察模式全量
/// 122 门）算完后逐个评估的强制因子门（命中即拒买，不受 `gateLayerObserveOnly` 影响）。
/// 未命中照常观察放行；命中时写入门层 rows/metadata 并成为 primary 拒因。
#[derive(Debug, Clone, PartialEq)]
pub struct EnforcedGateRule {
    pub code: String,
    pub label: String,
    pub category: String,
    pub condition: String,
    pub value_key: Option<String>,
    pub value_unit: String,
    pub line: String,
}

/// 解析并校验 `fourmemeWs.gateLayerEnforcedGates`（缺席/null → 空；形状/语法/未知因子/重复 code → Err fail-loud）。
pub fn parse_enforced_gates(ws_cfg: &Value) -> Result<Vec<EnforcedGateRule>, String> {
    let arr = match ws_cfg.get("gateLayerEnforcedGates") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(a)) => a,
        Some(_) => return Err("gateLayerEnforcedGates 必须是数组".to_string()),
    };
    let mut out: Vec<EnforcedGateRule> = Vec::new();
    let mut available: Option<richer_strategy::FactorKeySet> = None;
    for (i, item) in arr.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| format!("gateLayerEnforcedGates[{i}] 必须是对象"))?;
        let get_str = |k: &str| -> Option<String> {
            obj.get(k)
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let code = get_str("code")
            .ok_or_else(|| format!("gateLayerEnforcedGates[{i}] 缺少 code"))?;
        let condition = get_str("condition")
            .ok_or_else(|| format!("gateLayerEnforcedGates[{i}] ({code}) 缺少 condition"))?;
        let label = get_str("label").unwrap_or_else(|| code.clone());
        let category = get_str("category").unwrap_or_else(|| "organized".to_string());
        let value_key = get_str("valueKey");
        let value_unit = obj
            .get("valueUnit")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let line = get_str("line").unwrap_or_else(|| condition.clone());
        if out.iter().any(|r| r.code == code) {
            return Err(format!("gateLayerEnforcedGates code 重复: {code}"));
        }
        let ev = richer_strategy::ConditionEvaluator::new();
        let ast = ev
            .parse_condition(&condition)
            .map_err(|e| format!("gateLayerEnforcedGates[{i}] ({code}) 条件解析失败: {}", e.message()))?;
        let keys = available.get_or_insert_with(|| {
            let mut k = richer_strategy::FactorKeySets::baseline().fa;
            k.insert_str("tokenType");
            for key in richer_core::rsi::SYNTHETIC_RSI_FACTOR_KEYS {
                k.insert_str(key);
            }
            for key in richer_core::synthetic::SYNTHETIC_DERIVED_FACTOR_KEYS {
                k.insert_str(key);
            }
            k
        });
        let vres = ev.validate_condition(&ast, keys);
        if !vres.valid {
            return Err(format!(
                "gateLayerEnforcedGates[{i}] ({code}) 条件非法: {}",
                vres.errors.join("; ")
            ));
        }
        out.push(EnforcedGateRule {
            code,
            label,
            category,
            condition,
            value_key,
            value_unit,
            line,
        });
    }
    Ok(out)
}

fn js_obj_set(mut v: JsVal, key: &str, val: JsVal) -> JsVal {
    match &mut v {
        JsVal::Object(arc) => {
            let mut entries = arc.as_ref().clone();
            if let Some(pos) = entries.iter().position(|(k, _)| k == key) {
                entries[pos].1 = val;
            } else {
                entries.push((key.to_string(), val));
            }
            JsVal::Object(std::sync::Arc::new(entries))
        }
        _ => v,
    }
}

fn summarize_rows(rows: &[JsVal]) -> JsVal {
    let mut total = 0usize;
    let mut activated = 0usize;
    let mut hit = 0usize;
    let mut blocked = 0usize;
    let mut value_gates = 0usize;
    for r in rows {
        total += 1;
        if matches!(&r.prop("activated"), JsVal::Bool(true)) {
            activated += 1;
        }
        if matches!(&r.prop("hit"), JsVal::Bool(true)) {
            hit += 1;
        }
        if matches!(&r.prop("blocked"), JsVal::Bool(true)) {
            blocked += 1;
        }
        if matches!(&r.prop("hit"), JsVal::Null) {
            value_gates += 1;
        }
    }
    JsVal::object_pairs([
        ("total", JsVal::Number(total as f64)),
        ("activated", JsVal::Number(activated as f64)),
        ("hit", JsVal::Number(hit as f64)),
        ("blocked", JsVal::Number(blocked as f64)),
        ("valueGates", JsVal::Number(value_gates as f64)),
    ])
}

fn format_gate_value(rule: &EnforcedGateRule, fire_factors: &JsVal) -> String {
    match &rule.value_key {
        None => "-".to_string(),
        Some(key) => match fire_factors.prop(key) {
            JsVal::Null | JsVal::Undefined => "-".to_string(),
            JsVal::Number(n) if !n.is_finite() => "-".to_string(),
            other => format!("{}={}{}", key, other.js_to_string(), rule.value_unit),
        },
    }
}

/// 在标准门层结果之上评估强制因子门：追加门行（hit/blocked/activated）并更新
/// `factorCheck.gates/pass/reason/rawHits` 与 `gateLayer.pass/primary/summary`。
/// 返回 `(outcome, any_hit)`；调用方在 `!any_hit` 时再走观察模式放行。
pub fn apply_enforced_gate_rules(
    mut outcome: GateLayerOutcome,
    rules: &[EnforcedGateRule],
    fire_factors: &JsVal,
) -> Result<(GateLayerOutcome, bool), String> {
    if rules.is_empty() {
        return Ok((outcome, false));
    }
    let fr_val = fire_factors.to_js_value();
    let fr = richer_strategy::FactorResults::from_js_value(&fr_val);
    let ev = richer_strategy::ConditionEvaluator::new();
    let mut evaluated: Vec<(&EnforcedGateRule, bool)> = Vec::with_capacity(rules.len());
    for rule in rules {
        let hit = ev
            .evaluate_str(&rule.condition, &fr)
            .map_err(|e| format!("因子门 {} 评估失败: {}", rule.code, e.message()))?;
        evaluated.push((rule, hit));
    }
    let any_hit = evaluated.iter().any(|(_, h)| *h);
    let first_hit_code = evaluated
        .iter()
        .find(|(_, h)| *h)
        .map(|(r, _)| r.code.clone());

    // 追加门行到 factorCheck.gates（与 FP 行同形状：id/hit/code/line/group/label/value/source/blocked/category/activated）
    let factor_check_old = outcome.sections.prop("factorCheck");
    let old_gates: Vec<JsVal> = match factor_check_old.prop("gates") {
        JsVal::Array(a) => a.as_ref().clone(),
        _ => Vec::new(),
    };
    let mut new_rows: Vec<JsVal> = old_gates.clone();
    let mut hit_codes: Vec<String> = Vec::new();
    for (rule, hit) in &evaluated {
        let value = format_gate_value(rule, fire_factors);
        let row = JsVal::object_pairs([
            ("id".to_string(), JsVal::str(rule.code.clone())),
            ("hit".to_string(), JsVal::Bool(*hit)),
            ("code".to_string(), JsVal::str(rule.code.clone())),
            ("line".to_string(), JsVal::str(rule.line.clone())),
            ("group".to_string(), JsVal::str("fp")),
            ("label".to_string(), JsVal::str(rule.label.clone())),
            ("value".to_string(), JsVal::String(value)),
            ("source".to_string(), JsVal::str("gate")),
            ("blocked".to_string(), JsVal::Bool(*hit)),
            ("category".to_string(), JsVal::str(rule.category.clone())),
            ("activated".to_string(), JsVal::Bool(true)),
        ]);
        new_rows.push(row);
        if *hit {
            hit_codes.push(rule.code.clone());
        }
    }
    let gates_new = JsVal::array(new_rows.clone());
    let summary_new = summarize_rows(&new_rows);

    // factorCheck 段（sections 与 meta_update 各有一份）
    let mut factor_check_new = js_obj_set(factor_check_old.clone(), "gates", gates_new.clone());
    if let Some(code) = &first_hit_code {
        factor_check_new = js_obj_set(factor_check_new, "pass", JsVal::Bool(false));
        factor_check_new = js_obj_set(
            factor_check_new,
            "reason",
            JsVal::str(code.clone()),
        );
        let mut raw_hits: Vec<JsVal> = match factor_check_old.prop("rawHits") {
            JsVal::Array(a) => a.as_ref().clone(),
            _ => Vec::new(),
        };
        for c in &hit_codes {
            let already = raw_hits
                .iter()
                .any(|v| matches!(v, JsVal::String(s) if s == c));
            if !already {
                raw_hits.push(JsVal::str(c.clone()));
            }
        }
        factor_check_new =
            js_obj_set(factor_check_new, "rawHits", JsVal::array(raw_hits));
    }
    outcome.sections = js_obj_set(outcome.sections.clone(), "factorCheck", factor_check_new.clone());

    // gateLayer 段
    let mut gate_layer = js_obj_set(outcome.gate_layer.clone(), "summary", summary_new);
    if let Some(code) = &first_hit_code {
        let reason_code = format!("factor_gate_{code}");
        gate_layer = js_obj_set(gate_layer, "pass", JsVal::Bool(false));
        gate_layer = js_obj_set(
            gate_layer,
            "primary",
            JsVal::object_pairs([
                ("gate".to_string(), JsVal::str("fp")),
                ("code".to_string(), JsVal::String(reason_code.clone())),
            ]),
        );
        outcome.pass = false;
        outcome.reason = JsVal::String(format!("因子门拒买（{}）", code));
        outcome.primary = JsVal::object_pairs([
            ("gate".to_string(), JsVal::str("fp")),
            ("code".to_string(), JsVal::String(reason_code.clone())),
        ]);
        outcome.status_update = Some(JsVal::object_pairs([
            ("message".to_string(), JsVal::String(format!("因子门拒买: {}", code))),
            ("reason".to_string(), JsVal::String(reason_code)),
        ]));
        outcome.fa_projection = Some(JsVal::object_pairs([
            ("blocked".to_string(), JsVal::Number(1.0)),
            ("reason".to_string(), JsVal::str(code.clone())),
        ]));
    }
    outcome.gate_layer = gate_layer.clone();

    if let Some(meta) = outcome.meta_update.as_ref() {
        let meta_new = js_obj_set(meta.clone(), "factorCheck", factor_check_new);
        let meta_new = js_obj_set(meta_new, "gateLayer", gate_layer);
        outcome.meta_update = Some(meta_new);
    }
    Ok((outcome, any_hit))
}

fn object_pairs(mut entries: Vec<(String, JsVal)>) -> JsVal {
    // preserve insertion order, filter out `Undefined` property values (JS spread of undefined
    // does not occur here because callers only push present keys).
    entries.retain(|(_, v)| !matches!(v, JsVal::Undefined));
    JsVal::Object(std::sync::Arc::new(entries))
}

fn truthy_prop(v: &JsVal, key: &str) -> bool {
    v.is_plain_object() && v.prop(key).js_truthy()
}

fn is_finite_positive(v: Option<f64>) -> Option<f64> {
    match v {
        Some(x) if x.is_finite() && x > 0.0 => Some(x),
        _ => None,
    }
}

/// `_gateLayerEvaluate` orchestration (steps 1–14, §5.3).
#[allow(clippy::too_many_arguments)]
pub fn evaluate_gate_layer(
    services: &mut dyn GateServices,
    kernel: &dyn GateDecisionKernel,
    token_address: &str,
    token: &JsVal,
    fa_state: &JsVal,
    signal_id: Option<&str>,
    strategy: &JsVal,
    ctx: &GateLayerContext,
    experiment_id: &str,
    act_front_gate_enabled: bool,
    is_live: bool,
    effects: Option<&mut dyn GateLayerEffects>,
) -> Result<GateLayerOutcome, String> {
    // 2. activation + usage
    let activation = kernel.resolve_activation(&ctx.point_type_policy);
    let usage = kernel.gate_usage(&activation);

    // 3. anchorMs
    let anchor_ms = is_finite_positive(ctx.anchor_ms);

    // 4. meta
    let platform = if truthy_prop(token, "platform") {
        token.prop("platform")
    } else if truthy_prop(fa_state, "platform") {
        fa_state.prop("platform")
    } else {
        JsVal::Null
    };
    let creator = if truthy_prop(token, "creatorAddress") {
        token.prop("creatorAddress")
    } else if truthy_prop(fa_state, "creatorAddress") {
        fa_state.prop("creatorAddress")
    } else {
        JsVal::Null
    };
    let symbol = if truthy_prop(token, "symbol") {
        token.prop("symbol")
    } else {
        JsVal::Null
    };
    let name = if truthy_prop(token, "name") {
        token.prop("name")
    } else {
        JsVal::Null
    };
    // JS `token.createdAt ? token.createdAt * 1000 : null` (truthiness, not just Number)
    let created_raw = token.prop("createdAt");
    let created_at_ms = if created_raw.js_truthy() {
        JsVal::Number(created_raw.js_to_number() * 1000.0)
    } else {
        JsVal::Null
    };
    let total_supply = match fa_state.prop("totalSupply") {
        JsVal::Null | JsVal::Undefined => JsVal::Null,
        other => other,
    };
    let meta = object_pairs(vec![
        ("address".into(), token.prop("token")),
        ("symbol".into(), symbol),
        ("name".into(), name),
        ("platform".into(), platform),
        ("createdAtMs".into(), created_at_ms),
        ("creatorAddress".into(), creator),
        ("totalSupply".into(), total_supply),
    ]);

    // 5. context
    let context = object_pairs(vec![
        ("experimentId".into(), JsVal::String(experiment_id.to_string())),
        (
            "signalId".into(),
            signal_id
                .map(|s| JsVal::String(s.to_string()))
                .unwrap_or(JsVal::Null),
        ),
        (
            "signalCreatedAt".into(),
            ctx.signal_created_at
                .map(JsVal::Number)
                .unwrap_or(JsVal::Null),
        ),
        (
            "firePriceBnb".into(),
            ctx.fire_price_bnb.map(JsVal::Number).unwrap_or(JsVal::Null),
        ),
        (
            "strategyName".into(),
            ctx.strategy_name
                .clone()
                .map(JsVal::String)
                .unwrap_or(JsVal::Null),
        ),
    ]);

    // 6. prepare once
    // NOTE: `pullTicks` is captured by the `GateServices` implementation at
    // construction (engine memory ring pull); the opts object carries only the
    // per-call dynamic `anchorMs`.
    let mut prep_opts_entries: Vec<(String, JsVal)> = Vec::new();
    if let Some(a) = anchor_ms {
        prep_opts_entries.push(("anchorMs".to_string(), JsVal::Number(a)));
    }
    let prep_opts = object_pairs(prep_opts_entries);
    let prep = services.prepare_gate_layer(token_address, &meta, &context, &prep_opts);
    let prep_ok = matches!(prep.prop("ok"), JsVal::Bool(true));

    // 7. FP (only prepOk && usage.fp)
    let fp = if prep_ok && truthy_prop(&usage, "fp") {
        let fp_mode = match activation.prop("fp") {
            JsVal::String(s) => s,
            _ => String::new(),
        };
        let fp_exempt = activation.prop("fpExempt");
        let fp_active_arms = activation.prop("fpActiveArms");
        let mut opts = Vec::new();
        opts.push(("prebuilt".to_string(), prep.clone()));
        if fp_mode == "cheatOnly" {
            opts.push(("armClass".to_string(), JsVal::String("cheat".to_string())));
        }
        if fp_mode != "skip" && fp_exempt.js_truthy() && array_len(&fp_exempt) > 0 {
            opts.push(("armExempt".to_string(), fp_exempt.clone()));
        }
        let active_arms_nonempty = fp_active_arms.js_truthy() && array_len(&fp_active_arms) > 0;
        if fp_mode == "skip" && active_arms_nonempty {
            opts.push(("armAllow".to_string(), fp_active_arms.clone()));
        }
        if fp_mode != "skip" && active_arms_nonempty {
            opts.push(("armAdd".to_string(), fp_active_arms.clone()));
        }
        opts.push(("pruneInactiveArms".to_string(), JsVal::Bool(true)));
        opts.push(("trendFactors".to_string(), ctx.fire_factors.clone()));
        let opts = object_pairs(opts);
        services.evaluate_factor_pre_buy(token_address, &meta, &context, &opts)?
    } else {
        JsVal::Undefined
    };

    // 8. AF (only prepOk)
    let af = if prep_ok {
        if truthy_prop(&usage, "af") && act_front_gate_enabled {
            let opts = object_pairs(vec![("prebuilt".to_string(), prep.clone())]);
            services.evaluate_act_front(token_address, &meta, &context, &opts)
        } else {
            JsVal::Undefined
        }
    } else {
        JsVal::Undefined
    };

    // 9. cheat (independent of prepOk)
    let cheat = if truthy_prop(&usage, "cheat") {
        let a1 = JsVal::object();
        let a2 = object_pairs(vec![
            ("experimentId".into(), JsVal::String(experiment_id.to_string())),
            (
                "signalId".into(),
                signal_id
                    .map(|s| JsVal::String(s.to_string()))
                    .unwrap_or(JsVal::Null),
            ),
        ]);
        let a3 = JsVal::object();
        match services.gate_buy_point(token_address, &a1, &a2, &a3) {
            Ok(v) => v,
            Err(_) => object_pairs(vec![
                ("status".into(), JsVal::String("fail".into())),
                ("reason".into(), JsVal::String("factor_error".into())),
            ]),
        }
    } else {
        JsVal::Undefined
    };

    // 10. TPA lazy
    let tpa_active = matches!(activation.prop("tpa"), JsVal::String(ref s) if s == "active");
    let tpa = if tpa_active && kernel.fp_effective_pass(&activation, &prep, &fp) {
        if !services.has_tpa_service() {
            object_pairs(vec![
                ("status".into(), JsVal::String("fail".into())),
                ("reason".into(), JsVal::String("tpa_service_absent".into())),
                ("lines".into(), JsVal::Null),
            ])
        } else {
            let input = object_pairs(vec![
                ("tokenAddress".into(), JsVal::String(token_address.to_string())),
                ("faState".into(), fa_state.clone()),
                (
                    "asOfMs".into(),
                    anchor_ms.map(JsVal::Number).unwrap_or(JsVal::Null),
                ),
            ]);
            match services.tpa_evaluate(&input) {
                Ok(v) => v,
                Err(e) => object_pairs(vec![
                    ("status".into(), JsVal::String("fail".into())),
                    ("reason".into(), JsVal::String(e)),
                    ("lines".into(), JsVal::Null),
                ]),
            }
        }
    } else {
        JsVal::Undefined
    };

    // 11. BP plan + call
    let plan = kernel.bp_plan(&activation, &prep, &fp, &tpa, &af, &cheat);
    let bp = if prep_ok && truthy_prop(&usage, "bp") {
        let mut opts = vec![
            ("stuffingOnly".to_string(), plan.prop("stuffingOnly")),
            ("writeRow".to_string(), plan.prop("writeBpRow")),
        ];
        if is_live {
            opts.push(("deferWriteRow".to_string(), JsVal::Bool(true)));
        }
        let opts = object_pairs(opts);
        services.evaluate_factor_bp(&prep, &context, &opts)?
    } else {
        JsVal::Undefined
    };

    // 12. decision
    let sg = strategy.prop("signalGate");
    let pass_levels = if sg.is_plain_object() {
        let lv = sg.prop("bpPassLevels");
        if lv.as_array().map(|a| !a.is_empty()).unwrap_or(false) {
            lv
        } else {
            default_pass_levels()
        }
    } else {
        default_pass_levels()
    };
    let dec = kernel.decide(
        &activation,
        &prep,
        &fp,
        &tpa,
        &af,
        &cheat,
        &bp,
        &pass_levels,
    )?;

    let pass = matches!(dec.prop("pass"), JsVal::Bool(true));
    let primary = dec.prop("primary");
    let sections = dec.prop("sections");
    let factor_check_gates = if sections.is_plain_object() {
        sections.prop("factorCheck").prop("gates")
    } else {
        JsVal::Undefined
    };

    // 13. build gateLayer section + metadata payload
    let gate_layer = kernel.build_section(
        &activation,
        &prep,
        &factor_check_gates,
        &primary,
        pass,
        &ctx.point_type_info,
    );
    let meta_update = if signal_id.is_some() {
        let mut meta_entries: Vec<(String, JsVal)> = Vec::new();
        if let Some(entries) = sections.as_object() {
            for (k, v) in entries {
                meta_entries.push((k.clone(), v.clone()));
            }
        }
        meta_entries.push(("gateLayer".to_string(), gate_layer.clone()));
        if let Some(snap) = kernel.tpa_factors_snapshot(&tpa) {
            meta_entries.push(("tpaFactors".to_string(), snap));
        }
        Some(object_pairs(meta_entries))
    } else {
        None
    };

    let status_update = match dec.prop("statusUpdate") {
        JsVal::Null | JsVal::Undefined => None,
        other if other.js_truthy() => Some(other),
        _ => None,
    };
    let fa_projection = match dec.prop("faProjection") {
        JsVal::Null | JsVal::Undefined => None,
        other if other.js_truthy() => Some(other),
        _ => None,
    };

    // Execute the coupled side effects in JS order: metadata queue → status failed → FA projection.
    if let Some(effects) = effects {
        if let (Some(sid), Some(meta)) = (signal_id, meta_update.as_ref()) {
            effects.queue_signal_metadata_write(sid, meta);
        }
        if let Some(su) = status_update.as_ref() {
            effects.update_signal_status_failed(signal_id, su);
        }
        if let Some(proj) = fa_projection.as_ref() {
            effects.set_factor_pre_buy_factors(token_address, proj);
        }
    }

    let t189 = matches!(dec.prop("t189SbwBurst"), JsVal::Bool(true));
    Ok(GateLayerOutcome {
        pass,
        reason: dec.prop("reason"),
        primary,
        t189_sbw_burst: t189,
        activation,
        gate_layer,
        sections,
        status_update,
        fa_projection,
        meta_update,
    })
}

fn array_len(v: &JsVal) -> usize {
    v.as_array().map(|a| a.len()).unwrap_or(0)
}

fn default_pass_levels() -> JsVal {
    JsVal::array(vec![
        JsVal::String("good".to_string()),
        JsVal::String("neutral".to_string()),
    ])
}

/// Signal-gate trigger exclusion set (`_signalGateExcludedIds`, §4.2).
/// Returns the excluded leg ids (`None` when empty). Iteration order follows
/// `getAllStrategies()` order; sells without `signalGate` are skipped.
pub fn signal_gate_excluded_ids(
    strategies: &[JsVal],
    trigger_counts: &std::collections::HashMap<String, std::collections::HashMap<String, u64>>,
    last_trigger_at: &std::collections::HashMap<String, std::collections::HashMap<String, f64>>,
    token_address: &str,
    now_ms: f64,
) -> Option<Vec<String>> {
    let counts = trigger_counts.get(token_address)?;
    if counts.is_empty() {
        return None;
    }
    let last_at = last_trigger_at.get(token_address);
    let mut out = Vec::new();
    for s in strategies {
        let sg = s.prop("signalGate");
        if !sg.is_plain_object() {
            continue;
        }
        let id = match s.prop("id") {
            JsVal::String(id) => id,
            _ => continue,
        };
        let max_triggers = match sg.prop("maxTriggers") {
            JsVal::Null | JsVal::Undefined => 1.0,
            JsVal::Number(n) => n,
            _ => 1.0,
        };
        let count = counts.get(&id).copied().unwrap_or(0) as f64;
        if count >= max_triggers {
            out.push(id);
            continue;
        }
        let cd_sec = sg.prop("triggerCooldownSec").js_to_number();
        if cd_sec.is_finite()
            && cd_sec > 0.0
            && now_ms.is_finite()
        {
            if let Some(map) = last_at {
                if let Some(last) = map.get(&id) {
                    if now_ms - *last < cd_sec * 1000.0 {
                        out.push(id);
                    }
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


/// `_signalGatePerTickExcludedIds()` (T132): cached; null when no buy leg has
/// signalGate; otherwise ids of all buy legs WITHOUT signalGate.
pub fn signal_gate_per_tick_excluded_ids(strategies: &[JsVal]) -> Option<Vec<String>> {
    let mut has_sg = false;
    let mut ids = Vec::new();
    for s in strategies {
        let action = s.prop("action");
        if !matches!(action, JsVal::String(ref a) if a == "buy") {
            continue;
        }
        if s.prop("signalGate").is_plain_object() {
            has_sg = true;
        } else if let JsVal::String(id) = s.prop("id") {
            ids.push(id);
        }
    }
    if has_sg {
        Some(ids)
    } else {
        None
    }
}

// ───────────────────────────── production adapters (M3 factor-checks owner) ─────────────────────────────

use richer_analysis::buy_point::service::{BuyPointCheckService, FactorPreBuyJudge, PrepareOpts};
use richer_analysis::cheat_service::CheatCheckService;
use richer_analysis::factor_checks::gate_layer as gl;
use richer_analysis::tpa_service::{FaStateView, TpaGateService};

/// Production `GateDecisionKernel` backed by the landed M3 factor-checks
/// gate-layer pure core (`richer_analysis::factor_checks::gate_layer`) and
/// `tpa_gate::build_tpa_factors_snapshot_val`.
pub struct FactorChecksGateKernel;

impl GateDecisionKernel for FactorChecksGateKernel {
    fn resolve_activation(&self, policy: &JsVal) -> JsVal {
        gl::resolve_activation_val(policy)
    }

    fn gate_usage(&self, activation: &JsVal) -> JsVal {
        gl::gate_usage_val(activation)
    }

    fn fp_effective_pass(&self, activation: &JsVal, prep: &JsVal, fp: &JsVal) -> bool {
        let input = JsVal::object_from(vec![
            ("activation".to_string(), activation.clone()),
            ("prep".to_string(), prep.clone()),
            ("fp".to_string(), fp.clone()),
        ]);
        gl::fp_effective_pass_input(&input)
    }

    fn bp_plan(
        &self,
        activation: &JsVal,
        prep: &JsVal,
        fp: &JsVal,
        tpa: &JsVal,
        af: &JsVal,
        cheat: &JsVal,
    ) -> JsVal {
        let input = JsVal::object_from(vec![
            ("activation".to_string(), activation.clone()),
            ("prep".to_string(), prep.clone()),
            ("fp".to_string(), fp.clone()),
            ("tpa".to_string(), tpa.clone()),
            ("af".to_string(), af.clone()),
            ("cheat".to_string(), cheat.clone()),
        ]);
        gl::gate_layer_bp_plan(&input)
    }

    fn decide(
        &self,
        activation: &JsVal,
        prep: &JsVal,
        fp: &JsVal,
        tpa: &JsVal,
        af: &JsVal,
        cheat: &JsVal,
        bp: &JsVal,
        pass_levels: &JsVal,
    ) -> Result<JsVal, String> {
        let input = JsVal::object_from(vec![
            ("activation".to_string(), activation.clone()),
            ("prep".to_string(), prep.clone()),
            ("fp".to_string(), fp.clone()),
            ("tpa".to_string(), tpa.clone()),
            ("af".to_string(), af.clone()),
            ("cheat".to_string(), cheat.clone()),
            ("bp".to_string(), bp.clone()),
            ("passLevels".to_string(), pass_levels.clone()),
        ]);
        gl::decide_gate_layer(&input).map_err(|e| e.message)
    }

    fn build_section(
        &self,
        activation: &JsVal,
        prep: &JsVal,
        rows: &JsVal,
        primary: &JsVal,
        pass: bool,
        point_type_info: &JsVal,
    ) -> JsVal {
        let input = JsVal::object_from(vec![
            ("activation".to_string(), activation.clone()),
            ("prep".to_string(), prep.clone()),
            ("rows".to_string(), rows.clone()),
            ("primary".to_string(), primary.clone()),
            ("pass".to_string(), JsVal::Bool(pass)),
            ("pointTypeInfo".to_string(), point_type_info.clone()),
        ]);
        gl::build_gate_layer_section(&input)
    }

    fn tpa_factors_snapshot(&self, tpa: &JsVal) -> Option<JsVal> {
        let snap = richer_analysis::tpa_gate::build_tpa_factors_snapshot_val(tpa);
        if snap.is_nullish() {
            None
        } else {
            Some(snap)
        }
    }
}

/// FP judge adapter: delegates M3 `BuyPointCheckService` prebuilt judge to the
/// factor-checks owner `evaluate_factor_pre_buy`.
pub struct FactorChecksPreBuyJudge;

impl FactorPreBuyJudge for FactorChecksPreBuyJudge {
    fn judge(&mut self, snapshot: &JsVal, opts: &JsVal) -> Result<JsVal, String> {
        richer_analysis::factor_checks::evaluate_factor_pre_buy(snapshot, opts)
            .map_err(|e| e.message)
    }
}

/// Production `GateServices` wrapping landed M3 `BuyPointCheckService`,
/// `CheatCheckService` and optional `TpaGateService`.
///
/// `pullTicks` is captured by `BuyPointCheckService` at construction
/// (`set_pull_ticks`/ServiceDeps); the per-call opts carry only `anchorMs`
/// (spec §5.3 literal `pullTicks` is bound to the service instance).
pub struct AnalysisGateServices {
    pub buy_point: BuyPointCheckService,
    pub cheat: CheatCheckService,
    pub tpa: Option<TpaGateService>,
}

impl GateServices for AnalysisGateServices {
    fn prepare_gate_layer(
        &mut self,
        token_address: &str,
        meta: &JsVal,
        context: &JsVal,
        opts: &JsVal,
    ) -> JsVal {
        let token = JsVal::String(token_address.to_string());
        let prepare_opts = PrepareOpts::from_jsval(opts);
        self.buy_point
            .prepare_gate_layer(&token, meta, context, &prepare_opts)
    }

    fn evaluate_factor_pre_buy(
        &mut self,
        token_address: &str,
        meta: &JsVal,
        context: &JsVal,
        opts: &JsVal,
    ) -> Result<JsVal, String> {
        let token = JsVal::String(token_address.to_string());
        self.buy_point
            .evaluate_factor_pre_buy(&token, meta, context, opts)
            .map_err(|e| e.message)
    }

    fn evaluate_act_front(
        &mut self,
        token_address: &str,
        meta: &JsVal,
        context: &JsVal,
        opts: &JsVal,
    ) -> JsVal {
        let token = JsVal::String(token_address.to_string());
        self.cheat.evaluate_act_front(&token, meta, context, opts)
    }

    fn gate_buy_point(
        &mut self,
        token_address: &str,
        arg1: &JsVal,
        arg2: &JsVal,
        arg3: &JsVal,
    ) -> Result<JsVal, String> {
        let token = JsVal::String(token_address.to_string());
        Ok(self.cheat.gate_buy_point(&token, arg1, arg2, arg3))
    }

    fn tpa_evaluate(&mut self, input: &JsVal) -> Result<JsVal, String> {
        let tpa = match self.tpa.as_mut() {
            Some(t) => t,
            None => return Err("tpa_service_absent".to_string()),
        };
        let token = input.prop("tokenAddress").js_to_string();
        let fa_state_v = input.prop("faState");
        let fa_view = FaStateView::from_jsval(&fa_state_v);
        let as_of_ms = match input.prop("asOfMs") {
            JsVal::Number(n) if n.is_finite() && n > 0.0 => Some(n),
            _ => None,
        };
        let out: serde_json::Value = tpa.evaluate_memory(&token, &fa_view, as_of_ms);
        Ok(JsVal::from_json_value(&out))
    }

    fn evaluate_factor_bp(
        &mut self,
        prep: &JsVal,
        context: &JsVal,
        opts: &JsVal,
    ) -> Result<JsVal, String> {
        self.buy_point
            .evaluate_factor_bp(prep, context, opts)
            .map_err(|e| e.message)
    }

    fn has_tpa_service(&self) -> bool {
        self.tpa.is_some()
    }

    fn set_pull_ticks(
        &mut self,
        pull: Option<Box<dyn richer_analysis::buy_point::service::PullTicks>>,
    ) {
        self.buy_point.set_pull_ticks(pull);
    }

    fn set_cheat_pull_ticks(
        &mut self,
        pull: Option<Box<dyn richer_analysis::cheat_service::types::PullTicksSource>>,
    ) {
        self.cheat.deps.pull_ticks = pull;
    }
}
