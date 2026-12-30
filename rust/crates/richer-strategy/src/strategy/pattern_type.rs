//! 点位模式类型（patternType）分类定义与求值（纯函数域，不依赖 DB/网络/交易引擎）。
//!
//! 与 tokenLifecycle（盘面类型）对应：一个买入点位 = 盘面类型（tokenType）+ 点位模式（patternType）
//! + 其它要求。模式定义来自 `config/pattern-types/default.json`，每条模式由唯一 id、label、
//! family、color 与一段 ConditionEvaluator 因子表达式（`condition`）组成；买入腿条件里应包含
//! 对应模式表达式（`buy condition = tokenType部分 AND patternType表达式 AND 其它要求`）。
//!
//! 分类规则：
//! - 优先按触发腿条件匹配：若腿条件串中恰包含一条模式的 `condition` 子串，直接返回该模式
//!   （避免多个模式表达式在因子表上偶然同时成立时误判）；
//! - 否则按配置顺序对因子表求值，返回第一个成立的模式；
//! - 模式表达式不得引用 tokenType（盘面类型维度独立）。

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::condition_evaluator::ConditionEvaluator;
use crate::fast_plan::{eval_plan_bool, Plan};
use crate::js_value::FactorResults;

pub const PATTERN_TYPES_CONFIG_VERSION: u64 = 1;

fn valid_id(s: &str) -> bool {
    let mut cs = s.chars();
    match cs.next() {
        Some(c) if c.is_ascii_lowercase() => {}
        _ => return false,
    }
    s.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in bytes {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// 模式表达式允许的因子键集：FA 基线键 + RSI 合成键 + 派生合成键（不含 tokenType）。
pub fn default_pattern_known_factor_keys() -> HashSet<String> {
    let mut out = HashSet::new();
    for v in crate::strategy::constants::FactorKeySets::baseline().fa.iter() {
        if let crate::js_value::JsValue::String(s) = v {
            out.insert(s.to_string());
        }
    }
    for k in richer_core::rsi::SYNTHETIC_RSI_FACTOR_KEYS {
        out.insert(k.to_string());
    }
    for k in richer_core::zigzag::SYNTHETIC_ZIGZAG_FACTOR_KEYS {
        out.insert(k.to_string());
    }
    for k in richer_core::synthetic::SYNTHETIC_DERIVED_FACTOR_KEYS {
        out.insert(k.to_string());
    }
    out
}

#[derive(Debug, Clone)]
pub struct PatternTypeDef {
    pub id: String,
    pub label: String,
    pub short_label: String,
    pub family: String,
    pub color: String,
    pub description: String,
    pub condition: String,
    /// 卖出模式可绑定的卖腿名称（`strategy_signals.metadata.strategyName` /
    /// 引擎 `strategy.name`；卖腿 id 为按位置生成，名称才是稳定业务标识）。
    pub leg_names: Vec<String>,
    /// 卖腿「其它要求」说明（如 profitPercent 利润门槛；与 patternType 表达式分离，展示/留痕用）。
    pub other_requirements: String,
    /// 卖出模式是否依赖持仓上下文（profitPercent / 入场后事件等）；为 true 时
    /// 全生命周期无持仓逐帧扫描跳过该模式（避免把缺持仓误判成「永不可卖」）。
    pub requires_position: bool,
    pub refs: Vec<String>,
    plan: Arc<Plan>,
}

#[derive(Debug, Clone)]
pub struct PatternTypeConfig {
    pub version: String,
    pub fallback_label: String,
    /// 买入点位模式（`patterns`）。
    pub patterns: Arc<Vec<PatternTypeDef>>,
    /// 卖出点位模式（`sellPatterns`）：基于卖腿（如 RSI 卖腿）的点位模式。
    pub sell_patterns: Arc<Vec<PatternTypeDef>>,
}

impl PatternTypeConfig {
    pub fn pattern_by_id(&self, id: &str) -> Option<&PatternTypeDef> {
        self.patterns.iter().find(|p| p.id == id)
    }

    /// 按因子表分类（配置顺序首个成立）。
    pub fn classify(&self, factors: &FactorResults) -> Option<&PatternTypeDef> {
        for p in self.patterns.iter() {
            if matches!(eval_plan_bool(&p.plan, factors), Ok(true)) {
                return Some(p);
            }
        }
        None
    }

    /// 信号分类：优先用触发腿条件串做模式子串映射（条件唯一命中），否则按因子表求值。
    pub fn classify_for_leg(
        &self,
        leg_condition: Option<&str>,
        factors: &FactorResults,
    ) -> Option<&PatternTypeDef> {
        if let Some(cond) = leg_condition {
            let mut hits: Vec<&PatternTypeDef> = self
                .patterns
                .iter()
                .filter(|p| !p.condition.is_empty() && cond.contains(&p.condition))
                .collect();
            if hits.len() == 1 {
                return hits.pop();
            }
            // 多条子串命中（理论上不会出现）：退回收最长表达式，确定性优先
            if hits.len() > 1 {
                hits.sort_by(|a, b| b.condition.len().cmp(&a.condition.len()));
                return hits.first().copied();
            }
        }
        self.classify(factors)
    }

    pub fn sell_pattern_by_id(&self, id: &str) -> Option<&PatternTypeDef> {
        self.sell_patterns.iter().find(|p| p.id == id)
    }

    /// 按因子表顺序匹配卖出点位模式（仅测试/诊断用；实际卖信号分类走
    /// `classify_sell_for_leg`，避免止损腿的偶然同形因子被误归为 RSI 卖点）。
    pub fn classify_sell(&self, factors: &FactorResults) -> Option<&PatternTypeDef> {
        for p in self.sell_patterns.iter() {
            if matches!(eval_plan_bool(&p.plan, factors), Ok(true)) {
                return Some(p);
            }
        }
        None
    }

    /// 卖出信号分类（腿绑定，严格）：先按触发卖腿名称匹配 `legNames`，再按触发腿
    /// 条件串中的模式表达式子串唯一命中；不做因子表兜底（防止止损腿在下跌 tick
    /// 上偶然满足 RSI 形态被误标）。无命中返回 None。
    pub fn classify_sell_for_leg(
        &self,
        leg_name: Option<&str>,
        leg_condition: Option<&str>,
        _factors: &FactorResults,
    ) -> Option<&PatternTypeDef> {
        if let Some(name) = leg_name {
            let n = name.trim();
            if !n.is_empty() {
                if let Some(p) = self
                    .sell_patterns
                    .iter()
                    .find(|p| p.leg_names.iter().any(|x| x.trim() == n))
                {
                    return Some(p);
                }
            }
        }
        if let Some(cond) = leg_condition {
            let mut hits: Vec<&PatternTypeDef> = self
                .sell_patterns
                .iter()
                .filter(|p| !p.condition.is_empty() && cond.contains(&p.condition))
                .collect();
            if hits.len() == 1 {
                return hits.pop();
            }
            if hits.len() > 1 {
                hits.sort_by(|a, b| b.condition.len().cmp(&a.condition.len()));
                return hits.first().copied();
            }
        }
        None
    }

    /// 逐条求值全部买入模式（不短路；全生命周期逐帧评估/图表点位扫描用），
    /// 返回配置顺序命中的所有模式定义。
    pub fn matching_patterns(&self, factors: &FactorResults) -> Vec<&PatternTypeDef> {
        self.patterns
            .iter()
            .filter(|p| matches!(eval_plan_bool(&p.plan, factors), Ok(true)))
            .collect()
    }

    /// 逐条求值全部卖出模式（含需持仓模式）。
    pub fn matching_sell_patterns(&self, factors: &FactorResults) -> Vec<&PatternTypeDef> {
        self.sell_patterns
            .iter()
            .filter(|p| matches!(eval_plan_bool(&p.plan, factors), Ok(true)))
            .collect()
    }

    /// 全生命周期无持仓逐帧扫描用：跳过 `requiresPosition` 模式。
    pub fn matching_sell_patterns_for_scan(&self, factors: &FactorResults) -> Vec<&PatternTypeDef> {
        self.sell_patterns
            .iter()
            .filter(|p| !p.requires_position)
            .filter(|p| matches!(eval_plan_bool(&p.plan, factors), Ok(true)))
            .collect()
    }

    /// 信号 metadata.patternType 形状（不含表达式全文，避免 metadata 膨胀）。
    pub fn metadata_json(&self, def: &PatternTypeDef) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), Value::String(def.id.clone()));
        m.insert("label".into(), Value::String(def.label.clone()));
        m.insert("shortLabel".into(), Value::String(def.short_label.clone()));
        m.insert("family".into(), Value::String(def.family.clone()));
        m.insert("color".into(), Value::String(def.color.clone()));
        m.insert("version".into(), Value::String(self.version.clone()));
        Value::Object(m)
    }

    /// 卖出信号 metadata.patternType 形状（带 side=sell）。
    pub fn sell_metadata_json(&self, def: &PatternTypeDef) -> Value {
        let mut v = self.metadata_json(def);
        if let Some(obj) = v.as_object_mut() {
            obj.insert("side".into(), Value::String("sell".into()));
        }
        v
    }

    /// 模式定义列表（API/UI 展示用：含表达式全文）。
    pub fn definitions_json(&self) -> Value {
        let items: Vec<Value> = self
            .patterns
            .iter()
            .map(|p| {
                let mut m = Map::new();
                m.insert("id".into(), Value::String(p.id.clone()));
                m.insert("label".into(), Value::String(p.label.clone()));
                m.insert("shortLabel".into(), Value::String(p.short_label.clone()));
                m.insert("family".into(), Value::String(p.family.clone()));
                m.insert("color".into(), Value::String(p.color.clone()));
                m.insert("description".into(), Value::String(p.description.clone()));
                m.insert("condition".into(), Value::String(p.condition.clone()));
                Value::Object(m)
            })
            .collect();
        Value::Array(items)
    }

    /// 卖出点位模式定义列表（API/UI 展示用：含 side=sell / requiresPosition）。
    pub fn sell_definitions_json(&self) -> Value {
        let items: Vec<Value> = self
            .sell_patterns
            .iter()
            .map(|p| {
                let mut m = Map::new();
                m.insert("id".into(), Value::String(p.id.clone()));
                m.insert("label".into(), Value::String(p.label.clone()));
                m.insert("shortLabel".into(), Value::String(p.short_label.clone()));
                m.insert("family".into(), Value::String(p.family.clone()));
                m.insert("color".into(), Value::String(p.color.clone()));
                m.insert("description".into(), Value::String(p.description.clone()));
                m.insert("condition".into(), Value::String(p.condition.clone()));
                m.insert("side".into(), Value::String("sell".into()));
                m.insert(
                    "legNames".into(),
                    Value::Array(
                        p.leg_names
                            .iter()
                            .map(|n| Value::String(n.clone()))
                            .collect(),
                    ),
                );
                m.insert("otherRequirements".into(), Value::String(p.other_requirements.clone()));
                m.insert("requiresPosition".into(), Value::Bool(p.requires_position));
                Value::Object(m)
            })
            .collect();
        Value::Array(items)
    }
}

fn parse_expr(
    evaluator: &ConditionEvaluator,
    text: &str,
    id: &str,
    known: Option<&HashSet<String>>,
) -> Result<(Vec<String>, Arc<Plan>), String> {
    let ast = evaluator
        .parse_condition(text)
        .map_err(|e| format!("点位模式 {id}.condition 表达式解析失败: {}", e.message()))?;
    let refs = ConditionEvaluator::collect_factor_keys(crate::condition_evaluator::ConditionInput::Ast(&ast))
        .map_err(|e| format!("点位模式 {id}.condition 收键失败: {}", e.message()))?;
    for k in &refs {
        if k == "tokenType" {
            return Err(format!(
                "点位模式 {id}.condition 不允许引用 tokenType（盘面类型维度独立）"
            ));
        }
        if let Some(known) = known {
            if !known.contains(k) {
                return Err(format!("点位模式 {id} 引用未知因子: {k}"));
            }
        }
    }
    let plan = Arc::new(Plan::compile(ast.as_ref()));
    Ok((refs.into_iter().collect(), plan))
}

/// 解析并编译一组点位模式条目（买入 `patterns` / 卖出 `sellPatterns` 共用）。
fn parse_pattern_array(
    arr: &[Value],
    side: &str,
    evaluator: &ConditionEvaluator,
    known_factor_keys: Option<&HashSet<String>>,
    seen: &mut HashSet<String>,
) -> Result<Vec<PatternTypeDef>, String> {
    let mut patterns: Vec<PatternTypeDef> = Vec::with_capacity(arr.len());
    for (i, p) in arr.iter().enumerate() {
        let po = p
            .as_object()
            .ok_or_else(|| format!("点位模式 {side}[{i}] 必须是对象"))?;
        let id_raw = po
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("点位模式 {side}[{i}] 缺少 id"))?;
        let id = id_raw.trim();
        if !valid_id(id) {
            return Err(format!("点位模式 {side}[{i}].id 非法: {id_raw}"));
        }
        if !seen.insert(id.to_string()) {
            return Err(format!("点位模式 id 重复: {id}"));
        }
        let label = po
            .get("label")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("点位模式 {id} 缺少 label"))?
            .to_string();
        let short_label = po
            .get("shortLabel")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| label.as_str())
            .to_string();
        let family = po
            .get("family")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("other")
            .to_string();
        if !valid_id(&family) {
            return Err(format!("点位模式 {id} 的 family 非法: {family}"));
        }
        let color = po
            .get("color")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("#94a3b8")
            .to_string();
        let description = po
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let condition = po
            .get("condition")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("点位模式 {id} 缺少 condition 表达式"))?
            .to_string();
        let leg_names = match po.get("legNames") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for (j, it) in items.iter().enumerate() {
                    let raw = it
                        .as_str()
                        .ok_or_else(|| format!("点位模式 {id} 的 legNames[{j}] 必须是字符串"))?;
                    let t = raw.trim();
                    if t.is_empty() {
                        return Err(format!("点位模式 {id} 的 legNames[{j}] 不能为空"));
                    }
                    out.push(t.to_string());
                }
                out
            }
            Some(_) => return Err(format!("点位模式 {id} 的 legNames 必须是字符串数组")),
        };
        let other_requirements = match po.get("otherRequirements") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.trim().to_string(),
            Some(_) => return Err(format!("点位模式 {id} 的 otherRequirements 必须是字符串")),
        };
        let requires_position = match po.get("requiresPosition") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(format!("点位模式 {id} 的 requiresPosition 必须是布尔值")),
        };
        let (mut refs, plan) = parse_expr(evaluator, &condition, id, known_factor_keys)?;
        refs.sort();
        patterns.push(PatternTypeDef {
            id: id.to_string(),
            label,
            short_label,
            family,
            color,
            description,
            condition,
            leg_names,
            other_requirements,
            requires_position,
            refs,
            plan,
        });
    }
    Ok(patterns)
}

/// 编译 `config/pattern-types/default.json`。
pub fn compile_pattern_type_config(
    raw: &Value,
    known_factor_keys: Option<&HashSet<String>>,
) -> Result<PatternTypeConfig, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "点位模式配置必须是对象".to_string())?;
    let version_num = match obj.get("version") {
        None => PATTERN_TYPES_CONFIG_VERSION,
        Some(Value::Number(n)) => n
            .as_u64()
            .ok_or_else(|| "点位模式配置 version 非法".to_string())?,
        Some(_) => return Err("点位模式配置 version 非法".to_string()),
    };
    if version_num != PATTERN_TYPES_CONFIG_VERSION {
        return Err(format!("点位模式配置 version 不支持: {version_num}"));
    }
    let fallback_label = match obj.get("fallbackLabel") {
        None | Some(Value::Null) => "未分类点位模式".to_string(),
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        Some(_) => return Err("点位模式配置 fallbackLabel 必须是非空字符串".to_string()),
    };
    let arr = obj
        .get("patterns")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "点位模式配置 patterns 必须是数组".to_string())?;
    if arr.is_empty() {
        return Err("点位模式配置 patterns 必须是非空数组".to_string());
    }
    let evaluator = ConditionEvaluator::new();
    let mut seen: HashSet<String> = HashSet::new();
    let patterns =
        parse_pattern_array(arr, "patterns", &evaluator, known_factor_keys, &mut seen)?;
    let sell_patterns = match obj.get("sellPatterns") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(sell_arr)) => parse_pattern_array(
            sell_arr,
            "sellPatterns",
            &evaluator,
            known_factor_keys,
            &mut seen,
        )?,
        Some(_) => return Err("点位模式配置 sellPatterns 必须是数组".to_string()),
    };
    // 版本号 = 买卖两组归一化定义（含顺序）稳定内容哈希
    let mut canonical = String::from("v1");
    for (side, list) in [("buy", &patterns), ("sell", &sell_patterns)] {
        canonical.push_str("\x1d");
        canonical.push_str(side);
        for p in list.iter() {
            canonical.push_str("\x1f");
            canonical.push_str(&p.id);
            canonical.push('\x1e');
            canonical.push_str(&p.label);
            canonical.push('\x1e');
            canonical.push_str(&p.short_label);
            canonical.push('\x1e');
            canonical.push_str(&p.family);
            canonical.push('\x1e');
            canonical.push_str(&p.color);
            canonical.push('\x1e');
            canonical.push_str(&p.description);
            canonical.push('\x1e');
            canonical.push_str(&p.condition);
            canonical.push('\x1e');
            canonical.push_str(&p.leg_names.join("\x1c"));
            canonical.push('\x1e');
            canonical.push_str(&p.other_requirements);
            canonical.push('\x1e');
            canonical.push_str(if p.requires_position { "1" } else { "0" });
        }
    }
    let version = format!("PAT-{:012x}", fnv1a64(canonical.as_bytes()) & 0xffff_ffff_ffff);
    Ok(PatternTypeConfig {
        version,
        fallback_label,
        patterns: Arc::new(patterns),
        sell_patterns: Arc::new(sell_patterns),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;
    use std::path::PathBuf;

    fn repo_config_path(rel: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").join(rel)
    }

    fn load_cfg() -> PatternTypeConfig {
        let text = std::fs::read_to_string(repo_config_path("config/pattern-types/default.json"))
            .expect("read pattern-types");
        let raw: Value = serde_json::from_str(&text).expect("parse");
        compile_pattern_type_config(&raw, Some(&default_pattern_known_factor_keys()))
            .expect("compile pattern types")
    }

    fn fr(v: Value) -> FactorResults {
        let jv = crate::strategy::value::JsVal::from_json_value(&v).to_js_value();
        FactorResults::from_js_value(&jv)
    }

    #[test]
    fn default_config_compiles_and_covers_v39_buy_legs() {
        let cfg = load_cfg();
        assert_eq!(cfg.patterns.len(), 9);
        assert!(cfg.version.starts_with("PAT-"));
        let text = std::fs::read_to_string(repo_config_path(
            "config/strategy-packs/trading-standard-rsi-v1.json",
        ))
        .expect("pack");
        let v: Value = serde_json::from_str(&text).expect("pack json");
        let legs = v["definition"]["buyLegs"].as_array().unwrap();
        let mut map: HashMap<i64, String> = HashMap::new();
        for l in legs {
            let prio = l["priority"].as_i64().unwrap();
            let cond = l["condition"].as_str().unwrap();
            let hits: Vec<&PatternTypeDef> = cfg
                .patterns
                .iter()
                .filter(|p| cond.contains(&p.condition))
                .collect();
            assert_eq!(hits.len(), 1, "P{prio} 须恰命中 1 个点位模式, got {:?}", hits.iter().map(|p| &p.id).collect::<Vec<_>>());
            map.insert(prio, hits[0].id.clone());
        }
        for p in [20, 30] {
            assert_eq!(map[&p], "shrink_pullback_stabilize");
        }
        for p in [25, 35] {
            assert_eq!(map[&p], "downtrend_small_rebound");
        }
        assert_eq!(map[&40], "early_mm_shallow_wash_reversal");
        for p in [42, 43, 44] {
            assert_eq!(map[&p], "hl2_higher_low");
        }
        assert_eq!(map[&45], "hot_uptrend_pullback");
        // v64 主包停用 P46（lowcap_rsi_pullback 买腿已从 buyLegs 删除）；模式定义保留供历史信号分类
        assert!(!map.contains_key(&46), "v64 主包不应含 P46 买腿");
        assert_eq!(map[&47], "early_point_pullback");
        assert_eq!(map[&48], "cold_absorption_rebound");
        assert_eq!(map[&49], "low_rsi_absorption", "v58 主包 P49 低位买盘承接");
        assert!(cfg.pattern_by_id("hot_uptrend_pullback").is_some());
        assert!(cfg.pattern_by_id("lowcap_rsi_pullback").is_some(), "v64 停用 P46 但保留 lowcap_rsi_pullback 模式定义");
        assert!(cfg.pattern_by_id("early_point_pullback").is_some());
        assert!(cfg.pattern_by_id("cold_absorption_rebound").is_some());
        assert!(cfg.pattern_by_id("low_rsi_absorption").is_some(), "新增 P49 低位买盘承接模式");
        assert_eq!(cfg.sell_patterns.len(), 2, "默认配置 2 个 RSI 卖点模式（反转 / 滞涨）");
        let sell_legs = v["definition"]["sellLegs"].as_array().unwrap();
        let mut sell_map: HashMap<String, String> = HashMap::new();
        for l in sell_legs {
            let id = l["id"].as_str().unwrap();
            let name = l["name"].as_str().unwrap();
            let cond = l["condition"].as_str().unwrap();
            if let Some(hit) = cfg.classify_sell_for_leg(Some(name), Some(cond), &fr(json!({}))) {
                sell_map.insert(id.to_string(), hit.id.clone());
            }
        }
        assert_eq!(sell_map.len(), 3, "仅 3 条 RSI 卖腿映射到卖点模式: {sell_map:?}");
        assert_eq!(sell_map["rsiExhaustStall"], "rsi_exhaust_stall");
        assert_eq!(sell_map["rsiExhaustReversal"], "rsi_exhaust_reversal");
        assert_eq!(sell_map["rsiExhaustLateReversal"], "rsi_exhaust_reversal");
        assert_eq!(cfg.sell_pattern_by_id("rsi_exhaust_stall").unwrap().short_label, "RSI滞涨");
    }

    #[test]
    fn sell_patterns_leg_binding_and_position_flag() {
        let known = default_pattern_known_factor_keys();
        let raw = json!({
            "version": 1,
            "patterns": [{"id": "buy_x", "label": "B", "condition": "tradeCount >= 1"}],
            "sellPatterns": [
                {"id": "sell_rsi", "label": "RSI卖点", "condition": "tradeCount >= 2 AND rsiLife < rsiLifePrev",
                 "legNames": ["RSI 卖腿"], "requiresPosition": false},
                {"id": "sell_pos", "label": "持仓卖点", "condition": "profitPercent >= 5",
                 "legNames": ["持仓止盈"], "requiresPosition": true}
            ]
        });
        let cfg = compile_pattern_type_config(&raw, Some(&known)).expect("compile");
        assert_eq!(cfg.patterns.len(), 1);
        assert_eq!(cfg.sell_patterns.len(), 2);
        let f = fr(json!({"tradeCount": 5.0, "rsiLife": 40.0, "rsiLifePrev": 50.0, "profitPercent": 10.0}));
        assert_eq!(cfg.matching_sell_patterns(&f).len(), 2);
        let scan_hits: Vec<&str> = cfg
            .matching_sell_patterns_for_scan(&f)
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(scan_hits, vec!["sell_rsi"], "requiresPosition 模式不参与无持仓逐帧扫描");
        // 名称绑定优先；条件子串唯一命中也命中
        let hit = cfg
            .classify_sell_for_leg(Some("RSI 卖腿"), None, &fr(json!({})))
            .unwrap();
        assert_eq!(hit.id, "sell_rsi");
        let hit2 = cfg
            .classify_sell_for_leg(None, Some("x AND tradeCount >= 2 AND rsiLife < rsiLifePrev"), &fr(json!({})))
            .unwrap();
        assert_eq!(hit2.id, "sell_rsi");
        // 严格腿绑定：未匹配的止损腿即使因子偶然同形也不误标
        assert!(cfg
            .classify_sell_for_leg(Some("硬止损"), Some("profitPercent <= -30"), &f)
            .is_none());
        let meta = cfg.sell_metadata_json(&cfg.sell_pattern_by_id("sell_rsi").unwrap());
        assert_eq!(meta["side"], "sell");
        let defs = cfg.sell_definitions_json();
        assert_eq!(defs[1]["requiresPosition"], true);
        assert_eq!(defs[0]["side"], "sell");
        // 买卖 id 跨组重复拒绝；卖出模式未知因子/ tokenType 拒绝
        let dup = json!({
            "version": 1,
            "patterns": [{"id": "same", "label": "B", "condition": "tradeCount >= 1"}],
            "sellPatterns": [{"id": "same", "label": "S", "condition": "tradeCount >= 2"}]
        });
        assert!(compile_pattern_type_config(&dup, Some(&known)).unwrap_err().contains("id 重复"));
        let bad_sell = json!({
            "version": 1,
            "patterns": [{"id": "b", "label": "B", "condition": "tradeCount >= 1"}],
            "sellPatterns": [{"id": "s", "label": "S", "condition": "noSuchSellFactor >= 1"}]
        });
        assert!(compile_pattern_type_config(&bad_sell, Some(&known))
            .unwrap_err()
            .contains("未知因子"));
        let bad_tt = json!({
            "version": 1,
            "patterns": [{"id": "b", "label": "B", "condition": "tradeCount >= 1"}],
            "sellPatterns": [{"id": "s", "label": "S", "condition": "tokenType == \"x\""}]
        });
        assert!(compile_pattern_type_config(&bad_tt, Some(&known))
            .unwrap_err()
            .contains("tokenType"));
    }

    #[test]
    fn classify_by_factors_and_leg_priority() {
        let cfg = load_cfg();
        let stab_fr = fr(json!({
            "tradedBlkChg10Pct": -10.0,
            "blockVolShrinkPct": 50.0,
            "curBlockSellSharePct": 10.0,
            "curBlockSellBundleDump": 0.0,
            "sellStreakBlocks": 0.0,
            "reboundFromPostPeakLowPct": 2.0,
            "chg5Pct": -5.0,
            "rsiLife": 30.0,
        }));
        let hit = cfg.classify(&stab_fr).expect("stabilize match");
        assert_eq!(hit.id, "shrink_pullback_stabilize");
        let meta = cfg.metadata_json(hit);
        assert_eq!(meta["label"], "缩量下跌企稳");
        assert_eq!(meta["version"], cfg.version.as_str());
        // 腿条件子串优先：即使因子表碰巧满足 stabilize，也按腿的模式子串归 early-mm
        let em_cond = "tokenType == \"x\" AND tradableAgeSec >= 4 AND ...";
        let leg_hit = cfg
            .classify_for_leg(Some(em_cond), &stab_fr)
            .map(|p| p.id.clone());
        // em_cond 不含完整 EM 表达式（...），回退因子求值 → stabilize
        assert_eq!(leg_hit.as_deref(), Some("shrink_pullback_stabilize"));
        let em_full = format!(
            "tokenType == \"x\" AND {} AND tailBuyBnb4s >= 0.03",
            cfg.pattern_by_id("early_mm_shallow_wash_reversal").unwrap().condition
        );
        let leg_hit2 = cfg
            .classify_for_leg(Some(&em_full), &stab_fr)
            .map(|p| p.id.clone());
        assert_eq!(leg_hit2.as_deref(), Some("early_mm_shallow_wash_reversal"));
    }

    #[test]
    fn matching_patterns_evaluates_all_without_short_circuit() {
        let known = default_pattern_known_factor_keys();
        let raw = json!({
            "version": 1,
            "patterns": [
                {"id": "p_ge1", "label": "ge1", "condition": "tradeCount >= 1"},
                {"id": "p_ge2", "label": "ge2", "condition": "tradeCount >= 2"},
                {"id": "p_ge9", "label": "ge9", "condition": "tradeCount >= 9"}
            ]
        });
        let cfg = compile_pattern_type_config(&raw, Some(&known)).expect("compile");
        let f = fr(json!({"tradeCount": 5.0}));
        let ids: Vec<&str> = cfg.matching_patterns(&f).iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["p_ge1", "p_ge2"], "全部命中按配置顺序返回，不只首条");
        // classify 仍只返回首个（既有语义不变）
        assert_eq!(cfg.classify(&f).map(|p| p.id.as_str()), Some("p_ge1"));
    }

    #[test]
    fn low_rsi_absorption_pattern_maps_p49_r4_leg() {
        let cfg = load_cfg();
        let pat = cfg.pattern_by_id("low_rsi_absorption").expect("pattern exists");
        assert_eq!(pat.label, "低位买盘承接");
        assert_eq!(pat.short_label, "低位承接");
        let text = std::fs::read_to_string(repo_config_path(
            "config/strategy-packs/trading-standard-rsi-v1-p49-r4.json",
        ))
        .expect("r4 pack");
        let v: Value = serde_json::from_str(&text).expect("r4 json");
        let legs = v["definition"]["buyLegs"].as_array().unwrap();
        let p49 = legs.iter().find(|l| l["priority"].as_i64() == Some(49)).expect("P49");
        let cond = p49["condition"].as_str().unwrap();
        assert_eq!(cond.matches(&pat.condition).count(), 1, "P49 条件须恰内嵌一次模式表达式");
        let hits: Vec<&PatternTypeDef> = cfg
            .patterns
            .iter()
            .filter(|p| !p.condition.is_empty() && cond.contains(&p.condition))
            .collect();
        assert_eq!(hits.len(), 1, "P49 须恰命中 1 个点位模式");
        assert_eq!(hits[0].id, "low_rsi_absorption");
        let got = cfg.classify_for_leg(Some(cond), &fr(json!({}))).expect("classify");
        assert_eq!(got.id, "low_rsi_absorption");
    }

    #[test]
    fn rejects_token_type_refs_and_unknown_factors() {
        let known = default_pattern_known_factor_keys();
        let bad_tt = json!({
            "version": 1,
            "patterns": [{"id":"x","label":"X","condition":"tokenType == \"popular\""}]
        });
        assert!(compile_pattern_type_config(&bad_tt, Some(&known))
            .unwrap_err()
            .contains("tokenType"));
        let bad_key = json!({
            "version": 1,
            "patterns": [{"id":"x","label":"X","condition":"noSuchFactor >= 1"}]
        });
        assert!(compile_pattern_type_config(&bad_key, Some(&known))
            .unwrap_err()
            .contains("未知因子"));
    }
}
