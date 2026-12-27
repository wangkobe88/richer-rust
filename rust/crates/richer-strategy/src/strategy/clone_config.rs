//! `scripts/clone-experiment.cjs` pure config transforms (10 functions + 2
//! constants). Zero DB/network/clock. CLI shell + DB IO live in `richer-cli`.

use std::sync::Arc;

use super::value::JsVal;

fn set(v: &mut JsVal, k: &str, val: JsVal) {
    if let JsVal::Object(arc) = v {
        let entries = Arc::make_mut(arc);
        if let Some(pos) = entries.iter().position(|(key, _)| key == k) {
            entries[pos].1 = val;
        } else {
            entries.push((k.to_string(), val));
        }
    }
}

fn del(v: &mut JsVal, k: &str) {
    if let JsVal::Object(arc) = v {
        let entries = Arc::make_mut(arc);
        entries.retain(|(key, _)| key != k);
    }
}

fn has(v: &JsVal, k: &str) -> bool {
    matches!(v, JsVal::Object(arc) if arc.iter().any(|(key, _)| key == k))
}

fn is_plain_obj(v: &JsVal) -> bool {
    matches!(v, JsVal::Object(_))
}

fn strict_eq(a: &JsVal, b: &JsVal) -> bool {
    match (a, b) {
        (JsVal::Undefined, JsVal::Undefined) => true,
        (JsVal::Null, JsVal::Null) => true,
        (JsVal::Bool(x), JsVal::Bool(y)) => x == y,
        (JsVal::Number(x), JsVal::Number(y)) => x == y,
        (JsVal::String(x), JsVal::String(y)) => x == y,
        _ => false,
    }
}

fn utf16_slice(s: &str, start: usize, end: usize) -> String {
    let units: Vec<u16> = s.encode_utf16().collect();
    let a = start.min(units.len());
    let b = end.min(units.len());
    if b <= a {
        return String::new();
    }
    String::from_utf16_lossy(&units[a..b])
}

fn live_std_ws() -> Vec<(&'static str, JsVal)> {
    vec![
        ("buySignalMaxPerToken", JsVal::Number(15.0)),
        (
            "factorSellFilter",
            JsVal::object_pairs([("enabled", JsVal::Bool(true))]),
        ),
        (
            "factorParams",
            JsVal::object_pairs([("netBuyWinTrades", JsVal::Number(12.0))]),
        ),
        (
            "accountHealthCheck",
            JsVal::object_pairs([
                ("enabled", JsVal::Bool(true)),
                ("firstWindowMin", JsVal::Number(10.0)),
                ("fastIntervalSec", JsVal::Number(30.0)),
                ("slowIntervalSec", JsVal::Number(120.0)),
            ]),
        ),
        (
            "observationSignals",
            JsVal::object_pairs([
                ("enabled", JsVal::Bool(true)),
                ("intervalMs", JsVal::Number(60000.0)),
                ("maxPerToken", JsVal::Number(3.0)),
                ("marketCapThreshold", JsVal::Number(27.0)),
            ]),
        ),
        ("signalGatePerTickEval", JsVal::Bool(false)),
    ]
}

fn live_std_top() -> Vec<(&'static str, JsVal)> {
    vec![(
        "positionManagement",
        JsVal::object_pairs([("perCardBNB", JsVal::Number(0.05))]),
    )]
}

/// `LIVE_STD_WS`.
pub fn live_std_ws_val() -> JsVal {
    JsVal::object_from(live_std_ws().into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

/// `LIVE_STD_TOP`.
pub fn live_std_top_val() -> JsVal {
    JsVal::object_from(live_std_top().into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn gmgn_prebuy_defaults() -> JsVal {
    JsVal::object_pairs([
        ("timeoutMs", JsVal::Number(3000.0)),
        ("perTokenTtlMs", JsVal::Number(5000.0)),
        ("failCooldownMs", JsVal::Number(10000.0)),
        ("saveRaw", JsVal::Bool(true)),
    ])
}

/// `stripPackOwnedKeys(cfg, changes)`.
pub fn strip_pack_owned_keys(cfg: &mut JsVal, changes: &mut Vec<String>) {
    for sec in ["fourmemeWs", "flapWs", "gangWs"] {
        let mut ws = cfg.prop(sec);
        if !is_plain_obj(&ws) {
            continue;
        }
        for seg in ["cheatCheck", "buyPointCheck"] {
            let mut section = ws.prop(seg);
            if !is_plain_obj(&section) {
                continue;
            }
            if has(&section, "enabled") {
                del(&mut section, "enabled");
                changes.push(format!("剥 {}.{}.enabled（T202 归策略包）", sec, seg));
            }
            if seg == "cheatCheck" && has(&section, "actFrontGate") {
                del(&mut section, "actFrontGate");
                changes.push(format!("剥 {}.cheatCheck.actFrontGate（T202 归策略包）", sec));
            }
            if seg == "buyPointCheck" {
                let fc = section.prop("factorCheck");
                if is_plain_obj(&fc) && has(&fc, "enabled") {
                    let mut fc2 = fc;
                    del(&mut fc2, "enabled");
                    set(&mut section, "factorCheck", fc2);
                    changes.push(format!(
                        "剥 {}.buyPointCheck.factorCheck.enabled（T202 归策略包）",
                        sec
                    ));
                }
            }
            set(&mut ws, seg, section);
        }
        set(cfg, sec, ws);
    }
    if has(cfg, "stallClose") {
        del(cfg, "stallClose");
        changes.push("剥顶层 stallClose（T202 归策略包 definition）".to_string());
    }
    if has(cfg, "burstCooldown") {
        del(cfg, "burstCooldown");
        changes.push("剥顶层 burstCooldown（T202 归策略包 definition）".to_string());
    }
}

/// `applyPackReference(cfg, packId, changes)` → `(strategyId, isLegacy)`.
pub fn apply_pack_reference(
    cfg: &mut JsVal,
    pack_id: Option<&JsVal>,
    changes: &mut Vec<String>,
) -> Result<(JsVal, bool), String> {
    let sc = cfg.prop("strategiesConfig");
    let legacy = sc.js_truthy()
        && (matches!(sc.prop("buyStrategies"), JsVal::Array(_))
            || matches!(sc.prop("sellStrategies"), JsVal::Array(_)));
    if cfg.prop("strategyId").js_truthy() {
        del(cfg, "strategyResolved");
    }
    if let Some(pid_raw) = pack_id.filter(|v| v.js_truthy()) {
        let pid = pid_raw.clone();
        let disp = pid.js_to_string();
        set(cfg, "strategyId", pid);
        changes.push(format!(
            "config.strategyId={}{}",
            disp,
            if legacy { "（旧腿形状转换）" } else { "（换包）" }
        ));
    } else if !cfg.prop("strategyId").js_truthy() {
        return Err("基底为旧内嵌腿形状（strategiesConfig.buy/sellStrategies）——T202 后克隆必须 --pack <策略包名|uuid> 转换（旧腿不迁移不复制）".to_string());
    }
    if legacy {
        let mut sc2 = sc;
        let buy_n = sc2.prop("buyStrategies").as_array().map(|a| a.len()).unwrap_or(0);
        let sell_n = sc2
            .prop("sellStrategies")
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0);
        del(&mut sc2, "buyStrategies");
        del(&mut sc2, "sellStrategies");
        if matches!(sc2.prop("libraryRefs"), JsVal::Array(_)) {
            del(&mut sc2, "libraryRefs");
        }
        changes.push(format!(
            "剥旧内嵌腿 {} 条+libraryRefs（T202：腿唯一来源=策略包）",
            buy_n + sell_n
        ));
        set(cfg, "strategiesConfig", sc2);
    }
    Ok((cfg.prop("strategyId"), legacy))
}

/// `ensureLiveStandardSections(cfg, sec, changes)`.
pub fn ensure_live_standard_sections(cfg: &mut JsVal, sec: &str, changes: &mut Vec<String>) {
    let mut ws = if cfg.prop(sec).js_truthy() {
        cfg.prop(sec)
    } else {
        set(cfg, sec, JsVal::object());
        JsVal::object()
    };
    if !is_plain_obj(&ws) {
        ws = JsVal::object();
    }
    for (k, v) in live_std_ws() {
        let cur = ws.prop(k);
        if matches!(k, "accountHealthCheck" | "observationSignals")
            && is_plain_obj(&cur)
            && matches!(cur.prop("enabled"), JsVal::Bool(false))
        {
            continue;
        }
        if is_plain_obj(&v) {
            let base = if is_plain_obj(&cur) { cur } else { JsVal::object() };
            let mut merged = base.clone();
            if let JsVal::Object(arc) = &v {
                for (k2, v2) in arc.iter() {
                    set(&mut merged, k2, v2.clone());
                }
                for (k2, v2) in arc.iter() {
                    if is_plain_obj(v2) {
                        let b2 = base.prop(k2);
                        let mut m2 = if is_plain_obj(&b2) { b2 } else { JsVal::object() };
                        if let JsVal::Object(a2) = v2 {
                            for (kk, vv) in a2.iter() {
                                set(&mut m2, kk, vv.clone());
                            }
                        }
                        set(&mut merged, k2, m2);
                    }
                }
            }
            if base.js_json_stringify() != merged.js_json_stringify() {
                set(&mut ws, k, merged);
                changes.push(format!("{}.{}→{}", sec, k, v.js_json_stringify()));
            }
        } else if !strict_eq(&cur, &v) {
            set(&mut ws, k, v.clone());
            changes.push(format!("{}.{}={}", sec, k, v.js_json_stringify()));
        }
    }
    set(cfg, sec, ws);
    for (k, v) in live_std_top() {
        let base = cfg.prop(k);
        if !is_plain_obj(&base) {
            set(cfg, k, v.clone());
            changes.push(format!("{}→{}", k, v.js_json_stringify()));
        } else {
            let mut merged = base.clone();
            if let JsVal::Object(arc) = &v {
                for (kk, vv) in arc.iter() {
                    set(&mut merged, kk, vv.clone());
                }
            }
            if base.js_json_stringify() != merged.js_json_stringify() {
                set(cfg, k, merged);
                changes.push(format!("{} merge←{}", k, v.js_json_stringify()));
            }
        }
    }
}

/// `convertMode(cfg, baseMode, targetMode, opts)` → `(cfg, mode, changes)`.
/// `opts` = `{ wallet?, liveParams? }`.
pub fn convert_mode(
    mut cfg: JsVal,
    base_mode: &str,
    target_mode: &str,
    opts: &JsVal,
) -> Result<(JsVal, String, Vec<String>), String> {
    let mut changes: Vec<String> = Vec::new();
    let mode = if target_mode.is_empty() {
        base_mode.to_string()
    } else {
        target_mode.to_string()
    };
    if mode != base_mode {
        if base_mode == "backtest" && cfg.prop("backtest").js_truthy() {
            del(&mut cfg, "backtest");
            changes.push("剥 backtest 段（含 signalGateReal/窗口）".to_string());
        }
        if cfg.prop("virtual").js_truthy() && mode != "virtual" {
            del(&mut cfg, "virtual");
            changes.push("剥 virtual 段".to_string());
        }
    }
    if mode == "live" {
        let plat = cfg.prop("platform");
        let sec = match &plat {
            JsVal::String(s) if s == "flap" => "flapWs",
            JsVal::String(s) if s == "gang" => "gangWs",
            _ => "fourmemeWs",
        };
        if !cfg.prop(sec).js_truthy() {
            set(&mut cfg, sec, JsVal::object());
        }
        let mut ws = cfg.prop(sec);
        for seg in ["cheatCheck", "buyPointCheck"] {
            let mut section = ws.prop(seg);
            if is_plain_obj(&section) && has(&section, "settleDelayMs") {
                del(&mut section, "settleDelayMs");
                set(&mut ws, seg, section);
                changes.push(format!(
                    "剥 {}.{}.settleDelayMs（回测直通值，live 回落 4000 waitIdle 帽）",
                    sec, seg
                ));
            }
        }
        if mode != base_mode {
            let wallet = opts.prop("wallet");
            if !wallet.js_truthy() || !wallet.prop("address").js_truthy() {
                return Err("mode=live 转换缺钱包（--executor / --reuse-wallet 必择一）".to_string());
            }
            let addr = wallet.prop("address").js_to_string();
            let exec = wallet.prop("executorId");
            set(&mut cfg, "wallet", wallet.clone());
            changes.push(format!(
                "wallet 注入: address={}… ({})",
                utf16_slice(&addr, 0, 10),
                if exec.js_truthy() { "executorId 引用" } else { "reuse 密文" }
            ));
            let live_params = opts.prop("liveParams");
            let disp = live_params.js_json_stringify();
            set(&mut ws, "live", live_params);
            changes.push(format!("{}.live={}", sec, disp));
        }
        set(&mut cfg, sec, ws);
        ensure_live_standard_sections(&mut cfg, sec, &mut changes);
    } else if mode == "virtual" && mode != base_mode {
        set(
            &mut cfg,
            "virtual",
            JsVal::object_pairs([
                ("initialBalance", JsVal::Number(100.0)),
                ("tradeAmount", JsVal::Number(0.1)),
            ]),
        );
        changes.push("virtual={initialBalance:100,tradeAmount:0.1}".to_string());
    }
    Ok((cfg, mode, changes))
}

/// `applyPerCardBnb(cfg, raw, changes)`.
pub fn apply_per_card_bnb(
    cfg: &mut JsVal,
    raw: &JsVal,
    changes: &mut Vec<String>,
) -> Result<f64, String> {
    let n = raw.js_to_number();
    let raw_is_bad = matches!(raw, JsVal::Undefined | JsVal::Null)
        || raw.js_to_string_trimmed().is_empty();
    if raw_is_bad || !n.is_finite() || n <= 0.0 {
        return Err(format!(
            "--per-card-bnb 须为正有限数，实际 {}",
            raw.js_json_stringify()
        ));
    }
    let base = {
        let pm = cfg.prop("positionManagement");
        if is_plain_obj(&pm) {
            pm
        } else {
            JsVal::object()
        }
    };
    let cur = base.prop("perCardBNB");
    let same = matches!(cur, JsVal::Number(x) if x == n);
    if !same {
        let mut next = base;
        set(&mut next, "perCardBNB", JsVal::Number(n));
        set(cfg, "positionManagement", next);
        changes.push(format!(
            "positionManagement.perCardBNB={}",
            richer_core::jsnum::number_to_string(n)
        ));
    }
    Ok(n)
}

/// `applyGmgnPreBuy(cfg, mode, spec, changes)`.
pub fn apply_gmgn_prebuy(
    cfg: &mut JsVal,
    mode: &str,
    spec: &str,
    changes: &mut Vec<String>,
) -> Result<JsVal, String> {
    if spec != "on" && spec != "off" {
        return Err(format!(
            "--gmgn-prebuy 仅支持 on|off，实际 {}",
            JsVal::str(spec).js_json_stringify()
        ));
    }
    if spec == "on" && mode == "backtest" {
        return Err("--gmgn-prebuy on 仅支持 virtual / live 实验，不得用于回测（回测零接线）".to_string());
    }
    let plat = cfg.prop("platform");
    let sec = match &plat {
        JsVal::String(s) if s == "flap" => "flapWs",
        JsVal::String(s) if s == "gang" => "gangWs",
        _ => "fourmemeWs",
    };
    let mut ws = if cfg.prop(sec).js_truthy() {
        cfg.prop(sec)
    } else {
        JsVal::object()
    };
    if !is_plain_obj(&ws) {
        ws = JsVal::object();
    }
    let prev = {
        let p = ws.prop("gmgnPreBuy");
        if is_plain_obj(&p) {
            p
        } else {
            JsVal::object()
        }
    };
    let mut next = if spec == "on" {
        let mut m = gmgn_prebuy_defaults();
        if let JsVal::Object(arc) = &prev {
            for (k, v) in arc.iter() {
                set(&mut m, k, v.clone());
            }
        }
        m
    } else {
        prev
    };
    set(&mut next, "enabled", JsVal::Bool(spec == "on"));
    set(&mut ws, "gmgnPreBuy", next.clone());
    set(cfg, sec, ws);
    changes.push(format!(
        "{}.gmgnPreBuy={}",
        sec,
        next.js_json_stringify()
    ));
    Ok(next)
}
