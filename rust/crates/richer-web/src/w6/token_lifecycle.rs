//! `GET /api/experiment/:id/token-lifecycle` — 代币生命周期分类段读取（只读派生表）。
//!
//! 按实验取最新一次分类 run（`token_lifecycle_runs`，created_at 倒序），返回该
//! token 的连续类别段（`token_lifecycle_segments`，按 start_block 升序），形状与
//! 信号页「代币生命周期类别」图一致（可用 `from`/`to` 粗筛时间窗）。

use richer_core::rsi::RsiTracker;
use serde_json::{Map, Value};

use crate::app::WebAppState;
use crate::http::{Request, Response};
use crate::repo::{self, Query};
use crate::time_fmt::parse_http_date_ms;
use crate::w2::{error_json, ok_data, qv, route_params};

fn str_or(v: Option<&Value>, fallback: &str) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => fallback.to_string(),
        Some(other) => other.to_string(),
    }
}

fn to_ms(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            if let Ok(n) = s.parse::<f64>() {
                Some(n)
            } else {
                parse_http_date_ms(s)
            }
        }
        _ => None,
    }
}

fn num_or_str_id(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Number(n)) => Value::Number(n.clone()),
        Some(Value::String(s)) => match s.parse::<i64>() {
            Ok(n) => Value::from(n),
            Err(_) => Value::String(s.clone()),
        },
        _ => Value::Null,
    }
}

/// 图表 RSI 重放每页条数（与 charts.rs 一致的 PostgREST 分页）。
const RSI_TICKS_PAGE: i64 = 5000;
const RSI_TICKS_MAX_ROWS: usize = 500_000;
/// FA 默认可靠价最小成交额（`FactorParams::min_price_update_bnb`）；仅用于图表重放过滤。
const RSI_MIN_PRICE_UPDATE_BNB: f64 = 0.002;

fn fetch_rsi_ticks(state: &WebAppState, token: &str) -> Result<Vec<Value>, String> {
    let mut rows: Vec<Value> = Vec::new();
    let mut offset: i64 = 0;
    loop {
        let q = Query::select_count(
            "wss_price_ticks",
            "id, block_number, log_index, block_time, price_bnb, bnb_amount, price_outlier",
        )
        .eq("token_address", Value::String(token.to_string()))
        .eq("price_outlier", Value::Bool(false))
        .order("block_number", true)
        .range(offset, offset + RSI_TICKS_PAGE - 1);
        let resp = repo::exec(state.db.as_ref(), q).map_err(|e| e.message)?;
        let page_len = resp.rows.len() as i64;
        rows.extend(resp.rows);
        offset += page_len;
        let total = resp.count;
        if page_len == 0 || matches!(total, Some(t) if rows.len() as i64 >= t) {
            break;
        }
        if rows.len() > RSI_TICKS_MAX_ROWS {
            return Err(format!(
                "token ticks 行数超护栏 {}（已拉 {}），拒绝重建 RSI",
                RSI_TICKS_MAX_ROWS,
                rows.len()
            ));
        }
    }
    Ok(rows)
}

fn num_field(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse::<f64>().ok(),
        _ => None,
    }
}

/// 从 wss_price_ticks 重放 RSI（只喂可靠价：非 outlier、price_bnb>0、
/// bnb_amount ≥ min_price_update_bnb；按链上真序 block_number/log_index 排序）。
/// 返回每个有可靠交易的区块一个点位（含动态 RSI/周期/固定块 RSI/量能与量能收缩）。
fn build_rsi_series(rows: &[Value]) -> Vec<Value> {
    // (block_number, log_index, ts_ms, price_bnb, bnb_amount, id)
    let mut ticks: Vec<(i64, i64, f64, f64, f64, i64)> = Vec::new();
    for r in rows {
        let outlier = matches!(r.get("price_outlier"), Some(Value::Bool(true)));
        if outlier {
            continue;
        }
        let Some(bn) = r.get("block_number").and_then(|v| v.as_i64()) else {
            continue;
        };
        let li = r.get("log_index").and_then(|v| v.as_i64()).unwrap_or(0);
        let ts = to_ms(r.get("block_time")).unwrap_or(0.0);
        let price = num_field(r.get("price_bnb")).unwrap_or(0.0);
        let bnb = num_field(r.get("bnb_amount")).unwrap_or(0.0);
        if !(price > 0.0 && price.is_finite() && bnb >= RSI_MIN_PRICE_UPDATE_BNB) {
            continue;
        }
        let id = r.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        ticks.push((bn, li, ts, price, bnb, id));
    }
    ticks.sort_by(|a, b| {
        (a.0, a.1, a.2, a.5)
            .partial_cmp(&(b.0, b.1, b.2, b.5))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut tracker = RsiTracker::default();
    let mut out: Vec<Value> = Vec::new();
    let mut i = 0usize;
    while i < ticks.len() {
        let bn = ticks[i].0;
        let mut last_ts = ticks[i].2;
        let mut j = i;
        while j < ticks.len() && ticks[j].0 == bn {
            let (_, _, ts, price, bnb, _) = ticks[j];
            tracker.on_reliable_tick(price, bnb, Some(bn), ts);
            last_ts = ts;
            j += 1;
        }
        let snap = tracker.snapshot();
        let mut m = Map::new();
        m.insert("t".into(), Value::from(last_ts));
        m.insert("blockNumber".into(), Value::from(bn));
        m.insert(
            "priceBnb".into(),
            tracker.current_price().map(Value::from).unwrap_or(Value::Null),
        );
        m.insert(
            "rsiLife".into(),
            snap.rsi_life.map(Value::from).unwrap_or(Value::Null),
        );
        m.insert(
            "rsiLifePeriod".into(),
            snap.rsi_life_period.map(Value::from).unwrap_or(Value::Null),
        );
        m.insert(
            "rsiBlock2".into(),
            snap.rsi_block2.map(Value::from).unwrap_or(Value::Null),
        );
        m.insert(
            "rsiBlock6".into(),
            snap.rsi_block6.map(Value::from).unwrap_or(Value::Null),
        );
        m.insert(
            "rsiBlock20".into(),
            snap.rsi_block20.map(Value::from).unwrap_or(Value::Null),
        );
        m.insert(
            "rsiBlock50".into(),
            snap.rsi_block50.map(Value::from).unwrap_or(Value::Null),
        );
        m.insert(
            "rsiLifePrev".into(),
            snap.rsi_life_prev.map(Value::from).unwrap_or(Value::Null),
        );
        m.insert(
            "priceVsPrevBlockClosePct".into(),
            snap.price_vs_prev_block_close_pct
                .map(Value::from)
                .unwrap_or(Value::Null),
        );
        m.insert(
            "blockVolShrinkPct".into(),
            snap.block_vol_shrink_pct
                .map(Value::from)
                .unwrap_or(Value::Null),
        );
        m.insert(
            "blockVolMa3Bnb".into(),
            snap.block_vol_ma3_bnb.map(Value::from).unwrap_or(Value::Null),
        );
        out.push(Value::Object(m));
        i = j;
    }
    out
}

const RUN_COLUMNS: &str = "id, classifier_version, definitions, source, status, created_at";

/// 1. 按实验取最新分类 run（`created_at` 倒序）。
fn fetch_run_for_experiment(
    state: &WebAppState,
    experiment_id: &str,
) -> Result<Option<Value>, String> {
    let run_q = Query::select("token_lifecycle_runs", RUN_COLUMNS)
        .eq("experiment_id", Value::String(experiment_id.to_string()))
        .order("created_at", false)
        .limit(1);
    repo::rows(state.db.as_ref(), run_q)
        .map(|rows| rows.into_iter().next())
        .map_err(|e| e.message)
}

/// 全局（与实验无关）取最新分类 run：该 token 有分类段的 run 里 `created_at` 最新的一条。
/// 同一 token 可能出现在多个实验的 run 里（如 0xb6da… 在 runs 68/82/88/175/293），
/// ticks 浏览页没有实验上下文，取最新 run 的段（与信号页「实验最新 run」语义一致）。
fn fetch_run_for_token(state: &WebAppState, token: &str) -> Result<Option<Value>, String> {
    let seg_q = Query::select("token_lifecycle_segments", "run_id")
        .eq("token_address", Value::String(token.to_string()))
        .order("id", false)
        .limit(2000);
    let seg_rows = repo::rows(state.db.as_ref(), seg_q).map_err(|e| e.message)?;
    let mut ids: Vec<Value> = Vec::new();
    for r in &seg_rows {
        if let Some(run_id) = r.get("run_id") {
            if !run_id.is_null() && !ids.iter().any(|prev| prev == run_id) {
                ids.push(run_id.clone());
            }
        }
    }
    if ids.is_empty() {
        return Ok(None);
    }
    let run_q = Query::select("token_lifecycle_runs", RUN_COLUMNS)
        .in_list("id", ids)
        .order("created_at", false)
        .limit(1);
    repo::rows(state.db.as_ref(), run_q)
        .map(|rows| rows.into_iter().next())
        .map_err(|e| e.message)
}

fn lifecycle_payload_response(
    state: &WebAppState,
    token: &str,
    run: Option<&Value>,
    from_ms: Option<f64>,
    to_ms_v: Option<f64>,
) -> Response {
    let mut segments: Vec<Value> = Vec::new();
    let mut all_segments_for_type: Vec<(f64, Option<f64>, String, String, String)> = Vec::new();
    if let Some(run) = run {
        let run_id = num_or_str_id(run.get("id"));
        // 2. 该 token 的分类段（start_block 升序）
        let seg_q = Query::select(
            "token_lifecycle_segments",
            "id, token_address, token_type, label, family, start_block, start_time, end_block, end_time, rule, evidence",
        )
        .eq("run_id", run_id.clone())
        .eq("token_address", Value::String(token.to_string()))
        .order("start_block", true)
        .limit(5000);
        let seg_rows = match repo::rows(state.db.as_ref(), seg_q) {
            Ok(r) => r,
            Err(e) => {
                state
                    .logger
                    .error("WebServer", &format!("token-lifecycle 段读取失败: {}", e.message));
                return error_json(500, &e.message);
            }
        };

    for r in seg_rows {
        let start_ms = to_ms(r.get("start_time")).unwrap_or(0.0);
        let end_ms = to_ms(r.get("end_time"));
        let token_type = str_or(r.get("token_type"), "other");
        let label = str_or(r.get("label"), &token_type);
        let family = str_or(r.get("family"), "other");
        all_segments_for_type.push((
            start_ms,
            end_ms,
            token_type.clone(),
            label.clone(),
            family.clone(),
        ));
        // 窗筛：e >= from && s <= to（语义同 JS TokenLifecycleStore.listSegments）
        if let Some(from) = from_ms {
            match end_ms {
                Some(e) if e < from => continue,
                None => { /* open-ended counts as +infinity -> keep */ }
                _ => {}
            }
        }
        if let Some(to) = to_ms_v {
            if start_ms > to {
                continue;
            }
        }
        let start_block = r.get("start_block").and_then(|v| v.as_i64()).unwrap_or(0);
        let end_block = r.get("end_block").and_then(|v| v.as_i64());
        let mut m = Map::new();
        m.insert("id".into(), r.get("id").cloned().unwrap_or(Value::Null));
        m.insert("tokenType".into(), Value::String(token_type.clone()));
        m.insert("label".into(), Value::String(label));
        m.insert("family".into(), Value::String(family));
        m.insert("startBlock".into(), Value::from(start_block));
        m.insert(
            "endBlock".into(),
            end_block.map(Value::from).unwrap_or(Value::Null),
        );
        m.insert("startTime".into(), Value::from(start_ms));
        m.insert(
            "endTime".into(),
            end_ms.map(Value::from).unwrap_or(Value::Null),
        );
        m.insert(
            "rule".into(),
            r.get("rule").cloned().unwrap_or(Value::Null),
        );
        m.insert(
            "evidence".into(),
            r.get("evidence").cloned().unwrap_or(Value::Null),
        );
        segments.push(Value::Object(m));
    }

    }

    // 3. RSI 核心指标序列（从 wss_price_ticks 按可靠价重放；无生命周期 run 也返回）
    let tick_rows = match fetch_rsi_ticks(state, token) {
        Ok(r) => r,
        Err(msg) => {
            state
                .logger
                .error("WebServer", &format!("token-lifecycle RSI 读取失败: {msg}"));
            return error_json(500, &msg);
        }
    };
    let mut rsi_series = build_rsi_series(&tick_rows);
    // 给每个 RSI 点位附上当时生效的生命周期类别（颜色按类别着色；无段则 null）
    all_segments_for_type.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    for pt in rsi_series.iter_mut() {
        let t = pt.get("t").and_then(|v| v.as_f64()).unwrap_or(f64::NAN);
        let mut hit: Option<&(f64, Option<f64>, String, String, String)> = None;
        for seg in &all_segments_for_type {
            if !t.is_finite() {
                break;
            }
            let seg_end = seg.1.unwrap_or(f64::INFINITY);
            if t >= seg.0 && (t < seg_end || (seg.1.is_none() && t >= seg.0)) {
                hit = Some(seg);
                break;
            }
        }
        let hit = hit.or_else(|| {
            // 边界/尾点（闭段 end_time 恰等于末 tick）回落：取 start <= t 的最后一个段，
            // 再不行取末段，保证有分类 run 时折线颜色不落灰。
            if !t.is_finite() {
                return all_segments_for_type.last();
            }
            let mut last = None;
            for seg in &all_segments_for_type {
                if seg.0 <= t {
                    last = Some(seg);
                }
            }
            last.or_else(|| all_segments_for_type.last())
        });
        if let Some(m) = pt.as_object_mut() {
            match hit {
                Some(seg) => {
                    m.insert("tokenType".into(), Value::String(seg.2.clone()));
                    m.insert("label".into(), Value::String(seg.3.clone()));
                    m.insert("family".into(), Value::String(seg.4.clone()));
                }
                None => {
                    m.insert("tokenType".into(), Value::Null);
                    m.insert("label".into(), Value::Null);
                    m.insert("family".into(), Value::Null);
                }
            }
        }
    }

    let (available, run_id, classifier_version, source, status, fallback, classes) =
        if let Some(run) = run {
            let defs = run.get("definitions").cloned().unwrap_or(Value::Null);
            let fallback = defs
                .get("fallback")
                .and_then(|v| v.as_str())
                .unwrap_or("other")
                .to_string();
            let classes = defs
                .get("classes")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new()));
            (
                true,
                num_or_str_id(run.get("id")),
                str_or(run.get("classifier_version"), ""),
                str_or(run.get("source"), "engine"),
                str_or(run.get("status"), "active"),
                fallback,
                classes,
            )
        } else {
            (
                false,
                Value::Null,
                String::new(),
                String::new(),
                String::new(),
                "other".to_string(),
                Value::Array(Vec::new()),
            )
        };

    let mut data = serde_json::json!({
        "available": available,
        "runId": run_id,
        "classifierVersion": classifier_version,
        "source": source,
        "status": status,
        "fallback": fallback,
        "classes": classes,
        "segments": segments,
        "rsiSeries": rsi_series,
    });
    if !available {
        data.as_object_mut()
            .unwrap()
            .insert("reason".into(), Value::String("no_run".into()));
    }
    ok_data(data)
}

pub fn token_lifecycle_route(
    state: &WebAppState,
    experiment_id: &str,
    req: &Request,
) -> Response {
    let token = match qv(req, "token") {
        Some(Value::String(s)) if !s.is_empty() => s,
        _ => return error_json(400, "缺少必需参数: token"),
    };
    let from_ms = to_ms(qv(req, "from").as_ref());
    let to_ms_v = to_ms(qv(req, "to").as_ref());
    let run = match fetch_run_for_experiment(state, experiment_id) {
        Ok(r) => r,
        Err(msg) => {
            state
                .logger
                .error("WebServer", &format!("token-lifecycle run 读取失败: {}", msg));
            return error_json(500, &msg);
        }
    };
    lifecycle_payload_response(state, &token, run.as_ref(), from_ms, to_ms_v)
}

/// 全局路由（ticks 浏览页，与实验无关）：
/// `GET /api/token-lifecycle?token=<地址>[&experiment=<id>&from=…&to=…]`
/// 无 `experiment` 时取该 token 有分类段的最新 run。
pub fn token_lifecycle_global_route(state: &WebAppState, req: &Request) -> Response {
    let token = match qv(req, "token") {
        Some(Value::String(s)) if !s.is_empty() => s,
        _ => return error_json(400, "缺少必需参数: token"),
    };
    let from_ms = to_ms(qv(req, "from").as_ref());
    let to_ms_v = to_ms(qv(req, "to").as_ref());
    let exp = match qv(req, "experiment") {
        Some(Value::String(s)) if !s.is_empty() => Some(s),
        _ => None,
    };
    let run_res = match exp {
        Some(id) => fetch_run_for_experiment(state, &id),
        None => fetch_run_for_token(state, &token),
    };
    let run = match run_res {
        Ok(r) => r,
        Err(msg) => {
            state
                .logger
                .error("WebServer", &format!("token-lifecycle run 读取失败: {}", msg));
            return error_json(500, &msg);
        }
    };
    lifecycle_payload_response(state, &token, run.as_ref(), from_ms, to_ms_v)
}

/// 路由入口：`/api/experiment/:id/token-lifecycle` → `(experiment_id)`；
/// `/api/token-lifecycle` → 全局（按 token 找最新 run）。
pub fn route(state: &WebAppState, req: &Request) -> Option<Response> {
    let path = req.path();
    if crate::w2::match_pattern(path, &["api", "token-lifecycle"]).is_some() {
        return Some(token_lifecycle_global_route(state, req));
    }
    let p = route_params!(crate::w2::match_pattern(
        path,
        &["api", "experiment", ":id", "token-lifecycle"]
    ))?;
    Some(token_lifecycle_route(state, &p[0], req))
}
