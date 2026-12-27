//! `_resolveStrategyPack` / `_buildStrategyConfig` pure implementation
//! (AbstractTradingEngine.js L472-726) with injected pack row + clock.

use crate::js_value::FactorKeySet;

use super::constants::FactorKeySets;
use super::error::StrategyError;
use super::normalize::{normalize_sell_kind, normalize_sell_leg_debounce};
use super::value::{map_get, JsVal, OrderedMap};

#[derive(Debug, Clone)]
pub struct PackRow {
    pub id: JsVal,
    pub name: JsVal,
    pub version: JsVal,
    pub definition: JsVal,
}

#[derive(Debug, Clone)]
pub struct PackResolveDeps {
    pub pack_row: Option<PackRow>,
    /// DB lookup error message (`error?.message || '未找到'` fallback when empty).
    pub pack_error: Option<String>,
    pub fa_keys: FactorKeySet,
    pub resolved_at: String,
}

impl PackResolveDeps {
    pub fn new(pack_row: Option<PackRow>, resolved_at: impl Into<String>) -> Self {
        Self {
            pack_row,
            pack_error: None,
            fa_keys: FactorKeySets::baseline().fa,
            resolved_at: resolved_at.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedStrategyPack {
    pub early_return: bool,
    pub experiment_id: JsVal,
    pub strategy_definition: Option<JsVal>,
    pub strategy_resolved: Option<JsVal>,
}

fn js_no_strategy_error(experiment_id: &JsVal) -> StrategyError {
    StrategyError::error(format!(
        "实验 {} 没有配置交易策略。请在实验配置中设置顶层 config.strategyId（策略库交易策略包）。",
        experiment_id.js_to_string()
    ))
}

/// Pure `_resolveStrategyPack` (no DB; pack row + timestamp injected).
pub fn resolve_strategy_pack(
    cfg_in: &JsVal,
    experiment_id: &JsVal,
    deps: &PackResolveDeps,
) -> Result<ResolvedStrategyPack, StrategyError> {
    let cfg = if cfg_in.js_truthy() {
        cfg_in.clone()
    } else {
        JsVal::object()
    };

    let mut state = ResolvedStrategyPack {
        early_return: false,
        experiment_id: experiment_id.clone(),
        strategy_definition: None,
        strategy_resolved: None,
    };

    // 3. Legacy embedded legs vs missing strategyId.
    let strategies_config = cfg.prop("strategiesConfig");
    let legacy_legs = strategies_config.js_truthy()
        && (strategies_config.prop("buyStrategies").as_array().is_some()
            || strategies_config.prop("sellStrategies").as_array().is_some());
    let strategy_id = cfg.prop("strategyId");
    if !strategy_id.js_truthy() {
        if legacy_legs {
            return Err(StrategyError::error(format!(
                "[T202] 实验 {} 携带旧内嵌策略腿（strategiesConfig.buy/sellStrategies）——已不前向兼容。请在策略库建/选交易策略包，并把实验 config 换为顶层 strategyId（克隆脚本 clone-experiment.cjs --pack <包名> 可转换；存量实验行不迁移不删除）",
                experiment_id.js_to_string()
            )));
        }
        state.early_return = true;
        return Ok(state);
    }

    // 4. Pack lookup.
    if deps.pack_error.is_some() || deps.pack_row.is_none() {
        let msg = deps
            .pack_error
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("未找到");
        return Err(StrategyError::error(format!(
            "[T202] 策略包解析失败（strategyId={}）: {}",
            strategy_id.js_to_string(),
            msg
        )));
    }
    let row = deps.pack_row.as_ref().unwrap();
    let def = row.definition.clone();

    // 5. Minimal definition shape.
    let buy_legs = def.prop("buyLegs");
    let sell_legs = def.prop("sellLegs");
    let def_ok = def.js_truthy()
        && def.is_object_like()
        && buy_legs.as_array().map(|a| !a.is_empty()).unwrap_or(false)
        && sell_legs.as_array().map(|a| !a.is_empty()).unwrap_or(false);
    if !def_ok {
        return Err(StrategyError::error(format!(
            "[T202] 策略包 {} definition 非法（buyLegs/sellLegs 须为非空数组）",
            row.name.js_to_string()
        )));
    }

    // 6. stallClose retired
    if def.prop("stallClose").js_truthy() {
        return Err(StrategyError::error(format!(
            "[T233] 策略包 {} v{} 携带已退役段 stallClose——断流卖出已腿化（stall 签名卖腿 condition 含 idleSecSinceLastSubstantialTick）。请将包升级为 stall 卖腿形态（deploy-trading-strategy.cjs 最新版产物）",
            row.name.js_to_string(),
            row.version.js_to_string()
        )));
    }

    // 7. T263 sell-leg debounce whole-pack defence
    {
        let arr = sell_legs.as_array().unwrap_or(&[]);
        let mut bad: Vec<String> = Vec::new();
        for (i, leg) in arr.iter().enumerate() {
            let leg_check = if leg.js_truthy() {
                leg.clone()
            } else {
                JsVal::object()
            };
            let r = normalize_sell_leg_debounce(&leg_check);
            if let Some(err) = r.error {
                let id_suffix = if leg.js_truthy() {
                    let id = leg.prop("id");
                    if id.js_truthy() {
                        format!("({})", id.js_to_string())
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };
                bad.push(format!("卖腿[{}]{} {}", i, id_suffix, err));
            }
        }
        if !bad.is_empty() {
            return Err(StrategyError::error(format!(
                "[T263] 策略包 {} v{} 有 {}/{} 条卖腿未按新口径配置去抖（卖腿去抖是卖出策略的一部分，无引擎级缺省）——拒绝启动：\n  {}\n（存量包可用 scripts/migrate-sell-debounce-legs.cjs 补齐，或在策略库页逐腿配置）",
                row.name.js_to_string(),
                row.version.js_to_string(),
                bad.len(),
                arr.len(),
                bad.join("\n  ")
            )));
        }
    }

    // 8. T29X sellKind whole-pack defence
    {
        let arr = sell_legs.as_array().unwrap_or(&[]);
        let mut bad: Vec<String> = Vec::new();
        for (i, leg) in arr.iter().enumerate() {
            let leg_check = if leg.js_truthy() {
                leg.clone()
            } else {
                JsVal::object()
            };
            let r = normalize_sell_kind(&leg_check, "sell");
            if let Some(err) = r.error {
                let id_suffix = if leg.js_truthy() {
                    let id = leg.prop("id");
                    if id.js_truthy() {
                        format!("({})", id.js_to_string())
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };
                bad.push(format!("卖腿[{}]{} {}", i, id_suffix, err));
            }
        }
        if !bad.is_empty() {
            return Err(StrategyError::error(format!(
                "[T29X] 策略包 {} v{} 有 {} 条卖腿卖出信号二分类配置非法——拒绝启动：\n  {}",
                row.name.js_to_string(),
                row.version.js_to_string(),
                bad.len(),
                bad.join("\n  ")
            )));
        }
    }

    // 9. Cache + strategyResolved audit.
    let resolved_entries: Vec<(String, JsVal)> = vec![
        ("id".into(), row.id.clone()),
        ("name".into(), row.name.clone()),
        ("version".into(), row.version.clone()),
        ("resolvedAt".into(), JsVal::String(deps.resolved_at.clone())),
        (
            "legs".into(),
            JsVal::object_from(vec![
                ("buyLegs".into(), buy_legs.clone()),
                ("sellLegs".into(), sell_legs.clone()),
            ]),
        ),
    ];
    let strategy_resolved = JsVal::object_from(resolved_entries);

    state.strategy_definition = Some(def);
    state.strategy_resolved = Some(strategy_resolved);
    Ok(state)
}

impl ResolvedStrategyPack {
    /// `_buildStrategyConfig()` — returns `{buyStrategies, sellStrategies}` object.
    pub fn build_strategy_config(&self) -> Result<JsVal, StrategyError> {
        let def = match &self.strategy_definition {
            Some(d) => d,
            None => return Err(js_no_strategy_error(&self.experiment_id)),
        };
        let buy_legs = def.prop("buyLegs");
        let sell_legs = def.prop("sellLegs");
        Ok(JsVal::object_from(vec![
            ("buyStrategies".into(), buy_legs),
            ("sellStrategies".into(), sell_legs),
        ]))
    }
}

/// Result of `_buildStrategyConfig` error path when no definition is cached.
pub fn build_strategy_config_without_pack(experiment_id: &JsVal) -> Result<JsVal, StrategyError> {
    Err(js_no_strategy_error(experiment_id))
}

// ── strategyResolved writeback (best-effort) ─────────────────────────────────

#[derive(Debug, Clone)]
pub enum ConfigUpdateOutcome {
    /// `updateConfig` resolved with this JS value (`undefined`/`null`/`{success:true}`...).
    Ok(JsVal),
    /// `updateConfig` threw.
    Err(String),
}

#[derive(Debug, Clone)]
pub struct WritebackOutcome {
    /// Merged config passed to `updateConfig` (`{...cfg, strategyResolved}`, always built
    /// before the update call — faithful to JS even when the update fails/throws).
    pub merged_config: JsVal,
    /// Merged config to keep in memory (`None` = memory not updated).
    pub updated_config: Option<JsVal>,
    pub warning: Option<String>,
}

/// Exact JS writeback semantics (AbstractTradingEngine.js L688-693):
/// only `result && result.success === false` or a thrown update keeps memory unchanged.
pub fn apply_strategy_resolved_writeback(
    cfg: &JsVal,
    resolved: &JsVal,
    outcome: ConfigUpdateOutcome,
) -> WritebackOutcome {
    let mut entries = match cfg {
        JsVal::Object(entries) => entries.as_ref().clone(),
        _ => Vec::new(),
    };
    if let Some(slot) = entries.iter_mut().find(|(k, _)| k == "strategyResolved") {
        slot.1 = resolved.clone();
    } else {
        entries.push(("strategyResolved".to_string(), resolved.clone()));
    }
    let merged_config = JsVal::object_from(entries);
    match outcome {
        ConfigUpdateOutcome::Err(msg) => WritebackOutcome {
            merged_config,
            updated_config: None,
            warning: Some(format!(
                "strategyResolved 审计写回异常（不影响启动）: {}",
                msg
            )),
        },
        ConfigUpdateOutcome::Ok(result) => {
            let failed = result.js_truthy()
                && matches!(result.prop("success"), JsVal::Bool(false));
            if failed {
                let err = result.prop("error");
                let msg = if err.js_truthy() {
                    err.js_to_string()
                } else {
                    "未知错误".to_string()
                };
                return WritebackOutcome {
                    merged_config,
                    updated_config: None,
                    warning: Some(format!(
                        "strategyResolved 审计写回失败（不影响启动）: {}",
                        msg
                    )),
                };
            }
            WritebackOutcome {
                updated_config: Some(merged_config.clone()),
                merged_config,
                warning: None,
            }
        }
    }
}

/// Helper: look up a key in `OrderedMap` (exported for convenience).
pub fn ordered_get<'a>(m: &'a OrderedMap, key: &str) -> Option<&'a JsVal> {
    map_get(m.entries(), key)
}
