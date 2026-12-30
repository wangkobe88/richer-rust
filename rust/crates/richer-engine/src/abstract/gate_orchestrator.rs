//! 强制因子门（`fourmemeWs.gateLayerEnforcedGates`）+ signalGate 触发额度/冷却。
//!
//! 统一门层（FP/AF/作弊/BP/TPA、pointType policy 路由）已删除；买信号只保留
//! 配置驱动的强制因子门：每条规则是一条因子表达式，在 fire 因子表上求值，命中即拒买。

use richer_strategy::strategy::value::JsVal;
use serde_json::Value;

/// 实验配置 `fourmemeWs.gateLayerEnforcedGates` 条目：买信号触发后逐个评估，
/// 命中即拒买；未命中照常放行并落 `enforcedGates` 留痕。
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
            for key in richer_core::zigzag::SYNTHETIC_ZIGZAG_FACTOR_KEYS {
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

/// 强制因子门评估结果。
#[derive(Debug, Clone)]
pub struct EnforcedGateOutcome {
    pub pass: bool,
    /// 首个命中规则 code。
    pub hit_code: Option<String>,
    /// 拒买原因文本 `因子门拒买（code）`。
    pub reason: Option<String>,
    /// 信号 metadata 增量（`{enforcedGates: ...}`）；无 signal_id 时为 None。
    pub meta_update: Option<JsVal>,
    /// 信号 failed 状态更新体（命中时）。
    pub status_update: Option<JsVal>,
}

/// 评估强制因子门：命中任一规则即 `pass=false`。
pub fn evaluate_enforced_gates(
    rules: &[EnforcedGateRule],
    fire_factors: &JsVal,
    signal_id: Option<&str>,
) -> Result<EnforcedGateOutcome, String> {
    if rules.is_empty() {
        return Ok(EnforcedGateOutcome {
            pass: true,
            hit_code: None,
            reason: None,
            meta_update: None,
            status_update: None,
        });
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
    let hit_count = evaluated.iter().filter(|(_, h)| *h).count();
    let first_hit_code = evaluated
        .iter()
        .find(|(_, h)| *h)
        .map(|(r, _)| r.code.clone());

    let rows: Vec<JsVal> = evaluated
        .iter()
        .map(|(rule, hit)| {
            JsVal::object_pairs([
                ("code", JsVal::str(rule.code.clone())),
                ("label", JsVal::str(rule.label.clone())),
                ("category", JsVal::str(rule.category.clone())),
                ("line", JsVal::str(rule.line.clone())),
                ("condition", JsVal::str(rule.condition.clone())),
                (
                    "valueKey",
                    rule.value_key
                        .as_ref()
                        .map(|k| JsVal::str(k.clone()))
                        .unwrap_or(JsVal::Null),
                ),
                ("value", JsVal::String(format_gate_value(rule, fire_factors))),
                ("hit", JsVal::Bool(*hit)),
                ("blocked", JsVal::Bool(*hit)),
            ])
        })
        .collect();

    let pass = hit_count == 0;
    let meta_update = signal_id.map(|_| {
        let summary = JsVal::object_pairs([
            ("total", JsVal::Number(evaluated.len() as f64)),
            ("hit", JsVal::Number(hit_count as f64)),
            ("blocked", JsVal::Number(hit_count as f64)),
        ]);
        let section = JsVal::object_pairs([
            ("version", JsVal::str("EG1")),
            ("pass", JsVal::Bool(pass)),
            (
                "reason",
                match &first_hit_code {
                    Some(c) => JsVal::str(c.clone()),
                    None => JsVal::Null,
                },
            ),
            ("rows", JsVal::array(rows)),
            ("summary", summary),
        ]);
        JsVal::object_pairs([("enforcedGates", section)])
    });
    let status_update = first_hit_code.as_ref().map(|code| {
        JsVal::object_pairs([
            ("message", JsVal::String(format!("因子门拒买: {}", code))),
            ("reason", JsVal::String(format!("factor_gate_{}", code))),
        ])
    });
    let reason = first_hit_code
        .as_ref()
        .map(|code| format!("因子门拒买（{}）", code));
    Ok(EnforcedGateOutcome {
        pass,
        hit_code: first_hit_code,
        reason,
        meta_update,
        status_update,
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn enforced_gate_accepts_pure_sell_bundle_block_synthetic_key() {
        let ws_cfg = json!({
            "gateLayerEnforcedGates": [{
                "code": "pure_sell_bundle_block_dump",
                "label": "庄家跑路·块级纯卖小额捆绑砸盘",
                "category": "anti_cheat",
                "valueKey": "secSincePureSellBundleBlock",
                "valueUnit": "s",
                "condition": "secSincePureSellBundleBlock <= 30"
            }]
        });
        let rules = parse_enforced_gates(&ws_cfg).expect("psb gate rule should parse");
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].code, "pure_sell_bundle_block_dump");
        assert_eq!(rules[0].value_key.as_deref(), Some("secSincePureSellBundleBlock"));

        // 命中（近 30s 内在纯卖小额捆绑砸盘块之后）→ 拒买，且 status_update reason 带规则 code
        let hit_factors = JsVal::object_pairs([("secSincePureSellBundleBlock", JsVal::Number(12.5))]);
        let out = evaluate_enforced_gates(&rules, &hit_factors, Some("sig-1")).expect("eval hit");
        assert!(!out.pass);
        assert_eq!(out.hit_code.as_deref(), Some("pure_sell_bundle_block_dump"));
        assert_eq!(out.reason.as_deref(), Some("因子门拒买（pure_sell_bundle_block_dump）"));
        let su = out.status_update.expect("status update on hit");
        assert_eq!(su.prop("reason"), JsVal::str("factor_gate_pure_sell_bundle_block_dump"));
        let meta = out.meta_update.expect("meta update");
        let eg = meta.prop("enforcedGates");
        assert_eq!(eg.prop("pass"), JsVal::Bool(false));
        assert_eq!(eg.prop("reason"), JsVal::str("pure_sell_bundle_block_dump"));
        let rows = eg.prop("rows");
        let row = rows.as_array().expect("rows array")[0].clone();
        assert_eq!(row.prop("hit"), JsVal::Bool(true));
        assert_eq!(row.prop("value"), JsVal::str("secSincePureSellBundleBlock=12.5s"));

        // 未命中（距最近合格块 > 30s）→ 放行
        let pass_factors = JsVal::object_pairs([("secSincePureSellBundleBlock", JsVal::Number(31.0))]);
        let out = evaluate_enforced_gates(&rules, &pass_factors, Some("sig-2")).expect("eval pass");
        assert!(out.pass);
        assert!(out.hit_code.is_none());

        // 无证据（null）→ 比较为假 → 放行 fail-open
        let null_factors = JsVal::object_pairs([("secSincePureSellBundleBlock", JsVal::Null)]);
        let out = evaluate_enforced_gates(&rules, &null_factors, Some("sig-3")).expect("eval null");
        assert!(out.pass);
        assert!(out.hit_code.is_none());
    }
}
