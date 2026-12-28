//! 全生命周期逐帧评估点位模式（patternType）表达式。
//!
//! 与 `token-lifecycle-backfill` 同款链上真序回放：把该 token 的 ticks 按区块
//! 喂进 FA（`process_tick`），每个有可处理 tick 的区块收盘后构造因子表
//! （`build_lifecycle_factor_map` 只物化模式表达式引用键）+ 注入合成因子
//! （RSI 快照 / 派生键 / 生命周期可交易时长），再逐条求值
//! `config/pattern-types/default.json` 里的**全部** patternType 表达式。
//!
//! 点位模式配置由调用方每次请求现读（WebFs 读盘）——新增/修改一条 patternType
//! 后重新请求即可看到新命中，无需重跑引擎或回填、也不落库。
//! 帧语义：区块收盘（该区块最后一笔非尘 tick 的时刻），与图表 RSI 序列点位同锚。

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use richer_core::synthetic::{
    OUT_OF_TRADABLE_SEC_KEY, TOKEN_CARDS_KEY, TRADABLE_AGE_SEC_KEY, TRADABLE_TOTAL_SEC_KEY,
};
use richer_engine::factor_adapter::{adapter_for_frame, with_rsi_factors};
use richer_fa::types::{FaTick, ProcessOptions, TokenInfo};
use richer_fa::{FaConfig, FactorAggregator, SharedFaState};
use richer_strategy::strategy::pattern_type::PatternTypeConfig;

use crate::js_json::{from_serde_value, JsonValue};
use crate::pure::token_meta_from_create_payload;
use crate::time_iso::js_date_value_ms;

/// 生命周期分类段（仅用于推导可交易类别时长合成键 `tradableAgeSec` 等）。
#[derive(Debug, Clone)]
pub struct PatternScanSegment {
    pub start_ms: f64,
    pub end_ms: Option<f64>,
    pub token_type: String,
    pub family: String,
}

/// 扫描输入选项。
pub struct PatternScanOptions<'a> {
    pub token: &'a str,
    /// `wss_events` token_create 行（含 `block_time` / `platform` / `payload`）；
    /// 缺失时退化为以首笔 tick 时刻为创建时刻的默认注册（市场/总量类因子会缺失）。
    pub token_create_row: Option<&'a Value>,
    /// `wss_price_ticks` 行（含 FA 所需列；顺序不限，函数内按链上真序排序）。
    pub ticks: &'a [Value],
    /// 已编译的点位模式配置（当前 `config/pattern-types/default.json`）。
    pub pattern_cfg: &'a PatternTypeConfig,
    /// 已落库的生命周期分类段（按 start_ms 升序）；空=无生命周期数据。
    pub segments: &'a [PatternScanSegment],
    /// 可交易类别 id 集合（策略包买腿引用的 tokenType）；用于 `tradableAgeSec` 等。
    pub tradable_types: &'a HashSet<String>,
    /// fallback 类别 id（如 `other`）；与 `family ∈ {cold, zhuang}` 同属退化类别。
    pub fallback_type: &'a str,
    /// 尘 tick 门限（`bnb_amount < min_tick_bnb` 不喂 FA，与回测 dustTickGate 同款）；
    /// 0 表示不过滤。
    pub min_tick_bnb: f64,
    /// 名单目录（`config/rosters`）；`Some` 时加载文件名单，让 famous/copy/smart 等
    /// 因子与引擎口径一致。
    pub roster_dir: Option<&'a str>,
}

/// 单条命中（pattern × 区块帧）。
#[derive(Debug, Clone, PartialEq)]
pub struct PatternScanHit {
    pub t: f64,
    pub block_number: i64,
    /// `"buy"` = 买入点位模式（`patterns`）；`"sell"` = 卖出点位模式（`sellPatterns`）。
    pub side: &'static str,
    pub pattern_id: String,
    pub token_type: Option<String>,
}

/// 扫描结果。
#[derive(Debug, Clone, Default)]
pub struct PatternScanResult {
    pub frame_count: usize,
    pub hits: Vec<PatternScanHit>,
    pub first_t: Option<f64>,
    pub last_t: Option<f64>,
}

fn row_f64(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse::<f64>().ok(),
        _ => None,
    }
}

fn row_i64(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse::<i64>().ok(),
        _ => None,
    }
}

fn row_ms(row: &Value) -> Option<f64> {
    let jv = from_serde_value(row);
    let bt = jv.get("block_time")?;
    if !bt.truthy() {
        return None;
    }
    let ms = js_date_value_ms(Some(bt));
    if ms.is_finite() {
        Some(ms)
    } else {
        None
    }
}

fn jsonval_str(v: Option<&JsonValue>) -> Option<String> {
    match v {
        Some(JsonValue::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(other) if other.truthy() => Some(other.js_to_string()),
        _ => None,
    }
}

fn jsonval_num(v: Option<&JsonValue>) -> Option<f64> {
    let n = v?.js_to_number();
    if n.is_finite() && n > 0.0 {
        Some(n)
    } else {
        None
    }
}

/// 模式表达式引用到的 FA 因子键（跳过合成键；派生合成键补其依赖 FA 键）。
fn pattern_needed_fa_keys(cfg: &PatternTypeConfig) -> Vec<String> {
    let mut set: HashSet<String> = HashSet::new();
    for p in cfg.patterns.iter().chain(cfg.sell_patterns.iter()) {
        for k in &p.refs {
            if richer_core::synthetic::is_synthetic_factor_key(k) {
                for dep in richer_core::synthetic::synthetic_dependency_keys(k) {
                    set.insert((*dep).to_string());
                }
            } else {
                set.insert(k.clone());
            }
        }
    }
    let mut out: Vec<String> = set.into_iter().collect();
    out.sort();
    out
}

struct SegClock {
    start_ms: f64,
    token_type: String,
    is_tradable: bool,
    since_at_start: Option<f64>,
    acc_at_start: f64,
    ever_tradable: bool,
    out_since: Option<f64>,
}

/// 从已落库生命周期段推导逐段可交易时钟快照（与 `TokenLifecycleTracker` 同口径：
/// 进入可交易类别集合起算当前连续时长；离开时结算累计；退化类别起跌出计时）。
fn build_seg_clocks(
    segments: &[PatternScanSegment],
    tradable_types: &HashSet<String>,
    fallback_type: &str,
) -> Vec<SegClock> {
    let mut segs: Vec<&PatternScanSegment> = segments.iter().collect();
    segs.sort_by(|a, b| a.start_ms.partial_cmp(&b.start_ms).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = Vec::with_capacity(segs.len());
    let mut episode_since: Option<f64> = None;
    let mut acc_ms = 0.0f64;
    let mut ever_tradable = false;
    let mut out_since: Option<f64> = None;
    for s in segs.iter() {
        let st = s.start_ms;
        let is_tradable = tradable_types.contains(&s.token_type);
        let degradation = s.token_type == fallback_type
            || s.family == "cold"
            || s.family == "zhuang";
        if is_tradable {
            // 集合内切类不清零：已是可交易段则沿用原起点（连续可交易时长）
            if episode_since.is_none() {
                episode_since = Some(st);
            }
            ever_tradable = true;
            out_since = None;
        } else {
            if let Some(since) = episode_since.take() {
                if st > since {
                    acc_ms += st - since;
                }
            }
            if degradation {
                // 连续退化段沿用首次跌出起点（or_insert 语义）
                if out_since.is_none() {
                    out_since = Some(st);
                }
            } else {
                out_since = None;
            }
        }
        out.push(SegClock {
            start_ms: st,
            token_type: s.token_type.clone(),
            is_tradable,
            since_at_start: episode_since,
            acc_at_start: acc_ms,
            ever_tradable,
            out_since,
        });
    }
    out
}

/// 某时刻的可交易合成键（tradableAgeSec / tradableTotalSec / outOfTradableSec）与盘面类别。
fn clock_at(clocks: &[SegClock], t_ms: f64) -> (Option<f64>, Option<f64>, Option<f64>, Option<String>) {
    if clocks.is_empty() {
        return (None, None, None, None);
    }
    let mut idx = 0usize;
    for (i, c) in clocks.iter().enumerate() {
        if c.start_ms <= t_ms {
            idx = i;
        } else {
            break;
        }
    }
    let c = &clocks[idx];
    let now = t_ms.max(c.start_ms);
    if c.is_tradable {
        let since = c.since_at_start.unwrap_or(c.start_ms);
        let age = ((now - since).max(0.0)) / 1000.0;
        let total = if c.ever_tradable {
            Some((c.acc_at_start + (now - since).max(0.0)) / 1000.0)
        } else {
            None
        };
        (Some(age), total, None, Some(c.token_type.clone()))
    } else {
        let out = c.out_since.map(|s| (now - s).max(0.0) / 1000.0);
        let total = if c.ever_tradable || c.acc_at_start > 0.0 {
            Some(c.acc_at_start / 1000.0)
        } else {
            None
        };
        (None, total, out, Some(c.token_type.clone()))
    }
}

fn build_fa_tick(row: &Value, token: &str, ts_ms: f64) -> FaTick {
    let mut tick_val = row.clone();
    if let Some(o) = tick_val.as_object_mut() {
        if !o.get("token_address").map(|v| v.is_string()).unwrap_or(false) {
            o.insert("token_address".into(), json!(token));
        }
        let price = row_f64(row.get("price_bnb")).unwrap_or(0.0);
        let bnb = row_f64(row.get("bnb_amount")).unwrap_or(0.0);
        let ta = row_f64(row.get("token_amount"))
            .filter(|v| v.is_finite() && *v != 0.0)
            .unwrap_or_else(|| if price != 0.0 { bnb / price } else { 0.0 });
        o.insert("timestamp".into(), json!(ts_ms));
        o.insert("token_amount".into(), json!(ta));
    }
    FaTick::from_json(&tick_val)
}

/// 逐帧扫描全部点位模式表达式。
pub fn scan_pattern_frames(opts: &PatternScanOptions) -> Result<PatternScanResult, String> {
    // 1. 链上真序排序 + 分块
    struct Block {
        bn: i64,
        ticks: Vec<Value>,
    }
    let mut indexed: Vec<(i64, i64, f64, usize, Value)> = Vec::with_capacity(opts.ticks.len());
    for (i, r) in opts.ticks.iter().enumerate() {
        if matches!(r.get("price_outlier"), Some(Value::Bool(true))) {
            continue;
        }
        let Some(bn) = row_i64(r.get("block_number")) else {
            continue;
        };
        let li = row_i64(r.get("log_index")).unwrap_or(0);
        let Some(ts) = row_ms(r) else {
            continue;
        };
        indexed.push((bn, li, ts, i, r.clone()));
    }
    indexed.sort_by(|a, b| {
        (a.0, a.1, a.2, a.3)
            .partial_cmp(&(b.0, b.1, b.2, b.3))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut blocks: Vec<Block> = Vec::new();
    for (bn, _li, _ts, _i, row) in indexed {
        if blocks.last().map(|b| b.bn == bn).unwrap_or(false) {
            blocks.last_mut().unwrap().ticks.push(row);
        } else {
            blocks.push(Block {
                bn,
                ticks: vec![row],
            });
        }
    }
    if blocks.is_empty() {
        return Ok(PatternScanResult::default());
    }

    // 2. FA 实例（与 backtest/live 同款：默认 factorParams + 文件名单）
    let shared = Arc::new(Mutex::new(SharedFaState::default()));
    if let Some(dir) = opts.roster_dir {
        let mut g = shared.lock().map_err(|_| "FA roster 共享态锁毒化".to_string())?;
        g.set_roster_dir(dir.to_string());
    }
    let fa_cfg = FaConfig::from_json(&json!({
        "fourmemeWs": {},
        "maintainClassifierTracks": false,
    }));
    let mut fa = FactorAggregator::new(fa_cfg, Arc::clone(&shared));
    if opts.roster_dir.is_some() {
        // 文件名单（fail-open，与引擎 init 一致；DB 名单 smart_bot/sniper 不加载）
        let _ = fa.load_copy_wallet_roster();
        let _ = fa.load_famous_copy_wallets();
        let _ = fa.load_famous_behavior_groups();
        let _ = fa.load_notorious_wallets();
        let _ = fa.load_smart_money_wallets();
        let _ = fa.load_machine_wallets();
        let _ = fa.load_gmgn_profiled_wallets();
        let _ = fa.load_sybil_clusters();
        let _ = fa.load_cheat_crew_wallets();
    }

    // 3. token_create → TokenInfo
    let first_ts = blocks
        .first()
        .and_then(|b| b.ticks.first())
        .and_then(row_ms)
        .unwrap_or(0.0);
    let (token_info, created_at_ms) = match opts.token_create_row {
        Some(row) => {
            let payload_js = row
                .get("payload")
                .map(from_serde_value)
                .unwrap_or(JsonValue::Null);
            let block_time_js = row
                .get("block_time")
                .map(from_serde_value)
                .unwrap_or(JsonValue::Null);
            let platform_js = row
                .get("platform")
                .map(from_serde_value)
                .unwrap_or(JsonValue::Null);
            let meta = token_meta_from_create_payload(
                Some(&platform_js),
                Some(&payload_js),
                Some(&block_time_js),
            );
            let create_ms = row_ms(row).unwrap_or(first_ts);
            let created = jsonval_num(meta.get("createdAtSec"))
                .map(|s| s * 1000.0)
                .unwrap_or(create_ms);
            let info = TokenInfo {
                created_at_ms: Some(created),
                total_supply: jsonval_num(meta.get("totalSupply")),
                name: jsonval_str(meta.get("name")),
                symbol: jsonval_str(meta.get("symbol")),
                creator_address: jsonval_str(meta.get("creator")),
                create_tx_hash: jsonval_str(meta.get("createTxHash")),
                platform: jsonval_str(meta.get("platform")),
                launch_price_bnb: jsonval_num(meta.get("launchPriceBnb")),
                graduation_threshold_bnb: jsonval_num(meta.get("graduationThresholdBnb")),
            };
            (info, created)
        }
        None => {
            let platform = blocks
                .first()
                .and_then(|b| b.ticks.first())
                .and_then(|r| r.get("platform"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            (
                TokenInfo {
                    created_at_ms: Some(first_ts),
                    platform,
                    ..TokenInfo::default()
                },
                first_ts,
            )
        }
    };
    fa.register_token(opts.token, &token_info, created_at_ms);

    // 4. 逐块喂 FA → 区块收盘帧评估全部 patternType 表达式
    let needed_keys = pattern_needed_fa_keys(opts.pattern_cfg);
    let clocks = build_seg_clocks(opts.segments, opts.tradable_types, opts.fallback_type);
    let dust_gate = opts.min_tick_bnb > 0.0;
    let mut result = PatternScanResult::default();
    for blk in &blocks {
        let mut last_ts: Option<f64> = None;
        for row in &blk.ticks {
            let Some(ts) = row_ms(row) else { continue };
            let bnb = row_f64(row.get("bnb_amount")).unwrap_or(0.0);
            if dust_gate && bnb < opts.min_tick_bnb {
                continue;
            }
            let ft = build_fa_tick(row, opts.token, ts);
            fa.process_tick(
                &ft,
                ProcessOptions {
                    emit_factors: false,
                    defer_wallet: false,
                },
            )
            .map_err(|e| format!("processTick 失败: {}", e.message()))?;
            last_ts = Some(ts);
        }
        let Some(frame_ts) = last_ts else { continue };
        let Some(map) = fa.build_lifecycle_factor_map(
            opts.token,
            frame_ts,
            if needed_keys.is_empty() {
                None
            } else {
                Some(needed_keys.as_slice())
            },
        ) else {
            continue;
        };
        let snapshot = fa.rsi_factors(opts.token);
        let mut fr = with_rsi_factors(adapter_for_frame(&map), snapshot.as_ref());
        let (tradable_age, tradable_total, out_of_tradable, token_type) =
            clock_at(&clocks, frame_ts);
        fr = fr.with_extra_numbers([
            (TRADABLE_TOTAL_SEC_KEY, tradable_total),
            (TRADABLE_AGE_SEC_KEY, tradable_age),
            (OUT_OF_TRADABLE_SEC_KEY, out_of_tradable),
            (TOKEN_CARDS_KEY, None),
        ]);
        result.frame_count += 1;
        if result.first_t.is_none() {
            result.first_t = Some(frame_ts);
        }
        result.last_t = Some(frame_ts);
        for def in opts.pattern_cfg.matching_patterns(&fr) {
            result.hits.push(PatternScanHit {
                t: frame_ts,
                block_number: blk.bn,
                side: "buy",
                pattern_id: def.id.clone(),
                token_type: token_type.clone(),
            });
        }
        for def in opts.pattern_cfg.matching_sell_patterns_for_scan(&fr) {
            result.hits.push(PatternScanHit {
                t: frame_ts,
                block_number: blk.bn,
                side: "sell",
                pattern_id: def.id.clone(),
                token_type: token_type.clone(),
            });
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use richer_strategy::strategy::pattern_type::{
        compile_pattern_type_config, default_pattern_known_factor_keys,
    };

    fn ms_of(iso: &str) -> f64 {
        let jv = from_serde_value(&json!(iso));
        js_date_value_ms(Some(&jv))
    }

    fn cfg() -> PatternTypeConfig {
        let raw = json!({
            "version": 1,
            "patterns": [
                {"id": "p_all", "label": "有成交", "condition": "tradeCount >= 1"},
                {"id": "p_tradable", "label": "可交易满1秒", "condition": "tradableAgeSec >= 1"},
                {"id": "p_never", "label": "永不命中", "condition": "tradeCount >= 999999"}
            ]
        });
        compile_pattern_type_config(&raw, Some(&default_pattern_known_factor_keys()))
            .expect("compile pattern cfg")
    }

    fn tick(bn: i64, li: i64, iso: &str, bnb: f64) -> Value {
        json!({
            "token_address": "0xtok",
            "block_number": bn,
            "log_index": li,
            "block_time": iso,
            "trade_type": "buy",
            "price_bnb": 1e-8,
            "price_usd": 1e-5,
            "bnb_amount": bnb,
            "token_amount": 1000000.0,
            "sender_address": "0xaaa",
            "trader_address": "0xaaa",
            "tx_hash": format!("0xtx{bn}"),
            "platform": "fourmeme",
            "price_outlier": false
        })
    }

    #[test]
    fn scans_all_patterns_per_block_with_dust_gate_and_tradable_age() {
        let t0 = ms_of("2026-12-28T00:00:00.000Z");
        let create = json!({
            "block_time": "2026-12-28T00:00:00.000Z",
            "platform": "fourmeme",
            "payload": {
                "totalSupply": 1000000000.0,
                "symbol": "T",
                "name": "T",
                "txHash": "0xcreate",
                "creator": "0xdev",
                "launchPriceBnb": 1e-9
            }
        });
        // bn100 在 t0（tradableAgeSec=0）；bn101 在 t0+2s（age=2s 命中）；
        // bn102 只有尘 tick（bnb<0.001）→ 不喂 FA、不算帧。
        let ticks = vec![
            tick(100, 1, "2026-12-28T00:00:00.000Z", 0.1),
            tick(101, 1, "2026-12-28T00:00:02.000Z", 0.1),
            tick(102, 1, "2026-12-28T00:00:03.000Z", 0.0005),
        ];
        let segments = vec![PatternScanSegment {
            start_ms: t0,
            end_ms: Some(t0 + 10_000.0),
            token_type: "market_maker_regular".to_string(),
            family: "mm".to_string(),
        }];
        let tradable: HashSet<String> =
            ["market_maker_regular".to_string()].into_iter().collect();
        let pattern_cfg = cfg();
        let res = scan_pattern_frames(&PatternScanOptions {
            token: "0xtok",
            token_create_row: Some(&create),
            ticks: &ticks,
            pattern_cfg: &pattern_cfg,
            segments: &segments,
            tradable_types: &tradable,
            fallback_type: "other",
            min_tick_bnb: 0.001,
            roster_dir: None,
        })
        .expect("scan");
        assert_eq!(res.frame_count, 2, "尘 tick 块不成帧");
        assert_eq!(res.first_t, Some(t0));
        assert_eq!(res.last_t, Some(t0 + 2000.0));
        let got: Vec<(i64, &str, Option<&str>)> = res
            .hits
            .iter()
            .map(|h| {
                (
                    h.block_number,
                    h.pattern_id.as_str(),
                    h.token_type.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                (100, "p_all", Some("market_maker_regular")),
                (101, "p_all", Some("market_maker_regular")),
                (101, "p_tradable", Some("market_maker_regular")),
            ],
            "每帧逐条评估全部模式；不短路、不产出未命中模式；config 顺序"
        );
        assert!(res.hits.iter().all(|h| h.pattern_id != "p_never"));
    }

    #[test]
    fn tradable_clock_is_continuous_within_set_and_resets_after_gap() {
        let t0 = 1_000_000.0f64;
        let segs = vec![
            PatternScanSegment { start_ms: t0, end_ms: Some(t0 + 2000.0), token_type: "A".into(), family: "mm".into() },
            PatternScanSegment { start_ms: t0 + 2000.0, end_ms: Some(t0 + 5000.0), token_type: "B".into(), family: "heat".into() },
            PatternScanSegment { start_ms: t0 + 5000.0, end_ms: Some(t0 + 7000.0), token_type: "cold_x".into(), family: "cold".into() },
            PatternScanSegment { start_ms: t0 + 7000.0, end_ms: None, token_type: "A".into(), family: "mm".into() },
        ];
        let tradable: HashSet<String> = ["A".to_string(), "B".to_string()].into_iter().collect();
        let clocks = build_seg_clocks(&segs, &tradable, "other");
        // 集合内 A→B 切类：age 连续不清零
        let (age, total, out, tt) = clock_at(&clocks, t0 + 3000.0);
        assert_eq!(age, Some(3.0));
        assert_eq!(total, Some(3.0));
        assert_eq!(out, None);
        assert_eq!(tt.as_deref(), Some("B"));
        // 离开集合进退化类：age=null、outOfTradableSec 起算、累计保留
        let (age, total, out, _) = clock_at(&clocks, t0 + 6000.0);
        assert_eq!(age, None);
        assert_eq!(total, Some(5.0));
        assert_eq!(out, Some(1.0));
        // 重新进入：age 从新段起算，total 继续累加
        let (age, total, out, _) = clock_at(&clocks, t0 + 8000.0);
        assert_eq!(age, Some(1.0));
        assert_eq!(total, Some(6.0));
        assert_eq!(out, None);
    }

    #[test]
    fn scans_sell_patterns_with_side_and_skips_position_required() {
        let known = default_pattern_known_factor_keys();
        let raw = json!({
            "version": 1,
            "patterns": [{"id": "p_all", "label": "有成交", "condition": "tradeCount >= 1"}],
            "sellPatterns": [
                {"id": "s_all", "label": "卖点", "condition": "tradeCount >= 1", "requiresPosition": false},
                {"id": "s_pos", "label": "持仓卖点", "condition": "profitPercent >= 1", "requiresPosition": true}
            ]
        });
        let pattern_cfg = compile_pattern_type_config(&raw, Some(&known)).expect("compile");
        let t0 = ms_of("2026-12-28T00:00:00.000Z");
        let create = json!({
            "block_time": "2026-12-28T00:00:00.000Z",
            "platform": "fourmeme",
            "payload": {
                "totalSupply": 1000000000.0, "symbol": "T", "name": "T",
                "txHash": "0xcreate", "creator": "0xdev", "launchPriceBnb": 1e-9
            }
        });
        let ticks = vec![tick(100, 1, "2026-12-28T00:00:00.000Z", 0.1)];
        let segments = vec![PatternScanSegment {
            start_ms: t0, end_ms: Some(t0 + 10_000.0),
            token_type: "market_maker_regular".to_string(), family: "mm".to_string(),
        }];
        let tradable: HashSet<String> = ["market_maker_regular".to_string()].into_iter().collect();
        let res = scan_pattern_frames(&PatternScanOptions {
            token: "0xtok",
            token_create_row: Some(&create),
            ticks: &ticks,
            pattern_cfg: &pattern_cfg,
            segments: &segments,
            tradable_types: &tradable,
            fallback_type: "other",
            min_tick_bnb: 0.001,
            roster_dir: None,
        })
        .expect("scan");
        let got: Vec<(&str, &str)> = res
            .hits
            .iter()
            .map(|h| (h.side, h.pattern_id.as_str()))
            .collect();
        assert_eq!(got, vec![("buy", "p_all"), ("sell", "s_all")]);
    }
}
