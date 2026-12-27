//! 代币生命周期分类（纯函数域，不依赖 DB/网络/交易引擎）。
//!
//! 一个 token 在进入区块 N 时确定区块 N 的主类别：
//! - 用截至 N-1 已确认的因子快照推进一次（调用方保证输入链上真序、as-of 口径）；
//! - 同一区块重复 observe 返回同一结果，迟到旧块不回写；
//! - 类别互斥，状态机按 enter/stay/exit/minDwellBlocks 迁移，兜底类别不粘滞。
//!
//! 分类条件只使用 ConditionEvaluator 因子表达式（不得引用 tokenType）；
//! 所有 now 由调用方随因子表提供，模块内不读墙钟。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;

use crate::condition_evaluator::{ConditionEvaluator, ConditionInput};
use crate::fast_plan::{eval_plan_bool, Plan};
use crate::js_value::FactorResults;

pub const LIFECYCLE_CONFIG_VERSION: u64 = 1;

fn is_plain_object(v: &Value) -> bool {
    v.is_object()
}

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

#[derive(Debug, Clone, PartialEq)]
pub struct LifecycleClass {
    pub id: String,
    pub label: String,
    pub family: String,
    pub enter: String,
    pub stay: Option<String>,
    pub exit: Option<String>,
    pub min_dwell_blocks: u64,
    /// 进入确认时长（秒）：候选类别的 enter 条件必须连续满足满该秒数才真正切换进入；
    /// 0 = 立即进入（旧行为）。
    pub min_enter_sec: f64,
    /// 分类条件引用的因子键并集（不含 tokenType）。
    pub refs: Vec<String>,
}

/// 预编译的分类条件计划（与 `classes` 一一对应）；分类热路径直接评估计划，
/// 避免每次 observe 重新 parse + compile 条件字符串。
#[derive(Debug, Clone)]
struct ClassPlans {
    enter: Arc<Plan>,
    stay: Option<Arc<Plan>>,
    exit: Option<Arc<Plan>>,
}

#[derive(Debug, Clone)]
pub struct TokenLifecycleConfig {
    pub version: String,
    pub fallback: String,
    pub fallback_label: String,
    pub classes: Arc<Vec<LifecycleClass>>,
    /// 进入可交易类别后的最短可交易时长（秒；全局所有可交易类别统一；0=关闭）。
    /// 由引擎/回测按买腿引用的 tokenType 集合判定「可交易类别」。
    pub min_tradable_age_sec: f64,
    plans: Arc<Vec<ClassPlans>>,
}

impl PartialEq for TokenLifecycleConfig {
    fn eq(&self, other: &Self) -> bool {
        self.version == other.version
            && self.fallback == other.fallback
            && self.fallback_label == other.fallback_label
            && self.min_tradable_age_sec.to_bits() == other.min_tradable_age_sec.to_bits()
            && self.classes.as_slice() == other.classes.as_slice()
    }
}

impl TokenLifecycleConfig {
    pub fn class_by_id(&self, id: &str) -> Option<&LifecycleClass> {
        self.classes.iter().find(|c| c.id == id)
    }

    /// 退化类别判定（用于 `outOfTradableSec` 跌出退圈计时）：fallback 或
    /// family ∈ {cold, zhuang}。不在买腿可交易集合但**向上/中性**的类别
    /// （如 hot、market_maker_early）不算退化，不得启动跌出退圈计时
    /// （否则主升浪涨入 hot 满 10s 会被 P0 退圈腿当跌出可交易类型强平）。
    pub fn is_degradation_type(&self, token_type: &str) -> bool {
        if token_type == self.fallback {
            return true;
        }
        match self.class_by_id(token_type) {
            Some(c) => c.family == "cold" || c.family == "zhuang",
            None => false,
        }
    }

    pub fn known_type_ids(&self) -> HashSet<String> {
        self.classes
            .iter()
            .map(|c| c.id.clone())
            .chain(std::iter::once(self.fallback.clone()))
            .collect()
    }

    /// 持久化 run.definitions 用（不含表达式）。
    pub fn definitions_json(&self) -> Value {
        let classes: Vec<Value> = self
            .classes
            .iter()
            .map(|c| {
                serde_json::json!({
                    "id": c.id,
                    "label": c.label,
                    "family": c.family,
                })
            })
            .collect();
        serde_json::json!({
            "fallback": self.fallback,
            "fallbackLabel": self.fallback_label,
            "classes": classes,
        })
    }
}

fn parse_expr(
    evaluator: &ConditionEvaluator,
    text: &str,
    id: &str,
    field: &str,
    known: Option<&HashSet<String>>,
) -> Result<(Vec<String>, Arc<Plan>), String> {
    let ast = evaluator
        .parse_condition(text)
        .map_err(|e| format!("类别 {id}.{field} 表达式解析失败: {}", e.message()))?;
    let refs = ConditionEvaluator::collect_factor_keys(ConditionInput::Ast(&ast))
        .map_err(|e| format!("类别 {id}.{field} 收键失败: {}", e.message()))?;
    for k in &refs {
        if k == "tokenType" {
            return Err(format!(
                "类别 {id}.{field} 不允许引用 tokenType（分类条件只写因子表达式）"
            ));
        }
        if let Some(known) = known {
            if !known.contains(k) {
                return Err(format!("类别 {id} 引用未知因子: {k}"));
            }
        }
    }
    let plan = Arc::new(Plan::compile(ast.as_ref()));
    Ok((refs.into_iter().collect(), plan))
}

/// 实验 `config.tokenLifecycle` 仅作开关：缺失 / null / false / `{enabled:false}` = 关闭；
/// 其余对象形态 = 开启（类别定义一律来自 `config/token-lifecycle/default.json`）。
/// 非法形状 fail-fast（不再静默关闭）。
pub fn experiment_token_lifecycle_enabled(experiment_config: &Value) -> Result<bool, String> {
    match experiment_config.get("tokenLifecycle") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => Ok(false),
        Some(Value::Object(obj)) => match obj.get("enabled") {
            None | Some(Value::Null) | Some(Value::Bool(true)) => Ok(true),
            Some(Value::Bool(false)) => Ok(false),
            Some(_) => Err("tokenLifecycle.enabled 必须是布尔值".into()),
        },
        Some(_) => Err("实验 config.tokenLifecycle 必须是对象或 false".into()),
    }
}

/// 解析运行期生效的 tokenLifecycle 配置：实验 config 只决定开关，类别定义
/// 永远取 `default_config`（来自 `config/token-lifecycle/default.json`）——
/// 实验内嵌的 classes 一律忽略，防止 clone 链把旧实验类别（hot/zhuang_self_play 等）
/// 一路带下去。关闭时返回 `Value::Null`；开启但默认配置缺失/非对象 fail-fast。
pub fn resolve_runtime_token_lifecycle(
    experiment_config: &Value,
    default_config: Option<&Value>,
) -> Result<Value, String> {
    if !experiment_token_lifecycle_enabled(experiment_config)? {
        return Ok(Value::Null);
    }
    match default_config {
        Some(v) if v.is_object() => Ok(v.clone()),
        Some(_) => Err("tokenLifecycle 默认配置必须是对象（config/token-lifecycle/default.json）".into()),
        None => Err("tokenLifecycle 已启用但未注入默认配置（config/token-lifecycle/default.json）".into()),
    }
}

/// 解析并校验 `config.tokenLifecycle`；`enabled:false` / null 返回 `Ok(None)`。
/// 非法形状 / 未知因子启动即拒（fail-fast）。
pub fn compile_token_lifecycle_config(
    raw: &Value,
    known_factor_keys: Option<&HashSet<String>>,
) -> Result<Option<TokenLifecycleConfig>, String> {
    if raw.is_null() {
        return Ok(None);
    }
    if raw.get("enabled").and_then(|v| v.as_bool()) == Some(false) {
        return Ok(None);
    }
    if !is_plain_object(raw) {
        return Err("tokenLifecycle 配置必须是对象".into());
    }
    if let Some(version) = raw.get("version").and_then(|v| v.as_u64()) {
        if version != LIFECYCLE_CONFIG_VERSION {
            return Err(format!("tokenLifecycle.version 不支持: {version}"));
        }
    }
    let classes_raw = raw
        .get("classes")
        .and_then(|v| v.as_array())
        .ok_or("tokenLifecycle.classes 必须是非空数组")?;
    if classes_raw.is_empty() {
        return Err("tokenLifecycle.classes 必须是非空数组".into());
    }
    let fallback = raw
        .get("fallback")
        .and_then(|v| v.as_str())
        .filter(|s| valid_id(s))
        .ok_or("tokenLifecycle.fallback 必须是合法类别 id")?
        .to_string();
    let fallback_label = raw
        .get("fallbackLabel")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("未分类")
        .to_string();
    let min_tradable_age_sec = match raw.get("minTradableAgeSec") {
        None | Some(Value::Null) => 0.0,
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or("tokenLifecycle.minTradableAgeSec 必须是非负有限数")?,
    };

    let evaluator = ConditionEvaluator::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut classes = Vec::with_capacity(classes_raw.len());
    let mut plans = Vec::with_capacity(classes_raw.len());
    for (i, c) in classes_raw.iter().enumerate() {
        if !is_plain_object(c) {
            return Err(format!("tokenLifecycle.classes[{i}] 必须是对象"));
        }
        let id = c
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|s| valid_id(s))
            .ok_or_else(|| format!("tokenLifecycle.classes[{i}].id 非法"))?
            .to_string();
        if id == fallback {
            return Err(format!("类别 id 不能与 fallback 相同: {id}"));
        }
        if !seen.insert(id.clone()) {
            return Err(format!("类别 id 重复: {id}"));
        }
        let label = c
            .get("label")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("类别 {id} 缺少 label"))?
            .to_string();
        let family = c
            .get("family")
            .and_then(|v| v.as_str())
            .unwrap_or("other")
            .to_string();
        if !valid_id(&family) {
            return Err(format!("类别 {id} 的 family 非法: {family}"));
        }
        let enter = c
            .get("enter")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("类别 {id} 缺少 enter 表达式"))?
            .to_string();
        let stay = match c.get("stay") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
            _ => return Err(format!("类别 {id} 的 stay 表达式非法")),
        };
        let exit = match c.get("exit") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
            _ => return Err(format!("类别 {id} 的 exit 表达式非法")),
        };
        let min_dwell_blocks = match c.get("minDwellBlocks") {
            None | Some(Value::Null) => 1,
            Some(v) => v
                .as_u64()
                .filter(|n| *n >= 1)
                .ok_or_else(|| format!("类别 {id} 的 minDwellBlocks 必须是 >=1 的整数"))?,
        };
        let min_enter_sec = match c.get("minEnterSec") {
            None | Some(Value::Null) => 0.0,
            Some(v) => v
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .ok_or_else(|| format!("类别 {id} 的 minEnterSec 必须是非负有限数"))?,
        };
        let mut refs: Vec<String> = Vec::new();
        let mut push = |mut r: Vec<String>| {
            for k in r.drain(..) {
                if !refs.contains(&k) {
                    refs.push(k);
                }
            }
        };
        let (r, enter_plan) = parse_expr(&evaluator, &enter, &id, "enter", known_factor_keys)?;
        push(r);
        let (stay_plan, exit_plan);
        if let Some(s) = &stay {
            let (r, p) = parse_expr(&evaluator, s, &id, "stay", known_factor_keys)?;
            push(r);
            stay_plan = Some(p);
        } else {
            stay_plan = None;
        }
        if let Some(s) = &exit {
            let (r, p) = parse_expr(&evaluator, s, &id, "exit", known_factor_keys)?;
            push(r);
            exit_plan = Some(p);
        } else {
            exit_plan = None;
        }
        refs.sort();
        classes.push(LifecycleClass {
            id,
            label,
            family,
            enter,
            stay,
            exit,
            min_dwell_blocks,
            min_enter_sec,
            refs,
        });
        plans.push(ClassPlans {
            enter: enter_plan,
            stay: stay_plan,
            exit: exit_plan,
        });
    }

    // 版本号 = 归一化定义（含优先级顺序）的稳定内容哈希；配置改一个字即新版本。
    let mut canonical = String::new();
    canonical.push_str("v1|fallback=");
    canonical.push_str(&fallback);
    if min_tradable_age_sec > 0.0 {
        canonical.push_str(&format!("|minTradableAgeSec={:.3}", min_tradable_age_sec));
    }
    for c in &classes {
        canonical.push_str("\x1f");
        canonical.push_str(&c.id);
        canonical.push('\x1e');
        canonical.push_str(&c.label);
        canonical.push('\x1e');
        canonical.push_str(&c.family);
        canonical.push('\x1e');
        canonical.push_str(&c.enter);
        canonical.push('\x1e');
        canonical.push_str(c.stay.as_deref().unwrap_or(""));
        canonical.push('\x1e');
        canonical.push_str(c.exit.as_deref().unwrap_or(""));
        canonical.push('\x1e');
        canonical.push_str(&c.min_dwell_blocks.to_string());
        if c.min_enter_sec > 0.0 {
            canonical.push('\x1e');
            canonical.push_str(&format!("minEnterSec={:.3}", c.min_enter_sec));
        }
    }
    let version = format!("TL-{:012x}", fnv1a64(canonical.as_bytes()) & 0xffff_ffff_ffff);

    Ok(Some(TokenLifecycleConfig {
        version,
        fallback,
        fallback_label,
        classes: Arc::new(classes),
        min_tradable_age_sec,
        plans: Arc::new(plans),
    }))
}

#[derive(Debug, Clone, PartialEq)]
pub struct LifecycleState {
    pub token_type: String,
    pub label: String,
    pub family: String,
    pub since_block: i64,
    pub dwell_blocks: u64,
    pub last_block: i64,
    pub rule: String,
    /// 命中类别的因子证据（只含该类 refs 里的键）。
    pub evidence: Vec<(String, Value)>,
    pub version: String,
    /// 进入确认挂起：候选类别与其 enter 条件首次满足时刻（epoch ms；0=未开始）。
    /// 不写入 metadata/段，仅状态机内部用于 minEnterSec 确认窗。
    pub pending_type: Option<String>,
    pub pending_since_ms: i64,
}

impl LifecycleState {
    pub fn to_metadata(&self) -> Value {
        serde_json::json!({
            "tokenType": self.token_type,
            "label": self.label,
            "family": self.family,
            "sinceBlock": self.since_block,
            "dwellBlocks": self.dwell_blocks,
            "rule": self.rule,
            "version": self.version,
        })
    }
}

fn evidence_for(refs: &[String], factors: &FactorResults) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for k in refs {
        if k == "tokenType" {
            continue;
        }
        let v = match factors {
            FactorResults::Object(obj) => obj.get_str(k),
            FactorResults::Map(_) => None,
            _ => None,
        };
        if let Some(v) = v {
            out.push((k.clone(), v.to_fixture_json()));
        }
    }
    out
}

fn make_state(
    cfg: &TokenLifecycleConfig,
    class: Option<&LifecycleClass>,
    block: i64,
    rule: String,
    evidence: Vec<(String, Value)>,
) -> LifecycleState {
    match class {
        Some(c) => LifecycleState {
            token_type: c.id.clone(),
            label: c.label.clone(),
            family: c.family.clone(),
            since_block: block,
            dwell_blocks: 1,
            last_block: block,
            rule,
            evidence,
            version: cfg.version.clone(),
            pending_type: None,
            pending_since_ms: 0,
        },
        None => LifecycleState {
            token_type: cfg.fallback.clone(),
            label: cfg.fallback_label.clone(),
            family: "other".into(),
            since_block: block,
            dwell_blocks: 1,
            last_block: block,
            rule,
            evidence: Vec::new(),
            version: cfg.version.clone(),
            pending_type: None,
            pending_since_ms: 0,
        },
    }
}

fn eval_plan_cond(plan: Option<&Plan>, factors: &FactorResults) -> bool {
    match plan {
        Some(p) => matches!(eval_plan_bool(p, factors), Ok(true)),
        None => false,
    }
}

fn eval_plan_enter(cfg: &TokenLifecycleConfig, idx: usize, factors: &FactorResults) -> bool {
    matches!(eval_plan_bool(&cfg.plans[idx].enter, factors), Ok(true))
}

fn pick_enter_idx(
    cfg: &TokenLifecycleConfig,
    factors: &FactorResults,
    exclude_idx: Option<usize>,
) -> Option<usize> {
    (0..cfg.classes.len())
        .find(|&i| Some(i) != exclude_idx && eval_plan_enter(cfg, i, factors))
}

enum LifecycleStep {
    Unchanged,
    Replace(LifecycleState),
}

fn attempt_enter_step(
    cfg: &TokenLifecycleConfig,
    prev: &LifecycleState,
    idx: usize,
    block_number: i64,
    factors: &FactorResults,
    dwell: u64,
    now_ms: i64,
) -> LifecycleStep {
    let c = &cfg.classes[idx];
    if c.min_enter_sec <= 0.0 {
        return LifecycleStep::Replace(make_state(
            cfg,
            Some(c),
            block_number,
            format!("enter:{}", c.id),
            evidence_for(&c.refs, factors),
        ));
    }
    let mut s = prev.clone();
    s.last_block = block_number;
    s.dwell_blocks = dwell;
    let target_ms = if s.pending_type.as_deref() == Some(c.id.as_str()) && s.pending_since_ms > 0 {
        s.pending_since_ms
    } else {
        now_ms
    };
    if now_ms > 0
        && target_ms > 0
        && now_ms - target_ms >= (c.min_enter_sec * 1000.0).ceil() as i64
    {
        LifecycleStep::Replace(make_state(
            cfg,
            Some(c),
            block_number,
            format!("enter:{}", c.id),
            evidence_for(&c.refs, factors),
        ))
    } else {
        s.pending_type = Some(c.id.clone());
        s.pending_since_ms = target_ms;
        LifecycleStep::Replace(s)
    }
}

fn keep_current_clearing_pending(prev: &LifecycleState, dwell: u64, block_number: i64) -> LifecycleStep {
    let mut s = prev.clone();
    s.last_block = block_number;
    s.dwell_blocks = dwell;
    s.pending_type = None;
    s.pending_since_ms = 0;
    LifecycleStep::Replace(s)
}

fn lifecycle_step(
    cfg: &TokenLifecycleConfig,
    prev: &LifecycleState,
    block_number: i64,
    factors: &FactorResults,
    now_ms: i64,
) -> LifecycleStep {
    if block_number == prev.last_block || block_number < prev.last_block {
        return LifecycleStep::Unchanged;
    }
    let dwell = prev.dwell_blocks + 1;
    if prev.token_type == cfg.fallback {
        return match pick_enter_idx(cfg, factors, None) {
            Some(i) => attempt_enter_step(cfg, prev, i, block_number, factors, dwell, now_ms),
            None => keep_current_clearing_pending(prev, dwell, block_number),
        };
    }
    let Some(cur_idx) = cfg.classes.iter().position(|c| c.id == prev.token_type) else {
        // 配置版本变更后旧 state 的类别已不存在：按新配置重新进入。
        return match pick_enter_idx(cfg, factors, None) {
            Some(i) => {
                let c = &cfg.classes[i];
                LifecycleStep::Replace(make_state(
                    cfg,
                    Some(c),
                    block_number,
                    format!("enter:{}", c.id),
                    evidence_for(&c.refs, factors),
                ))
            }
            None => LifecycleStep::Replace(make_state(
                cfg,
                None,
                block_number,
                "init:fallback".into(),
                Vec::new(),
            )),
        };
    };
    let cur = &cfg.classes[cur_idx];
    if prev.dwell_blocks < cur.min_dwell_blocks {
        return keep_current_clearing_pending(prev, dwell, block_number);
    }
    // 数组顺序=优先级：更高优先级类别的 enter 成立时立即升级（不被当前类别
    // 的 stay 锁死；否则低门槛类别如 suspected/cold 一旦进入就永远无法
    // 升级到 regular/early 等目标类别）——若目标类别配置了 minEnterSec，
    // 需连续满足满确认时长后才真正切换。
    if cur_idx > 0 {
        for i in 0..cur_idx {
            if eval_plan_enter(cfg, i, factors) {
                return attempt_enter_step(cfg, prev, i, block_number, factors, dwell, now_ms);
            }
        }
    }
    let exited = eval_plan_cond(cfg.plans[cur_idx].exit.as_deref(), factors);
    let stayed = match cfg.plans[cur_idx].stay.as_deref() {
        Some(p) => eval_plan_cond(Some(p), factors),
        None => eval_plan_enter(cfg, cur_idx, factors),
    };
    if !exited && stayed {
        return keep_current_clearing_pending(prev, dwell, block_number);
    }
    if let Some(i) = pick_enter_idx(cfg, factors, Some(cur_idx)) {
        return attempt_enter_step(cfg, prev, i, block_number, factors, dwell, now_ms);
    }
    LifecycleStep::Replace(make_state(
        cfg,
        None,
        block_number,
        if exited {
            format!("exit:{}", cur.id)
        } else {
            format!("lost:{}", cur.id)
        },
        Vec::new(),
    ))
}

/// 推进单 token 分类状态（纯函数；同块/迟到旧块返回原状态）。
/// `now_ms` 为当前 tick 时刻（epoch ms），仅用于 `minEnterSec` 进入确认窗；
/// 兼容旧调用方（无时刻信息）等价于 now_ms=0（minEnterSec=0 配置行为不变）。
pub fn advance_token_lifecycle_at(
    cfg: &TokenLifecycleConfig,
    prev: Option<&LifecycleState>,
    block_number: i64,
    now_ms: i64,
    factors: &FactorResults,
) -> LifecycleState {
    let Some(prev) = prev else {
        return match pick_enter_idx(cfg, factors, None) {
            Some(i) => {
                let c = &cfg.classes[i];
                if c.min_enter_sec <= 0.0 {
                    make_state(
                        cfg,
                        Some(c),
                        block_number,
                        format!("init:{}", c.id),
                        evidence_for(&c.refs, factors),
                    )
                } else {
                    let fallback_initial =
                        make_state(cfg, None, block_number, "init:fallback".into(), Vec::new());
                    match attempt_enter_step(cfg, &fallback_initial, i, block_number, factors, 1, now_ms) {
                        LifecycleStep::Replace(s) => s,
                        _ => fallback_initial,
                    }
                }
            }
            None => make_state(cfg, None, block_number, "init:fallback".into(), Vec::new()),
        };
    };
    match lifecycle_step(cfg, prev, block_number, factors, now_ms) {
        LifecycleStep::Unchanged => prev.clone(),
        LifecycleStep::Replace(s) => s,
    }
}

/// 兼容包装：无时刻信息（now_ms=0）；minEnterSec>0 的配置请用 `advance_token_lifecycle_at`。
pub fn advance_token_lifecycle(
    cfg: &TokenLifecycleConfig,
    prev: Option<&LifecycleState>,
    block_number: i64,
    factors: &FactorResults,
) -> LifecycleState {
    advance_token_lifecycle_at(cfg, prev, block_number, 0, factors)
}

fn advance_state_in_place_at(
    cfg: &TokenLifecycleConfig,
    state: &mut LifecycleState,
    block_number: i64,
    now_ms: i64,
    factors: &FactorResults,
) {
    match lifecycle_step(cfg, state, block_number, factors, now_ms) {
        LifecycleStep::Unchanged => {}
        LifecycleStep::Replace(s) => *state = s,
    }
}

#[derive(Debug, Clone, Default)]
pub struct TokenLifecycleTracker {
    pub states: HashMap<String, LifecycleState>,
    /// 可交易类别集合（由策略包买腿 tokenType 引用派生；None=尚未初始化）。
    pub tradable_types: Option<HashSet<String>>,
    /// token 连续处于可交易类别集合的起点时刻（epoch ms）；离开集合即清除。
    pub tradable_since_ms: HashMap<String, i64>,
    /// 已结束的可交易类别时段累计时长（ms；不含当前进行中的段）。
    pub tradable_acc_ms: HashMap<String, i64>,
    /// token 连续处于非可交易类别集合的起点时刻（epoch ms）；重新进入可交易集合即清除。
    /// 仅在「离开可交易集合」时起表（从未进入过可交易类别的 token 无此项 → outOfTradableSec=null）。
    pub out_of_tradable_since_ms: HashMap<String, i64>,
}

impl TokenLifecycleTracker {
    pub fn set_tradable_types(&mut self, types: HashSet<String>) {
        self.tradable_types = Some(types);
    }

    fn update_tradable_clock(
        &mut self,
        token: &str,
        token_type: &str,
        now_ms: i64,
        degradation: bool,
    ) {
        let is_tradable = self
            .tradable_types
            .as_ref()
            .map(|s| s.contains(token_type))
            .unwrap_or(false);
        if is_tradable {
            self.tradable_since_ms
                .entry(token.to_string())
                .or_insert(now_ms);
            // 重新进入可交易集合：跌出计时清零。
            self.out_of_tradable_since_ms.remove(token);
        } else {
            if let Some(since) = self.tradable_since_ms.remove(token) {
                // 离开可交易集合：本段结算进累计可交易时长。
                if now_ms > since {
                    *self.tradable_acc_ms.entry(token.to_string()).or_insert(0) +=
                        now_ms - since;
                }
            }
            if degradation {
                // 退化类别（cold / 弱庄 / fallback）：起连续跌出计时。
                self.out_of_tradable_since_ms
                    .entry(token.to_string())
                    .or_insert(now_ms);
            } else {
                // 向上/中性非可交易类别（如 hot、做市早段）：不算跌出可交易类型。
                self.out_of_tradable_since_ms.remove(token);
            }
        }
    }

    /// 连续处于可交易类别集合的时长（ms）；当前不在可交易类别或尚未记录 → None。
    pub fn tradable_age_ms(&self, token: &str, now_ms: i64) -> Option<i64> {
        self.tradable_since_ms
            .get(token)
            .map(|since| now_ms.saturating_sub(*since))
    }

    /// 整个生命周期中累计处于可交易类别集合的时长（ms，as-of now）：
    /// 已结束时段累计 + 当前进行中时段（自进入起至 now）。
    /// 从未进入可交易类别 / 尚未记录 → None。
    pub fn tradable_total_ms(&self, token: &str, now_ms: i64) -> Option<i64> {
        let acc = self.tradable_acc_ms.get(token).copied();
        let since = self.tradable_since_ms.get(token).copied();
        match (acc, since) {
            (None, None) => None,
            (acc, since) => Some(
                acc.unwrap_or(0)
                    + since.map(|s| (now_ms - s).max(0)).unwrap_or(0),
            ),
        }
    }

    /// 当前连续跌出可交易类别集合（非可交易类型）的时长（ms，as-of now）：
    /// 仅在离开可交易集合后存在；当前在可交易集合内 / 从未进入过可交易类别 → None。
    pub fn out_of_tradable_ms(&self, token: &str, now_ms: i64) -> Option<i64> {
        self.out_of_tradable_since_ms
            .get(token)
            .map(|since| now_ms.saturating_sub(*since).max(0))
    }

    /// 原地推进并返回状态引用（热路径用；无每 tick clone / 字符串分配）。
    pub fn observe_ref_at(
        &mut self,
        token: &str,
        cfg: &TokenLifecycleConfig,
        block_number: i64,
        now_ms: i64,
        factors: &FactorResults,
    ) -> &LifecycleState {
        if !self.states.contains_key(token) {
            let st = advance_token_lifecycle_at(cfg, None, block_number, now_ms, factors);
            let tt = st.token_type.clone();
            self.states.insert(token.to_string(), st);
            let degradation = cfg.is_degradation_type(&tt);
            self.update_tradable_clock(token, &tt, now_ms, degradation);
            return self.states.get(token).expect("lifecycle state just inserted");
        }
        let st = self.states.get_mut(token).expect("checked contains_key");
        advance_state_in_place_at(cfg, st, block_number, now_ms, factors);
        let tt = st.token_type.clone();
        let degradation = cfg.is_degradation_type(&tt);
        self.update_tradable_clock(token, &tt, now_ms, degradation);
        self.states.get(token).expect("checked contains_key")
    }

    pub fn observe_ref(
        &mut self,
        token: &str,
        cfg: &TokenLifecycleConfig,
        block_number: i64,
        factors: &FactorResults,
    ) -> &LifecycleState {
        self.observe_ref_at(token, cfg, block_number, 0, factors)
    }

    pub fn observe_at(
        &mut self,
        token: &str,
        cfg: &TokenLifecycleConfig,
        block_number: i64,
        now_ms: i64,
        factors: &FactorResults,
    ) -> LifecycleState {
        self.observe_ref_at(token, cfg, block_number, now_ms, factors).clone()
    }

    pub fn observe(
        &mut self,
        token: &str,
        cfg: &TokenLifecycleConfig,
        block_number: i64,
        factors: &FactorResults,
    ) -> LifecycleState {
        self.observe_ref(token, cfg, block_number, factors).clone()
    }

    pub fn get(&self, token: &str) -> Option<&LifecycleState> {
        self.states.get(token)
    }

    pub fn metadata_for(&self, token: &str) -> Option<Value> {
        self.states.get(token).map(|s| s.to_metadata())
    }

    pub fn clear(&mut self, token: &str) {
        self.states.remove(token);
        self.tradable_since_ms.remove(token);
        self.tradable_acc_ms.remove(token);
        self.out_of_tradable_since_ms.remove(token);
    }
}

/// 连续类别段（按区块推进，只在切换处开新段）。
#[derive(Debug, Clone, PartialEq)]
pub struct LifecycleSegment {
    pub token_address: String,
    pub token_type: String,
    pub label: String,
    pub family: String,
    pub start_block: i64,
    /// epoch ms
    pub start_time: i64,
    pub end_block: i64,
    /// epoch ms
    pub end_time: i64,
    pub since_block: i64,
    pub rule: String,
    pub evidence: Vec<(String, Value)>,
}

/// 段构建：把逐区块状态收敛成连续类别段。
#[derive(Debug, Clone, Default)]
pub struct LifecycleSegmentBuilder {
    open: HashMap<String, LifecycleSegment>,
    completed: Vec<LifecycleSegment>,
    last: HashMap<String, (i64, i64)>,
}

impl LifecycleSegmentBuilder {
    pub fn observe(
        &mut self,
        token: &str,
        block_number: i64,
        block_time_ms: i64,
        state: &LifecycleState,
    ) {
        if let Some(last) = self.last.get(token) {
            if block_number <= last.0 {
                return; // 同块/迟到旧块不改显示
            }
        }
        match self.last.get_mut(token) {
            Some(v) => *v = (block_number, block_time_ms),
            None => {
                self.last
                    .insert(token.to_string(), (block_number, block_time_ms));
            }
        }
        if let Some(seg) = self.open.get_mut(token) {
            if seg.token_type == state.token_type {
                seg.end_block = block_number;
                seg.end_time = block_time_ms;
                return;
            }
            let new_seg = LifecycleSegment {
                token_address: token.to_string(),
                token_type: state.token_type.clone(),
                label: state.label.clone(),
                family: state.family.clone(),
                start_block: block_number,
                start_time: block_time_ms,
                end_block: block_number,
                end_time: block_time_ms,
                since_block: state.since_block,
                rule: state.rule.clone(),
                evidence: state.evidence.clone(),
            };
            let old = std::mem::replace(seg, new_seg);
            self.completed.push(old);
            return;
        }
        self.open.insert(
            token.to_string(),
            LifecycleSegment {
                token_address: token.to_string(),
                token_type: state.token_type.clone(),
                label: state.label.clone(),
                family: state.family.clone(),
                start_block: block_number,
                start_time: block_time_ms,
                end_block: block_number,
                end_time: block_time_ms,
                since_block: state.since_block,
                rule: state.rule.clone(),
                evidence: state.evidence.clone(),
            },
        );
    }

    /// 取走已闭合的段（类别切换时产生），供持久化队列消费。
    pub fn take_completed(&mut self) -> Vec<LifecycleSegment> {
        std::mem::take(&mut self.completed)
    }

    /// 当前未闭合段（end 取最后观察点）。
    pub fn open_segment(&self, token: &str) -> Option<LifecycleSegment> {
        let mut s = self.open.get(token)?.clone();
        if let Some((b, t)) = self.last.get(token) {
            s.end_block = *b;
            s.end_time = *t;
        }
        Some(s)
    }

    /// 返回所有段（含未闭合的当前段，end 取最后观察点）。
    pub fn snapshot(&self) -> Vec<LifecycleSegment> {
        let mut out = self.completed.clone();
        for (token, seg) in &self.open {
            let mut s = seg.clone();
            if let Some((b, t)) = self.last.get(token) {
                s.end_block = *b;
                s.end_time = *t;
            }
            out.push(s);
        }
        out.sort_by(|a, b| {
            a.start_block
                .cmp(&b.start_block)
                .then_with(|| a.token_address.cmp(&b.token_address))
        });
        out
    }

    /// 收尾：取走全部段（已完成 + 未闭合终段），清空内部缓冲。
    pub fn close_all(&mut self) -> Vec<LifecycleSegment> {
        let mut out = std::mem::take(&mut self.completed);
        for (token, seg) in &self.open {
            let mut s = seg.clone();
            if let Some((b, t)) = self.last.get(token) {
                s.end_block = *b;
                s.end_time = *t;
            }
            out.push(s);
        }
        self.open.clear();
        out
    }
}

/// 从点位判据文本里提取 `tokenType == 'x'` / `tokenType == "x"` 引用的类别 id。
pub fn extract_token_type_ids(expr: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let bytes = expr.as_bytes();
    let needle = b"tokenType";
    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            // 必须是独立标识符
            let before_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let after = i + needle.len();
            let after_ok = after >= bytes.len() || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_');
            if before_ok && after_ok {
                let rest = &expr[after..];
                let trimmed = rest.trim_start();
                if let Some(after_op) = trimmed.strip_prefix("==").or_else(|| trimmed.strip_prefix("===")) {
                    let a = after_op.trim_start();
                    let mut cs = a.chars();
                    if let Some(q) = cs.next().filter(|c| *c == '\'' || *c == '"') {
                        let body = &a[q.len_utf8()..];
                        if let Some(end) = body.find(q) {
                            let id = &body[..end];
                            if valid_id(id) && !out.iter().any(|x| x == id) {
                                out.push(id.to_string());
                            }
                        }
                    }
                }
            }
            i += needle.len();
        } else {
            i += 1;
        }
    }
    out
}

/// 校验点位判据里 `tokenType == "X"` 引用的类别都在分类配置里（缺类启动 fail-fast）。
pub fn validate_token_type_refs_against(
    cfg: &TokenLifecycleConfig,
    point_type_id: &str,
    expr: &str,
) -> Result<(), String> {
    let known = cfg.known_type_ids();
    for id in extract_token_type_ids(expr) {
        if !known.contains(&id) {
            return Err(format!(
                "pointType {point_type_id} 引用未定义的 tokenType: {id}（实验 tokenLifecycle 配置缺少该类别）"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cfg() -> TokenLifecycleConfig {
        compile_token_lifecycle_config(
            &json!({
                "fallback": "other",
                "classes": [
                    {"id":"hot","label":"高热","family":"heat","enter":"x >= 10","stay":"x >= 5","exit":"x <= 1","minDwellBlocks":2},
                    {"id":"cold","label":"冷门","family":"cold","enter":"x <= 2","minDwellBlocks":1}
                ]
            }),
            None,
        )
        .unwrap()
        .unwrap()
    }

    fn factors(x: f64) -> FactorResults {
        FactorResults::from_js_value(
            &crate::js_value::JsValue::from_fixture_json(&json!({"x": x})).unwrap(),
        )
    }

    #[test]
    fn state_machine_respects_dwell_and_exit() {
        let c = cfg();
        let s1 = advance_token_lifecycle(&c, None, 1, &factors(10.0));
        assert_eq!(s1.token_type, "hot");
        let s2 = advance_token_lifecycle(&c, Some(&s1), 2, &factors(0.0));
        assert_eq!(s2.token_type, "hot"); // minDwellBlocks=2：第二块仍保持
        let s3 = advance_token_lifecycle(&c, Some(&s2), 3, &factors(0.0));
        assert_eq!(s3.token_type, "cold"); // x<=2 命中 cold
    }

    #[test]
    fn min_enter_sec_requires_continuous_confirmation() {
        let c = compile_token_lifecycle_config(
            &json!({
                "fallback": "other",
                "classes": [
                    {"id":"hot","label":"高热","family":"heat","enter":"x >= 10","stay":"x >= 5","minDwellBlocks":1,"minEnterSec":2}
                ]
            }),
            None,
        )
        .unwrap()
        .unwrap();
        let s1 = advance_token_lifecycle_at(&c, None, 1, 1000, &factors(10.0));
        assert_eq!(s1.token_type, "other");
        assert_eq!(s1.pending_type.as_deref(), Some("hot"));
        let s2 = advance_token_lifecycle_at(&c, Some(&s1), 2, 2500, &factors(10.0));
        assert_eq!(s2.token_type, "other");
        let s3 = advance_token_lifecycle_at(&c, Some(&s2), 3, 3000, &factors(10.0));
        assert_eq!(s3.token_type, "hot");
        assert!(s3.pending_type.is_none());
        // 中途 enter 失效 → 挂起清零，重新计时
        let a = advance_token_lifecycle_at(&c, None, 1, 1000, &factors(10.0));
        let b = advance_token_lifecycle_at(&c, Some(&a), 2, 1500, &factors(0.0));
        assert_eq!(b.token_type, "other");
        assert!(b.pending_type.is_none());
        let d = advance_token_lifecycle_at(&c, Some(&b), 3, 2000, &factors(10.0));
        assert_eq!(d.token_type, "other");
        let e = advance_token_lifecycle_at(&c, Some(&d), 4, 3500, &factors(10.0));
        assert_eq!(e.token_type, "other");
        let f = advance_token_lifecycle_at(&c, Some(&e), 5, 4000, &factors(10.0));
        assert_eq!(f.token_type, "hot");
    }

    #[test]
    fn tradable_clock_is_continuous_within_set_and_resets_on_exit() {
        let c = compile_token_lifecycle_config(
            &json!({
                "fallback": "other",
                "minTradableAgeSec": 12,
                "classes": [
                    {"id":"a","label":"A","family":"mm","enter":"x >= 10","stay":"x >= 5","minDwellBlocks":1},
                    {"id":"b","label":"B","family":"mm","enter":"x >= 2 AND x < 5","minDwellBlocks":1},
                    {"id":"c","label":"C","family":"cold","enter":"x <= 1","minDwellBlocks":1}
                ]
            }),
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(c.min_tradable_age_sec, 12.0);
        let mut tr = TokenLifecycleTracker::default();
        tr.set_tradable_types(["a".to_string(), "b".to_string()].into_iter().collect());
        let s1 = tr.observe_at("t", &c, 1, 1000, &factors(10.0));
        assert_eq!(s1.token_type, "a");
        assert_eq!(tr.tradable_age_ms("t", 5000), Some(4000));
        // 集合内切换 a -> b：不清零
        let s2 = tr.observe_at("t", &c, 2, 12000, &factors(3.0));
        assert_eq!(s2.token_type, "b");
        assert_eq!(tr.tradable_age_ms("t", 13000), Some(12000));
        // 累计可交易时长（as-of 当前）：1s 起进行中段
        assert_eq!(tr.tradable_total_ms("t", 13000), Some(12000));
        // 离开可交易集合到 c：清除
        let s3 = tr.observe_at("t", &c, 3, 20000, &factors(0.0));
        assert_eq!(s3.token_type, "c");
        assert_eq!(tr.tradable_age_ms("t", 21000), None);
        // 跌出可交易集合计时：20s 起算，as-of 递增；重新进入清零
        assert_eq!(tr.out_of_tradable_ms("t", 21000), Some(1000));
        assert_eq!(tr.out_of_tradable_ms("t", 26000), Some(6000));
        // 离开后累计不清零：1s~20s 段 19000ms 已结算
        assert_eq!(tr.tradable_total_ms("t", 21000), Some(19000));
        // 重新进入：重新计时；累计在旧段基础上继续加；跌出计时清除
        let s4 = tr.observe_at("t", &c, 4, 30000, &factors(10.0));
        assert_eq!(s4.token_type, "a");
        assert_eq!(tr.tradable_age_ms("t", 31000), Some(1000));
        assert_eq!(tr.tradable_total_ms("t", 31000), Some(20000));
        assert_eq!(tr.out_of_tradable_ms("t", 31000), None);
        // 再次跌出：重新从本次离开时刻起算
        let s5 = tr.observe_at("t", &c, 5, 40000, &factors(0.0));
        assert_eq!(s5.token_type, "c");
        assert_eq!(tr.out_of_tradable_ms("t", 42000), Some(2000));
        // 从未进入可交易类别 → None
        assert_eq!(tr.tradable_total_ms("never", 5000), None);
        assert_eq!(tr.out_of_tradable_ms("never", 5000), None);
        assert!(compile_token_lifecycle_config(
            &json!({"fallback":"other","minTradableAgeSec":-1,"classes":[{"id":"a","label":"A","family":"mm","enter":"x >= 10"}]}),
            None
        ).is_err());
    }

    #[test]
    fn upward_neutral_class_does_not_start_out_of_tradable_clock() {
        let c = compile_token_lifecycle_config(
            &json!({
                "fallback": "other",
                "classes": [
                    {"id":"a","label":"A","family":"mm","enter":"x >= 10","minDwellBlocks":1},
                    {"id":"hot","label":"高热","family":"heat","enter":"x >= 2 AND x < 10","minDwellBlocks":1},
                    {"id":"cold","label":"冷门","family":"cold","enter":"x <= 1","minDwellBlocks":1}
                ]
            }),
            None,
        )
        .unwrap()
        .unwrap();
        let mut tr = TokenLifecycleTracker::default();
        tr.set_tradable_types(["a".to_string()].into_iter().collect());
        tr.observe_at("t", &c, 1, 1000, &factors(10.0));
        assert_eq!(tr.observe_at("t", &c, 2, 2000, &factors(10.0)).token_type, "a");
        // 涨入 hot（非可交易类别但非退化）：不得起跌出退圈计时
        assert_eq!(tr.observe_at("t", &c, 3, 3000, &factors(5.0)).token_type, "hot");
        assert_eq!(tr.out_of_tradable_ms("t", 15000), None);
        // 之后退化到 cold：才从进入 cold 时刻起算跌出计时
        assert_eq!(tr.observe_at("t", &c, 4, 16000, &factors(0.0)).token_type, "cold");
        assert_eq!(tr.out_of_tradable_ms("t", 18000), Some(2000));
        // 再次向上回 hot：跌出计时清零
        assert_eq!(tr.observe_at("t", &c, 5, 20000, &factors(5.0)).token_type, "hot");
        assert_eq!(tr.out_of_tradable_ms("t", 25000), None);
    }

    #[test]
    fn same_and_late_blocks_do_not_change() {
        let c = cfg();
        let s1 = advance_token_lifecycle(&c, None, 5, &factors(10.0));
        assert_eq!(advance_token_lifecycle(&c, Some(&s1), 5, &factors(0.0)).token_type, "hot");
        assert_eq!(advance_token_lifecycle(&c, Some(&s1), 4, &factors(0.0)).last_block, 5);
    }

    #[test]
    fn fallback_not_sticky() {
        let c = cfg();
        let s1 = advance_token_lifecycle(&c, None, 1, &factors(6.0));
        assert_eq!(s1.token_type, "other");
        let s2 = advance_token_lifecycle(&c, Some(&s1), 2, &factors(10.0));
        assert_eq!(s2.token_type, "hot");
    }

    #[test]
    fn config_rejects_unknown_factor_and_token_type_ref() {
        let known: HashSet<String> = ["y".to_string()].into_iter().collect();
        let r = compile_token_lifecycle_config(
            &json!({"fallback":"other","classes":[{"id":"hot","label":"高热","enter":"x >= 10"}]}),
            Some(&known),
        );
        assert!(r.is_err());
        let r2 = compile_token_lifecycle_config(
            &json!({"fallback":"other","classes":[{"id":"hot","label":"高热","enter":"tokenType == 'a'"}]}),
            None,
        );
        assert!(r2.is_err());
    }

    #[test]
    fn extract_refs() {
        assert_eq!(
            extract_token_type_ids("tokenType == \"market_maker_regular\" AND x >= 5"),
            vec!["market_maker_regular".to_string()]
        );
        assert_eq!(extract_token_type_ids("tokenType == 'cold' AND x <= 1"), vec!["cold".to_string()]);
        assert_eq!(extract_token_type_ids("notTokenType == \"a\" AND tokenType >= 1"), Vec::<String>::new());
    }

    #[test]
    fn precompiled_plans_match_evaluate_str_over_default_config() {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../config/token-lifecycle/default.json");
        let text = std::fs::read_to_string(&p).expect("默认分类配置缺失");
        let raw: Value = serde_json::from_str(&text).expect("默认分类配置 JSON 非法");
        let cfg = compile_token_lifecycle_config(&raw, None).unwrap().unwrap();
        let c = crate::condition_evaluator::ConditionEvaluator::new();
        // 多组覆盖全阈值区间的合成因子值（低/中/高/边界）
        let value_sets: Vec<Vec<f64>> = vec![
            vec![0.0, 0.0, 0.0, 0.0],
            vec![1000.0, 1000.0, 1000.0, 1000.0],
            vec![-5.0, 0.5, 3.0, 25.0],
            vec![180.0, 0.05, 2.0, 1.2],
            vec![60.0, 20.0, 40.0, 80.0],
        ];
        for vals in value_sets {
            let mut map = serde_json::Map::new();
            let mut idx = 0usize;
            for cl in cfg.classes.iter() {
                for k in cl.refs.iter() {
                    map.insert(
                        k.clone(),
                        json!(vals[idx % vals.len()] * (1.0 + idx as f64 * 0.01)),
                    );
                    idx += 1;
                }
            }
            let fr = FactorResults::from_js_value(
                &crate::js_value::JsValue::from_fixture_json(&Value::Object(map)).unwrap(),
            );
            for (i, cl) in cfg.classes.iter().enumerate() {
                let enter_str = matches!(c.evaluate_str(&cl.enter, &fr), Ok(true));
                let enter_plan = matches!(
                    crate::fast_plan::eval_plan_bool(&cfg.plans[i].enter, &fr),
                    Ok(true)
                );
                assert_eq!(enter_str, enter_plan, "enter mismatch class={}", cl.id);
                if let Some(s) = &cl.stay {
                    let a = matches!(c.evaluate_str(s, &fr), Ok(true));
                    let b = matches!(
                        crate::fast_plan::eval_plan_bool(
                            cfg.plans[i].stay.as_ref().expect("stay plan"),
                            &fr
                        ),
                        Ok(true)
                    );
                    assert_eq!(a, b, "stay mismatch class={}", cl.id);
                }
                if let Some(x) = &cl.exit {
                    let a = matches!(c.evaluate_str(x, &fr), Ok(true));
                    let b = matches!(
                        crate::fast_plan::eval_plan_bool(
                            cfg.plans[i].exit.as_ref().expect("exit plan"),
                            &fr
                        ),
                        Ok(true)
                    );
                    assert_eq!(a, b, "exit mismatch class={}", cl.id);
                }
            }
        }
    }

    #[test]
    fn observe_ref_matches_advance_token_lifecycle() {
        let c = cfg();
        let mut tr = TokenLifecycleTracker::default();
        let mut prev: Option<LifecycleState> = None;
        let seq = [(1i64, 10.0), (2, 0.0), (3, 0.0), (4, 2.0), (4, 10.0), (5, 6.0), (6, 10.0)];
        for (blk, x) in seq {
            let fr = factors(x);
            let expected = advance_token_lifecycle(&c, prev.as_ref(), blk, &fr);
            let got = tr.observe_ref("t", &c, blk, &fr).clone();
            assert_eq!(expected.token_type, got.token_type, "block={blk} x={x}");
            assert_eq!(expected.rule, got.rule);
            assert_eq!(expected.last_block, got.last_block);
            assert_eq!(expected.dwell_blocks, got.dwell_blocks);
            assert_eq!(expected.since_block, got.since_block);
            prev = Some(got);
        }
    }

    #[test]
    fn segments_merge_and_split() {
        let c = cfg();
        let mut b = LifecycleSegmentBuilder::default();
        let s1 = advance_token_lifecycle(&c, None, 1, &factors(10.0));
        b.observe("t", 1, 1000, &s1);
        let s2 = advance_token_lifecycle(&c, Some(&s1), 2, &factors(12.0));
        b.observe("t", 2, 2000, &s2);
        assert!(b.take_completed().is_empty());
        let s3 = advance_token_lifecycle(&c, Some(&s2), 3, &factors(0.0));
        assert_eq!(s3.token_type, "cold");
        b.observe("t", 3, 3000, &s3);
        let done = b.take_completed();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].token_type, "hot");
        assert_eq!(done[0].start_block, 1);
        assert_eq!(done[0].end_block, 2);
    }

    #[test]
    fn runtime_lifecycle_resolution_uses_default_config_and_experiment_only_as_switch() {
        let default_cfg = json!({"version": 1, "fallback": "other", "classes": [{"id": "cold"}]});
        let drifted = json!({
            "tokenLifecycle": {
                "version": 1,
                "fallback": "other",
                "classes": [{"id": "hot"}, {"id": "zhuang_self_play"}]
            }
        });
        // 实验内嵌 classes 被忽略：开启时永远返回默认配置
        assert_eq!(
            resolve_runtime_token_lifecycle(&drifted, Some(&default_cfg)).unwrap(),
            default_cfg
        );
        // 缺 key / null / false / enabled:false 均关闭
        for cfg in [
            json!({}),
            json!({"tokenLifecycle": null}),
            json!({"tokenLifecycle": false}),
            json!({"tokenLifecycle": {"enabled": false, "classes": [{"id": "x"}]}}),
        ] {
            assert_eq!(
                resolve_runtime_token_lifecycle(&cfg, Some(&default_cfg)).unwrap(),
                Value::Null
            );
            assert!(!experiment_token_lifecycle_enabled(&cfg).unwrap());
        }
        // 开启但未注入默认配置 / 默认配置非对象 → fail-fast（不静默关闭）
        assert!(resolve_runtime_token_lifecycle(&drifted, None).is_err());
        assert!(resolve_runtime_token_lifecycle(&drifted, Some(&Value::Null)).is_err());
        assert!(resolve_runtime_token_lifecycle(&drifted, Some(&json!([]))).is_err());
        // 非法实验开关形态 → fail-fast
        assert!(experiment_token_lifecycle_enabled(&json!({"tokenLifecycle": "on"})).is_err());
        assert!(
            experiment_token_lifecycle_enabled(&json!({"tokenLifecycle": {"enabled": "yes"}}))
                .is_err()
        );
    }
}
