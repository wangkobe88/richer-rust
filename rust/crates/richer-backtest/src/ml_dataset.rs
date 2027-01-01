//! Research-only dataset generator: "buy at every block-end point, let the
//! current strategy pack's sell legs manage the hypothetical single-card
//! position, label = realized PnL%".
//!
//! Zero DB / zero network: caller supplies already-loaded window ticks,
//! token metadata, graduation events, compiled StrategyEngine and an
//! initialized `RichFa` (rosters loaded like backtest). Tokens are replayed
//! one-by-one in chain order through the real FA (same process_tick / RSI /
//! lifecycle tracker as the backtest runtime); factor tables at each
//! buy-debounce fire frame are built with the exact engine injectors so
//! features match signal `trendFactors`.
//!
//! Label semantics (pilot v54):
//! - A hypothetical buy (1 card) at each buy-debounce fire inside
//!   [slice_start_ms, slice_end_ms) — anchor price = state.current_price_bnb
//!   after the last processed tick (same as backtest buy fill),
//!   execution/entry price = factor `currentPrice` at the fire frame.
//! - Exit when the pack's sell legs fire on a subsequent tick (same
//!   StrategyEngine priority + sell-confirm debouncer + stall 1s scan +
//!   graduation event / tail + window-end force-sell as the backtest
//!   runtime). 1 card => every sell leg sells 100% of the hypothetical
//!   position (all-or-nothing round), so cooldown/maxExecutions never bind.
//! - pnl_pct = (exit currentPrice / entry currentPrice - 1) * 100 (backtest
//!   has zero fees/slippage; same price basis as execute_buy/sell).

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::path::Path;

use indexmap::IndexSet;
use serde_json::{json, Map, Value};

use richer_core::js::JsNum;
use richer_core::sell_confirm_debouncer::{DebounceMode, SellConfirmDebouncer, SellLegOpts};
use richer_core::sell_debounce::resolve_sell_leg_debounce;
use richer_core::tick_debouncer::TickDebouncer;
use richer_engine::factor_adapter::{
    inject_synthetic_into_jsval, inject_tradable_age_sec, inject_tradable_total_sec,
};
use richer_engine::r#abstract::lifecycle::{build_factor_values_for_time_series, factor_map_to_jsval};
use richer_fa::types::{FaTick, FactorMap, FactorValue, ProcessOptions, TokenInfo};
use richer_fa::util::round_fixed;
use richer_strategy::condition_evaluator::KnownKeys;
use richer_strategy::strategy::token_lifecycle::{TokenLifecycleConfig, TokenLifecycleTracker};
use richer_strategy::{
    ConditionEvaluator, FactorKeySet, FactorObject, FactorResults, JsValue, StrategyEngine,
};

use crate::config::BacktestConfig;
use crate::data_sources::TokenMetaMap;
use crate::engine_load::{tick_price_outlier_truthy, ReplayTick};
use crate::gzip::GzipWriter;
use crate::js_json::JsonValue as JsJsonValue;
use crate::logging::{LogLevel, Logger};
use crate::replay::RichFa;
use crate::tick_cache::sidecar::GradEvent;

pub const ML_DATASET_VERSION: &str = "ml-dataset-v1";

/// Entry-relative sell keys (positionFactors).
pub const ENTRY_KEYS: [&str; 5] = [
    "profitPercent",
    "drawdownFromHighestSinceLastBuy",
    "peakProfitPct",
    "secSinceEntrySmallSellBundle",
    "holdDuration",
];

/// 16 market/RSI keys referenced by the sell legs (+ order for the slim frame).
pub const MARKET_KEYS: [&str; 16] = [
    "idleSecSinceLastSubstantialTick",
    "tradesPerSecSinceLaunch",
    "sinceLaunchTrades",
    "tradesNetBuyRatioLongWin",
    "holdersExSybil",
    "graduationProgress",
    "fallLegDepthPct",
    "tokenAgeSec",
    "famousLifetimeBuyBnb",
    "tradedBlkChg10Pct",
    "curBlockSellSharePct",
    "blockVolShrinkPct",
    "priceVsPrevBlockClosePct",
    "rsiLife",
    "rsiLifePrev",
    "recentFamousSellBnb",
];

const IDX_IDLE: usize = 0;
const IDX_TRADES_PER_SEC: usize = 1;
const IDX_TOTAL_TRADES: usize = 2;
const IDX_TOKEN_AGE: usize = 7;

pub struct MlDatasetOptions {
    /// Record frames with fire_ts in [slice_start_ms, slice_end_ms).
    pub slice_start_ms: f64,
    pub slice_end_ms: f64,
    pub max_tokens: Option<usize>,
    pub only_token_prefix: Option<String>,
    /// 实验级税率过滤（`config.taxFilter`）：启用时训练数据收集阶段直接跳过
    /// taxRoundTripBps 缺失/非数值/> 阈值 的代币（与训练脚本排除规则一致）。
    pub tax_filter: Option<richer_core::tax_filter::TaxFilterConfig>,
    /// token(lowercase) → taxRoundTripBps（仅 read_status=ok 的档案行）。
    pub token_tax_round_trip_bps: Option<HashMap<String, f64>>,
    /// 执行价模型（`config.executionModel`）：标签入场/出场按 next-block 价 + 冲击 bps。
    pub execution_model: Option<richer_core::execution_model::ExecutionModelConfig>,
}

#[derive(Debug, Default)]
pub struct MlDatasetSummary {
    pub tokens_seen: usize,
    pub tokens_skipped_tax_filter: usize,
    pub tokens_processed: usize,
    pub frames: usize,
    pub entries_opened: usize,
    pub exits_by_reason: BTreeMap<String, u64>,
    pub feature_keys: usize,
    pub no_price_frames: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum LegShape {
    MarketOnly,
    /// profitPercent >=/> threshold (candidate: buy_price <= cur/(1+thr/100))
    ProfitMin(f64),
    /// profitPercent <= threshold (candidate: buy_price >= cur/(1+thr/100))
    ProfitMax(f64),
    /// peakProfitPct >= threshold (candidate: peak_ready)
    PeakMin(f64),
    /// secSinceEntrySmallSellBundle <= max_sec AND drawdown <= dd_max_pct
    Esb { max_sec: f64, dd_max_pct: f64 },
    /// Condition references entry-relative holdDuration (threshold parsed from
    /// `holdDuration >=/> N`): gate on market keys once per tick, then only
    /// consider open entries whose hold duration reaches the threshold.
    HoldDurationGate(f64),
}

#[derive(Debug, Clone)]
struct LegInfo {
    id: String,
    name: String,
    condition_text: String,
    shape: LegShape,
    immediate: bool,
    debounce_ms: Option<f64>,
    min_ticks: Option<f64>,
    max_wait_ms: Option<f64>,
}

struct SellPack {
    legs: Vec<LegInfo>,
    by_id: HashMap<String, usize>,
    market_known: FactorKeySet,
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Extract identifier tokens referenced by a condition string, skipping
/// string literals and keywords. Used to fail loud on unexpected keys.
fn condition_identifiers(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut in_str: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_str {
            if b == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_str = Some(b);
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_char(bytes[i]) {
                i += 1;
            }
            let s = &text[start..i];
            match s {
                "AND" | "OR" | "IS" | "NULL" | "NOT" | "true" | "false" => {}
                _ => out.push(s.to_string()),
            }
            continue;
        }
        i += 1;
    }
    out
}

/// Parse the numeric literal right after `key <op> ` starting from byte index.
fn parse_after_key(text: &str, key: &str, ops: &[&str]) -> Option<(String, f64)> {
    let mut search_from = 0usize;
    while let Some(pos) = text[search_from..].find(key) {
        let abs = search_from + pos;
        // ensure token boundary
        let before_ok = abs == 0 || !is_ident_char(text.as_bytes()[abs - 1]);
        let end = abs + key.len();
        let after_ok = end >= text.len() || !is_ident_char(text.as_bytes()[end]);
        search_from = end;
        if !before_ok || !after_ok {
            continue;
        }
        let rest = &text[end..];
        let trimmed = rest.trim_start();
        for op in ops {
            if let Some(r) = trimmed.strip_prefix(op) {
                let r = r.trim_start();
                // parse number
                let mut j = 0usize;
                let rb = r.as_bytes();
                if j < rb.len() && (rb[j] == b'-' || rb[j] == b'+') {
                    j += 1;
                }
                let mut saw_digit = false;
                while j < rb.len() && (rb[j].is_ascii_digit()) {
                    j += 1;
                    saw_digit = true;
                }
                if j < rb.len() && rb[j] == b'.' {
                    j += 1;
                    while j < rb.len() && rb[j].is_ascii_digit() {
                        j += 1;
                        saw_digit = true;
                    }
                }
                if saw_digit {
                    if let Ok(v) = r[..j].parse::<f64>() {
                        return Some(((*op).to_string(), v));
                    }
                }
            }
        }
    }
    None
}

impl SellPack {
    fn from_engine(engine: &StrategyEngine) -> Result<SellPack, String> {
        let mut market_known = FactorKeySet::from_strings(MARKET_KEYS.iter().map(|s| s.to_string()));
        let _ = &mut market_known;
        let mut legs = Vec::new();
        let mut by_id = HashMap::new();
        for strategy in engine.strategies() {
            if !strategy.is_sell() || !strategy.is_enabled() {
                continue;
            }
            let id = strategy.id.js_to_string();
            let name = strategy.name.js_to_string();
            let cond = strategy.condition_text.clone();
            // All identifiers must be in the supported 19-key sell universe.
            for ident in condition_identifiers(&cond) {
                if !MARKET_KEYS.contains(&ident.as_str()) && !ENTRY_KEYS.contains(&ident.as_str()) {
                    return Err(format!(
                        "ml-dataset: 卖腿 {} 条件引用未支持因子键 {}（仅支持 19 个卖侧键）",
                        id, ident
                    ));
                }
            }
            let has_hold = condition_identifiers(&cond)
                .iter()
                .any(|ident| ident == "holdDuration");
            let has_profit = cond.contains("profitPercent");
            let has_peak = cond.contains("peakProfitPct");
            let has_esb = cond.contains("secSinceEntrySmallSellBundle")
                || cond.contains("drawdownFromHighestSinceLastBuy");
            let has_entry_keys = has_profit || has_peak || has_esb;
            let shape = if has_hold {
                let (_, thr) = parse_after_key(&cond, "holdDuration", &[">=", ">"])
                    .ok_or_else(|| {
                        format!("ml-dataset: 卖腿 {} holdDuration 阈值解析失败", id)
                    })?;
                LegShape::HoldDurationGate(thr)
            } else if !has_entry_keys {
                LegShape::MarketOnly
            } else if has_peak {
                let (_, thr) = parse_after_key(&cond, "peakProfitPct", &[">=", ">"])
                    .ok_or_else(|| format!("ml-dataset: 卖腿 {} peakProfitPct 阈值解析失败", id))?;
                if cond.contains(" OR ") {
                    return Err(format!("ml-dataset: 卖腿 {} peak 条件含 OR 不支持", id));
                }
                LegShape::PeakMin(thr)
            } else if has_esb {
                let (_, max_sec) = parse_after_key(&cond, "secSinceEntrySmallSellBundle", &["<=", "<"])
                    .ok_or_else(|| format!("ml-dataset: 卖腿 {} esb 阈值解析失败", id))?;
                let (_, dd) = parse_after_key(&cond, "drawdownFromHighestSinceLastBuy", &["<=", "<"])
                    .ok_or_else(|| format!("ml-dataset: 卖腿 {} drawdown 阈值解析失败", id))?;
                if cond.contains(" OR ") {
                    return Err(format!("ml-dataset: 卖腿 {} esb 条件含 OR 不支持", id));
                }
                LegShape::Esb { max_sec, dd_max_pct: dd }
            } else {
                if cond.contains(" OR ") {
                    return Err(format!("ml-dataset: 卖腿 {} 利润条件含 OR 不支持", id));
                }
                // detect <= (profit max / stop) first, else >=/> (profit min)
                if let Some((_, thr)) = parse_after_key(&cond, "profitPercent", &["<=", "<"]) {
                    LegShape::ProfitMax(thr)
                } else if let Some((_, thr)) = parse_after_key(&cond, "profitPercent", &[">=", ">"]) {
                    LegShape::ProfitMin(thr)
                } else {
                    return Err(format!("ml-dataset: 卖腿 {} profitPercent 阈值解析失败", id));
                }
            };
            let leg_val = strategy.to_fixture_json();
            let sd = resolve_sell_leg_debounce(Some(&leg_val), None)
                .map_err(|e| format!("ml-dataset: 卖腿 {} 去抖配置解析失败: {}", id, e.message()))?;
            let (debounce_ms, min_ticks, max_wait_ms) = match &sd.params {
                Some(p) => (Some(p.debounce_ms), Some(p.min_ticks), Some(p.max_wait_ms)),
                None => (None, None, None),
            };
            let idx = legs.len();
            by_id.insert(id.clone(), idx);
            legs.push(LegInfo {
                id,
                name,
                condition_text: cond,
                shape,
                immediate: sd.immediate,
                debounce_ms,
                min_ticks,
                max_wait_ms,
            });
        }
        if legs.is_empty() {
            return Err("ml-dataset: 策略引擎无可用卖腿".to_string());
        }
        Ok(SellPack { legs, by_id, market_known })
    }
}

/// Max segment tree supporting point updates, range max, and rightmost index
/// < before_excl with value >= threshold.
struct MaxSeg {
    n: usize,
    tree: Vec<f64>,
}

impl MaxSeg {
    fn new(len: usize) -> Self {
        let mut n = 1usize;
        while n < len {
            n *= 2;
        }
        Self { n, tree: vec![f64::NEG_INFINITY; 2 * n] }
    }
    fn update(&mut self, pos: usize, val: f64) {
        let mut p = pos + self.n;
        self.tree[p] = val;
        p >>= 1;
        while p >= 1 {
            let l = self.tree[p * 2];
            let r = self.tree[p * 2 + 1];
            self.tree[p] = if l > r { l } else { r };
            if p == 1 {
                break;
            }
            p >>= 1;
        }
    }
    fn range_max(&self, l: usize, r: usize) -> f64 {
        if l > r {
            return f64::NEG_INFINITY;
        }
        let mut l = l + self.n;
        let mut r = r + self.n;
        let mut res = f64::NEG_INFINITY;
        loop {
            if l & 1 == 1 {
                if self.tree[l] > res {
                    res = self.tree[l];
                }
                l += 1;
            }
            if r & 1 == 0 {
                if self.tree[r] > res {
                    res = self.tree[r];
                }
                r -= 1;
            }
            if l > r {
                break;
            }
            l >>= 1;
            r >>= 1;
        }
        res
    }
    /// rightmost index in [0, before_excl) with value >= threshold.
    fn rightmost_ge(&self, before_excl: usize, threshold: f64) -> Option<usize> {
        if before_excl == 0 {
            return None;
        }
        // decompose [0, before_excl) into segment tree nodes from right to left.
        let mut l = self.n;
        let mut r = before_excl + self.n; // exclusive
        let mut nodes: Vec<(usize, usize, usize)> = Vec::new(); // (tree idx, seg l, seg r inclusive)
        while l < r {
            if l & 1 == 1 {
                nodes.push((l, 0, 0));
                l += 1;
            }
            if r & 1 == 1 {
                r -= 1;
                nodes.push((r, 0, 0));
            }
            l >>= 1;
            r >>= 1;
        }
        // nodes are left-to-right? We need rightmost; order not guaranteed;
        // simply scan all nodes choosing the one with max right boundary not
        // tracked, so instead recurse from root with bound.
        let _ = nodes;
        self.rightmost_rec(1, 0, self.n, before_excl, threshold)
    }
    fn rightmost_rec(
        &self,
        node: usize,
        seg_l: usize,
        seg_r: usize,
        before_excl: usize,
        threshold: f64,
    ) -> Option<usize> {
        if seg_l >= before_excl || self.tree[node] < threshold {
            return None;
        }
        if seg_r - seg_l == 1 {
            return Some(seg_l);
        }
        let mid = (seg_l + seg_r) / 2;
        if let Some(v) = self.rightmost_rec(node * 2 + 1, mid, seg_r, before_excl, threshold) {
            return Some(v);
        }
        self.rightmost_rec(node * 2, seg_l, mid, before_excl, threshold)
    }
}

fn f64_bits(x: f64) -> u64 {
    if !x.is_finite() || x <= 0.0 {
        0
    } else {
        x.to_bits()
    }
}

fn num_or_nan(map: &FactorMap, key: &str) -> f64 {
    match map.get(key) {
        Some(FactorValue::Number(n)) if n.is_finite() => *n,
        _ => f64::NAN,
    }
}

fn js_number_or_null(x: f64) -> JsValue {
    if x.is_finite() {
        JsValue::Number(x)
    } else {
        JsValue::Null
    }
}

fn tick_to_fa_tick(t: &ReplayTick) -> FaTick {
    FaTick {
        token_address: t.token_address.clone(),
        trade_type: Some(richer_core::jsnum::JsValue::Str(t.trade_type.clone())),
        trader_address: Some(t.trader_address.clone()),
        sender_address: t.sender_address.clone(),
        price_bnb: t.price_bnb,
        price_usd: t.price_usd,
        bnb_amount: t.bnb_amount,
        token_amount: t.token_amount,
        offers: None,
        funds_bnb: None,
        block_number: if t.block_number.is_finite() {
            Some(t.block_number as i64)
        } else {
            None
        },
        timestamp: Some(t.timestamp),
        tx_hash: Some(t.tx_hash.clone()),
        log_index: if t.log_index.is_finite() {
            Some(t.log_index as i64)
        } else {
            None
        },
        platform: Some(t.platform.clone()),
        quote_token: t.quote_token.clone(),
        price_outlier: Some(crate::engine_load::tick_price_outlier_truthy(&t.price_outlier)),
        price_accepted: None,
        vt: t.vt,
    }
}

#[derive(Clone)]
struct TickData {
    ts: f64,
    price_usd: f64,
    cur_bnb: f64,
    rel_bnb: f64,
    market: [f64; 16],
    subst_at: Option<f64>,
    water_at: Option<f64>,
    esb_latest: Option<f64>,
    pool_inflow_bnb: f64,
}

struct Entry {
    row_idx: usize,
    fire_ts: f64,
    anchor_idx: usize,
    /// 信号价 BNB（卖腿模拟的 profit 锚，保持与实盘 fire 价口径一致）
    buy_price_bnb: f64,
    /// 可成交入场价（标签 PnL 用；executionModel 启用时=next-block 价+冲击）
    entry_price_usd: f64,
    entry_price_bnb: f64,
    price_key: u64,
    deb: Option<SellConfirmDebouncer>,
    pending_slot: Option<usize>,
    closed: bool,
    peak_active: bool,
    peak_wait: bool,
}

struct FrameRow {
    token: String,
    platform: String,
    fire_ts_ms: f64,
    block_number: f64,
    token_type: Option<String>,
    tradable_age_sec: Option<f64>,
    tradable_total_sec: Option<f64>,
    out_of_tradable_sec: Option<f64>,
    entry_price_usd: f64,
    entry_price_bnb: f64,
    exit_ts_ms: f64,
    exit_price_usd: f64,
    exit_price_bnb: f64,
    exit_reason: String,
    hold_sec: f64,
    pnl_pct: f64,
    pnl_bnb_pct: f64,
    features: Vec<f32>,
}

fn latest_qualifying_esb_ts(state: &richer_fa::state::TokenState, now_ms: f64) -> Option<f64> {
    if !now_ms.is_finite() {
        return None;
    }
    let cset = match &state._entry_small_sell_bundle_candidate_blocks {
        Some(s) if !s.is_empty() => s,
        _ => return None,
    };
    let blocks = match &state._entry_small_sell_blocks {
        Some(b) => b,
        None => return None,
    };
    let lo = richer_fa::entry_small_sell::ENTRY_SMALL_SELL_MIN_WALLET_BNB;
    let hi = richer_fa::entry_small_sell::ENTRY_SMALL_SELL_MAX_WALLET_BNB + 1e-9;
    let min_wallets = richer_fa::entry_small_sell::ENTRY_SMALL_SELL_MIN_WALLETS;
    let max_prior_share = richer_core::fa_shared_constants::ENTRY_SMALL_SELL_BUNDLE.max_prior_buy_share;
    let mut latest_ts: Option<f64> = None;
    for bn in cset.iter() {
        let e = match blocks.get(bn) {
            Some(e) => e,
            None => continue,
        };
        if e.qual_count < min_wallets {
            continue;
        }
        if !e.ts.is_finite() || e.ts > now_ms {
            continue;
        }
        let mut q: i64 = 0;
        let mut no_prior: i64 = 0;
        for (w, v) in e.per_w.iter() {
            if *v < lo || *v > hi {
                continue;
            }
            q += 1;
            let fb = state
                ._wallet_first_buy_block
                .as_ref()
                .and_then(|m| m.get(w).copied());
            match fb {
                None => no_prior += 1,
                Some(f) if f > *bn => no_prior += 1,
                _ => {}
            }
        }
        if q < min_wallets {
            continue;
        }
        let prior_share = (q - no_prior) as f64 / q as f64;
        if prior_share > max_prior_share + 1e-9 {
            continue;
        }
        if latest_ts.map_or(true, |t| e.ts > t) {
            latest_ts = Some(e.ts);
        }
    }
    latest_ts
}

fn idle_at(td: &TickData, now: f64) -> f64 {
    match td.subst_at {
        Some(s) => ((now - s) / 1000.0).max(0.0),
        None => f64::NAN,
    }
}

fn token_age_at(created_at_ms: f64, now: f64) -> f64 {
    if created_at_ms != 0.0 && !created_at_ms.is_nan() {
        (now - created_at_ms) / 1000.0
    } else {
        0.0
    }
}

fn trades_per_sec_val(total_trades: f64, token_age_sec: f64) -> f64 {
    if token_age_sec > 0.0 && total_trades.is_finite() {
        round_fixed(total_trades / token_age_sec, 4)
    } else {
        f64::NAN
    }
}

fn map_remove_u64(map: &mut BTreeMap<u64, Vec<usize>>, key: u64, id: usize) {
    if let Some(v) = map.get_mut(&key) {
        if let Some(pos) = v.iter().position(|x| *x == id) {
            v.remove(pos);
        }
        if v.is_empty() {
            map.remove(&key);
        }
    }
}

fn map_remove_usize(map: &mut BTreeMap<usize, Vec<usize>>, key: usize, id: usize) {
    if let Some(v) = map.get_mut(&key) {
        if let Some(pos) = v.iter().position(|x| *x == id) {
            v.remove(pos);
        }
        if v.is_empty() {
            map.remove(&key);
        }
    }
}

struct TokenSim<'a> {
    token: String,
    ticks: &'a [ReplayTick],
    grad_events: Vec<GradEvent>,
    grad_idx: usize,
    cfg: &'a BacktestConfig,
    pack: &'a SellPack,
    engine: &'a StrategyEngine,
    evaluator: ConditionEvaluator,
    lifecycle_cfg: Option<&'a TokenLifecycleConfig>,
    lifecycle_needed_keys: &'a [String],
    tracker: Option<TokenLifecycleTracker>,
    schema: &'a [String],
    schema_idx: &'a HashMap<String, usize>,
    execution_model: Option<richer_core::execution_model::ExecutionModelConfig>,
    exec_points: Vec<richer_core::execution_model::ExecutionTickPoint>,
    slice_start_ms: f64,
    slice_end_ms: f64,
    global_first_ts: f64,
    global_last_ts: f64,
    created_at_ms_state: f64,
    fa_platform: String,
    quote_token_state: Option<String>,
    total_supply_state: f64,
    graduation_threshold_bnb: Option<f64>,
    fp_graduation_funds_bnb: f64,
    fp_graduation_anchor_bnb: f64,
    quote_first_event: &'a HashMap<Option<String>, (f64, f64)>,
    market_needed_keys: &'a IndexSet<String>,
    data: Vec<TickData>,
    p_tree: MaxSeg,
    rel_tree: MaxSeg,
    entries: Vec<Entry>,
    rows: Vec<FrameRow>,
    open_price_map: BTreeMap<u64, Vec<usize>>,
    open_anchor_map: BTreeMap<usize, Vec<usize>>,
    peak_wait_map: BTreeMap<u64, Vec<usize>>,
    peak_ready: Vec<usize>,
    pending_ids: Vec<usize>,
    open_ids: Vec<usize>,
    created_anchors: Vec<(f64, usize)>,
    buy_deb: TickDebouncer,
    exits_by_reason: BTreeMap<String, u64>,
    open_count: usize,
}

impl<'a> TokenSim<'a> {
    /// 可成交价：触发 tick 之后首个后续区块的有效 tick 价（`delayBlocks`），
    /// 再叠加买卖不利冲击 bps。无后续区块 tick 时回落信号价+冲击。
    fn exec_price_after(
        &self,
        trigger_idx: usize,
        is_buy: bool,
        raw_usd: f64,
        raw_bnb: f64,
    ) -> (f64, f64) {
        let trigger_block = self
            .ticks
            .get(trigger_idx)
            .map(|t| t.block_number)
            .filter(|v| v.is_finite() && *v > 0.0);
        richer_core::execution_model::resolve_execution_fill(
            Some(self.exec_points.as_slice()),
            trigger_block,
            self.execution_model,
            is_buy,
            raw_usd,
            raw_bnb,
        )
    }

    fn market_adjusted(&self, t: usize, now: f64) -> [f64; 16] {
        let td = &self.data[t];
        let mut m = td.market;
        let age = token_age_at(self.created_at_ms_state, now);
        m[IDX_IDLE] = idle_at(td, now);
        m[IDX_TOKEN_AGE] = age;
        m[IDX_TRADES_PER_SEC] = trades_per_sec_val(m[IDX_TOTAL_TRADES], age);
        let prog = self.graduation_progress_at(t, now);
        m[5] = prog.unwrap_or(f64::NAN);
        m
    }

    fn graduation_progress_at(&self, t: usize, now: f64) -> Option<f64> {
        let td = &self.data[t];
        let plat = self.fa_platform.as_str();
        if plat == "flap" || plat == "gang" {
            let threshold = if plat == "gang" {
                self.graduation_threshold_bnb.unwrap_or(15.0)
            } else {
                match self.quote_first_event.get(&self.quote_token_state) {
                    Some((ts0, funds)) if *ts0 <= now && *funds > 0.0 => *funds,
                    _ => self.fp_graduation_funds_bnb,
                }
            };
            if threshold > 0.0 {
                Some(td.pool_inflow_bnb / threshold)
            } else {
                None
            }
        } else if self.total_supply_state > 0.0 && td.rel_bnb > 0.0 {
            Some((td.rel_bnb * self.total_supply_state) / self.fp_graduation_anchor_bnb)
        } else {
            None
        }
    }

    fn market_fr(&self, m: &[f64; 16]) -> FactorResults {
        let pairs: Vec<(&'static str, JsValue)> = MARKET_KEYS
            .iter()
            .enumerate()
            .map(|(i, k)| (*k, js_number_or_null(m[i])))
            .collect();
        let entries: Vec<(std::borrow::Cow<'static, str>, JsValue)> = pairs
            .into_iter()
            .map(|(k, v)| (std::borrow::Cow::Borrowed(k), v))
            .collect();
        FactorResults::Object(FactorObject::from_cow_entries(entries))
    }

    fn slim_fr(&self, t: usize, now: f64, e: &Entry) -> FactorResults {
        let m = self.market_adjusted(t, now);
        let td = &self.data[t];
        let cur = td.cur_bnb;
        let buy = e.buy_price_bnb;
        let profit = if buy > 0.0 && cur > 0.0 {
            ((cur - buy) / buy) * 100.0
        } else {
            0.0
        };
        let highest = self.p_tree.range_max(e.anchor_idx, t);
        let dd = if highest > 0.0 && cur > 0.0 {
            Some(((cur - highest) / highest) * 100.0)
        } else {
            None
        };
        let maxrel = if e.anchor_idx + 1 <= t {
            self.rel_tree.range_max(e.anchor_idx + 1, t)
        } else {
            f64::NEG_INFINITY
        };
        let peak = if buy > 0.0 && maxrel > 0.0 {
            let p = (maxrel / buy - 1.0) * 100.0;
            if p > 0.0 { p } else { 0.0 }
        } else {
            0.0
        };
        let esb_sec = match td.esb_latest {
            Some(lt) if lt >= e.fire_ts && now.is_finite() => {
                // entry_anchor <= latest; latest <= now expected; clamp like JS max(0,...)
                let s = round_fixed(((now - lt) / 1000.0).max(0.0), 2);
                Some(s)
            }
            _ => None,
        };
        let mut entries: Vec<(std::borrow::Cow<'static, str>, JsValue)> =
            Vec::with_capacity(21);
        for (i, k) in MARKET_KEYS.iter().enumerate() {
            entries.push((std::borrow::Cow::Borrowed(*k), js_number_or_null(m[i])));
        }
        entries.push((std::borrow::Cow::Borrowed("profitPercent"), JsValue::Number(profit)));
        entries.push((
            std::borrow::Cow::Borrowed("drawdownFromHighestSinceLastBuy"),
            match dd {
                Some(v) => JsValue::Number(v),
                None => JsValue::Null,
            },
        ));
        entries.push((std::borrow::Cow::Borrowed("peakProfitPct"), JsValue::Number(peak)));
        entries.push((
            std::borrow::Cow::Borrowed("secSinceEntrySmallSellBundle"),
            match esb_sec {
                Some(v) => JsValue::Number(v),
                None => JsValue::Null,
            },
        ));
        let hold_duration = if now.is_finite() && e.fire_ts.is_finite() && e.fire_ts > 0.0 {
            ((now - e.fire_ts) / 1000.0).max(0.0)
        } else {
            f64::NAN
        };
        entries.push((
            std::borrow::Cow::Borrowed("holdDuration"),
            js_number_or_null(hold_duration),
        ));
        FactorResults::Object(FactorObject::from_cow_entries(entries))
    }

    fn eval_selected(&self, t: usize, now: f64, e: &Entry) -> Result<Option<usize>, String> {
        let fr = self.slim_fr(t, now, e);
        match self.engine.evaluate(&fr, now, None, Some("sell"), None) {
            Ok(Some(s)) => {
                let id = s.id.js_to_string();
                match self.pack.by_id.get(&id) {
                    Some(idx) => Ok(Some(*idx)),
                    None => Err(format!("ml-dataset: 评估返回未知卖腿 id {}", id)),
                }
            }
            Ok(None) => Ok(None),
            Err(e) => Err(format!("ml-dataset: 卖出策略评估失败: {}", e.message())),
        }
    }

    fn remove_pending(&mut self, id: usize) {
        let pos_opt = self.entries[id].pending_slot;
        self.entries[id].deb = None;
        self.entries[id].pending_slot = None;
        if let Some(pos) = pos_opt {
            if pos < self.pending_ids.len() && self.pending_ids[pos] == id {
                self.pending_ids.swap_remove(pos);
                if pos < self.pending_ids.len() {
                    let moved = self.pending_ids[pos];
                    self.entries[moved].pending_slot = Some(pos);
                }
            } else if let Some(p2) = self.pending_ids.iter().position(|x| *x == id) {
                self.pending_ids.swap_remove(p2);
                if p2 < self.pending_ids.len() {
                    let moved = self.pending_ids[p2];
                    self.entries[moved].pending_slot = Some(p2);
                }
            }
        }
    }

    fn add_pending(&mut self, id: usize, deb: SellConfirmDebouncer) {
        if self.entries[id].pending_slot.is_some() {
            self.entries[id].deb = Some(deb);
            return;
        }
        self.entries[id].deb = Some(deb);
        let slot = self.pending_ids.len();
        self.pending_ids.push(id);
        self.entries[id].pending_slot = Some(slot);
    }

    fn close_entry(
        &mut self,
        id: usize,
        exit_ts: f64,
        exit_price_usd: f64,
        exit_price_bnb: f64,
        reason: &str,
        trigger_idx: usize,
    ) {
        if self.entries[id].closed {
            return;
        }
        let (row_idx, anchor_idx, price_key, fire_ts, entry_usd, entry_bnb) = {
            let e = &self.entries[id];
            (
                e.row_idx,
                e.anchor_idx,
                e.price_key,
                e.fire_ts,
                e.entry_price_usd,
                e.entry_price_bnb,
            )
        };
        let (exec_exit_usd, exec_exit_bnb) =
            self.exec_price_after(trigger_idx, false, exit_price_usd, exit_price_bnb);
        self.remove_pending(id);
        if self.entries[id].peak_wait {
            map_remove_u64(&mut self.peak_wait_map, price_key, id);
            self.entries[id].peak_wait = false;
        }
        map_remove_u64(&mut self.open_price_map, price_key, id);
        map_remove_usize(&mut self.open_anchor_map, anchor_idx, id);
        self.entries[id].closed = true;
        if self.open_count > 0 {
            self.open_count -= 1;
        }
        *self.exits_by_reason.entry(reason.to_string()).or_insert(0) += 1;
        let pnl_pct = if entry_usd > 0.0 {
            (exec_exit_usd / entry_usd - 1.0) * 100.0
        } else {
            f64::NAN
        };
        let pnl_bnb_pct = if entry_bnb > 0.0 {
            (exec_exit_bnb / entry_bnb - 1.0) * 100.0
        } else {
            f64::NAN
        };
        let hold_sec = (exit_ts - fire_ts) / 1000.0;
        let row = &mut self.rows[row_idx];
        row.exit_ts_ms = exit_ts;
        row.exit_price_usd = exec_exit_usd;
        row.exit_price_bnb = exec_exit_bnb;
        row.exit_reason = reason.to_string();
        row.hold_sec = hold_sec;
        row.pnl_pct = pnl_pct;
        row.pnl_bnb_pct = pnl_bnb_pct;
    }

    fn close_all_open(
        &mut self,
        exit_ts: f64,
        price_usd: f64,
        price_bnb: f64,
        reason: &str,
        trigger_idx: usize,
    ) {
        let ids: Vec<usize> = self.open_ids.iter().copied().collect();
        for id in ids {
            if !self.entries[id].closed {
                self.close_entry(id, exit_ts, price_usd, price_bnb, reason, trigger_idx);
            }
        }
    }

    fn register_entry(
        &mut self,
        row_idx: usize,
        fire_ts: f64,
        anchor_idx: usize,
        entry_price_usd: f64,
        entry_price_bnb: f64,
        buy_price_bnb: f64,
        platform: &str,
    ) {
        let price_key = f64_bits(buy_price_bnb);
        let id = self.entries.len();
        let mut e = Entry {
            row_idx,
            fire_ts,
            anchor_idx,
            buy_price_bnb,
            entry_price_usd,
            entry_price_bnb,
            price_key,
            deb: None,
            pending_slot: None,
            closed: false,
            peak_active: false,
            peak_wait: true,
        };
        let wait_key = price_key;
        let _ = &mut e;
        self.entries.push(e);
        self.open_price_map.entry(price_key).or_default().push(id);
        self.open_anchor_map.entry(anchor_idx).or_default().push(id);
        self.peak_wait_map.entry(wait_key).or_default().push(id);
        self.open_ids.push(id);
        self.created_anchors.push((fire_ts, anchor_idx));
        self.open_count += 1;
        let _ = platform;
    }

    fn apply_selected(
        &mut self,
        id: usize,
        selected: Option<usize>,
        state_t: usize,
        now_ts: f64,
        tick_idx: Option<usize>,
        exit_price_usd: f64,
        exit_price_bnb: f64,
        is_scan: bool,
    ) -> Result<(), String> {
        if self.entries[id].closed {
            return Ok(());
        }
        match selected {
            None => {
                self.remove_pending(id);
            }
            Some(li) => {
                let leg = self.pack.legs[li].clone();
                if leg.immediate {
                    self.remove_pending(id);
                    self.close_entry(id, now_ts, exit_price_usd, exit_price_bnb, &leg.id, state_t);
                } else if is_scan {
                    // engine: touch_virtual(tick=None) -> no-op (pending, if any, unchanged)
                } else {
                    let ti = tick_idx.ok_or_else(|| "ml-dataset: confirm leg without tick".to_string())?;
                    let opts = SellLegOpts::from_f64s(
                        leg.debounce_ms,
                        leg.min_ticks,
                        leg.max_wait_ms,
                        None,
                    )
                    .with_strategy_id(Some(leg.id.as_str()));
                    let tick_val = self.ticks[ti].to_json();
                    if self.entries[id].deb.is_none() {
                        let deb = SellConfirmDebouncer::new(None, 0.0, 0.0, DebounceMode::Virtual);
                        self.add_pending(id, deb);
                    }
                    let events = {
                        let deb = self.entries[id].deb.as_mut().unwrap();
                        deb.touch_virtual(&self.token, Some(&tick_val), Some(&opts))
                            .map_err(|e| format!("ml-dataset: sell debounce touch: {}", e.message()))?
                    };
                    for ev in events {
                        let fire_ts = ev.fire_ts.to_number();
                        self.remove_pending(id);
                        let sel2 = self.eval_selected(state_t, fire_ts, &self.entries[id])?;
                        if let Some(l2) = sel2 {
                            let rid = self.pack.legs[l2].id.clone();
                            self.close_entry(id, fire_ts, exit_price_usd, exit_price_bnb, &rid, state_t);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn advance_pending_at(&mut self, now_ts: f64, state_t: usize) -> Result<(), String> {
        let ids = self.pending_ids.clone();
        let exit_usd = self.data[state_t].price_usd;
        let exit_bnb = self.data[state_t].cur_bnb;
        for id in ids {
            if self.entries[id].closed || self.entries[id].pending_slot.is_none() {
                continue;
            }
            let events = match self.entries[id].deb.as_mut() {
                Some(d) => d.advance(now_ts),
                None => continue,
            };
            if !events.is_empty() {
                let fire_ts = events[0].fire_ts.to_number();
                self.remove_pending(id);
                let sel = self.eval_selected(state_t, fire_ts, &self.entries[id])?;
                if let Some(l) = sel {
                    let rid = self.pack.legs[l].id.clone();
                    self.close_entry(id, fire_ts, exit_usd, exit_bnb, &rid, state_t);
                }
            }
        }
        Ok(())
    }

    fn has_peak_leg(&self) -> Option<f64> {
        let mut min_factor = f64::INFINITY;
        for leg in &self.pack.legs {
            if let LegShape::PeakMin(thr) = leg.shape {
                let f = 1.0 + thr / 100.0;
                if f < min_factor {
                    min_factor = f;
                }
            }
        }
        if min_factor.is_finite() { Some(min_factor) } else { None }
    }

    fn pop_peak_wait(&mut self, rel_price: f64) -> usize {
        let Some(factor) = self.has_peak_leg() else { return 0 };
        if !(rel_price > 0.0 && factor > 0.0) {
            return 0;
        }
        let threshold_buy = rel_price / factor;
        let key = f64_bits(threshold_buy);
        let keys: Vec<u64> = self.peak_wait_map.range(..=key).map(|(k, _)| *k).collect();
        let mut n = 0usize;
        for k in keys {
            if let Some(v) = self.peak_wait_map.remove(&k) {
                for id in v {
                    if !self.entries[id].closed && !self.entries[id].peak_active {
                        self.entries[id].peak_wait = false;
                        self.entries[id].peak_active = true;
                        self.peak_ready.push(id);
                        n += 1;
                    }
                }
            }
        }
        n
    }

    fn process_tick_sell_eval(&mut self, t: usize) -> Result<(), String> {
        if self.open_count == 0 {
            return Ok(());
        }
        let ts = self.data[t].ts;
        let cur = self.data[t].cur_bnb;
        // peakProfitPct running max advances on every build_factor_map at tick t
        let rel = self.data[t].rel_bnb;
        self.pop_peak_wait(rel);
        let m = self.market_adjusted(t, ts);
        let market_fr = self.market_fr(&m);
        let mut cand: Vec<usize> = Vec::new();
        cand.extend(
            self.pending_ids
                .iter()
                .copied()
                .filter(|id| !self.entries[*id].closed),
        );
        let mut market_leg_trigger = false;
        let mut need_esb = false;
        for leg in &self.pack.legs {
            match leg.shape {
                LegShape::MarketOnly => {
                    let ok = matches!(
                        self.evaluator.evaluate_tri(
                            richer_strategy::ConditionInput::Str(&leg.condition_text),
                            &market_fr,
                            KnownKeys::All
                        ),
                        Ok(Some(true))
                    );
                    if ok {
                        market_leg_trigger = true;
                    }
                }
                LegShape::ProfitMin(thr) => {
                    let gate = !matches!(
                        self.evaluator.evaluate_tri(
                            richer_strategy::ConditionInput::Str(&leg.condition_text),
                            &market_fr,
                            KnownKeys::Set(&self.pack.market_known)
                        ),
                        Ok(Some(false))
                    );
                    if gate && cur > 0.0 && thr > -100.0 {
                        let thr_price = cur / (1.0 + thr / 100.0) * (1.0 + 1e-12);
                        let key = f64_bits(thr_price);
                        let ids: Vec<usize> = self
                            .open_price_map
                            .range(..=key)
                            .flat_map(|(_, v)| v.iter().copied())
                            .collect();
                        for id in ids {
                            if !self.entries[id].closed {
                                cand.push(id);
                            }
                        }
                    }
                }
                LegShape::ProfitMax(thr) => {
                    let gate = !matches!(
                        self.evaluator.evaluate_tri(
                            richer_strategy::ConditionInput::Str(&leg.condition_text),
                            &market_fr,
                            KnownKeys::Set(&self.pack.market_known)
                        ),
                        Ok(Some(false))
                    );
                    let denom = 1.0 + thr / 100.0;
                    if gate && cur > 0.0 && denom > 0.0 {
                        let thr_price = cur / denom * (1.0 - 1e-12);
                        let key = f64_bits(thr_price);
                        let ids: Vec<usize> = self
                            .open_price_map
                            .range(key..)
                            .flat_map(|(_, v)| v.iter().copied())
                            .collect();
                        for id in ids {
                            if !self.entries[id].closed {
                                cand.push(id);
                            }
                        }
                    }
                }
                LegShape::PeakMin(_) => {
                    let gate = !matches!(
                        self.evaluator.evaluate_tri(
                            richer_strategy::ConditionInput::Str(&leg.condition_text),
                            &market_fr,
                            KnownKeys::Set(&self.pack.market_known)
                        ),
                        Ok(Some(false))
                    );
                    if gate {
                        for id in self.peak_ready.iter().copied() {
                            if !self.entries[id].closed && self.entries[id].peak_active {
                                cand.push(id);
                            }
                        }
                    }
                }
                LegShape::Esb { .. } => {
                    need_esb = true;
                }
                LegShape::HoldDurationGate(thr) => {
                    let gate = !matches!(
                        self.evaluator.evaluate_tri(
                            richer_strategy::ConditionInput::Str(&leg.condition_text),
                            &market_fr,
                            KnownKeys::Set(&self.pack.market_known)
                        ),
                        Ok(Some(false))
                    );
                    if gate {
                        for id in self.open_ids.iter().copied() {
                            let e = &self.entries[id];
                            if !e.closed
                                && ts.is_finite()
                                && e.fire_ts.is_finite()
                                && (ts - e.fire_ts) / 1000.0 >= thr
                            {
                                cand.push(id);
                            }
                        }
                    }
                }
            }
        }
        if need_esb {
            let td = &self.data[t];
            if let (Some(lt), Some(dd_factor)) = (
                td.esb_latest,
                self.pack
                    .legs
                    .iter()
                    .filter_map(|l| match l.shape {
                        LegShape::Esb { dd_max_pct, .. } => Some(1.0 + dd_max_pct / 100.0),
                        _ => None,
                    })
                    .fold(None::<f64>, |acc, f| {
                        Some(match acc {
                            Some(a) => a.max(f),
                            None => f,
                        })
                    }),
            ) {
                let max_sec = self
                    .pack
                    .legs
                    .iter()
                    .filter_map(|l| match l.shape {
                        LegShape::Esb { max_sec, .. } => Some(max_sec),
                        _ => None,
                    })
                    .fold(f64::NEG_INFINITY, f64::max);
                let sec_all = round_fixed((ts - lt).max(0.0) / 1000.0, 2);
                if sec_all <= max_sec && cur > 0.0 && dd_factor > 0.0 {
                    let thr = cur / dd_factor;
                    if let Some(u) = self.p_tree.rightmost_ge(t, thr) {
                        let idx_ub = self.created_anchors.partition_point(|(ft, _)| *ft <= lt);
                        if idx_ub > 0 {
                            let a_fire_max = self.created_anchors[idx_ub - 1].1;
                            let bound = u.min(a_fire_max);
                            let ids: Vec<usize> = self
                                .open_anchor_map
                                .range(..=bound)
                                .flat_map(|(_, v)| v.iter().copied())
                                .collect();
                            for id in ids {
                                if !self.entries[id].closed
                                    && self.entries[id].anchor_idx <= bound
                                {
                                    cand.push(id);
                                }
                            }
                        }
                    }
                }
            }
        }
        if market_leg_trigger {
            for id in self.open_ids.iter().copied() {
                if !self.entries[id].closed {
                    cand.push(id);
                }
            }
        }
        cand.sort_unstable();
        cand.dedup();
        let price_usd = self.data[t].price_usd;
        let price_bnb = self.data[t].cur_bnb;
        for id in cand {
            if self.entries[id].closed {
                continue;
            }
            let selected = self.eval_selected(t, ts, &self.entries[id])?;
            self.apply_selected(id, selected, t, ts, Some(t), price_usd, price_bnb, false)?;
        }
        Ok(())
    }

    fn process_scan_event(
        &mut self,
        state_t: usize,
        grid_ts: f64,
        is_main_loop_advance: bool,
    ) -> Result<(), String> {
        if self.open_count == 0 {
            return Ok(());
        }
        if is_main_loop_advance {
            self.advance_pending_at(grid_ts, state_t)?;
        }
        let m = self.market_adjusted(state_t, grid_ts);
        let market_fr = self.market_fr(&m);
        let mut cand: Vec<usize> = Vec::new();
        cand.extend(
            self.pending_ids
                .iter()
                .copied()
                .filter(|id| !self.entries[*id].closed),
        );
        let mut market_leg_trigger = false;
        for leg in &self.pack.legs {
            match leg.shape {
                LegShape::MarketOnly => {
                    let ok = matches!(
                        self.evaluator.evaluate_tri(
                            richer_strategy::ConditionInput::Str(&leg.condition_text),
                            &market_fr,
                            KnownKeys::All
                        ),
                        Ok(Some(true))
                    );
                    if ok {
                        market_leg_trigger = true;
                    }
                }
                LegShape::PeakMin(_) => {
                    let gate = !matches!(
                        self.evaluator.evaluate_tri(
                            richer_strategy::ConditionInput::Str(&leg.condition_text),
                            &market_fr,
                            KnownKeys::Set(&self.pack.market_known)
                        ),
                        Ok(Some(false))
                    );
                    if gate {
                        for id in self.peak_ready.iter().copied() {
                            if !self.entries[id].closed && self.entries[id].peak_active {
                                cand.push(id);
                            }
                        }
                    }
                }
                LegShape::HoldDurationGate(thr) => {
                    let gate = !matches!(
                        self.evaluator.evaluate_tri(
                            richer_strategy::ConditionInput::Str(&leg.condition_text),
                            &market_fr,
                            KnownKeys::Set(&self.pack.market_known)
                        ),
                        Ok(Some(false))
                    );
                    if gate {
                        for id in self.open_ids.iter().copied() {
                            let e = &self.entries[id];
                            if !e.closed
                                && grid_ts.is_finite()
                                && e.fire_ts.is_finite()
                                && (grid_ts - e.fire_ts) / 1000.0 >= thr
                            {
                                cand.push(id);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if market_leg_trigger {
            for id in self.open_ids.iter().copied() {
                if !self.entries[id].closed {
                    cand.push(id);
                }
            }
        }
        cand.sort_unstable();
        cand.dedup();
        let price_usd = self.data[state_t].price_usd;
        let price_bnb = self.data[state_t].cur_bnb;
        for id in cand {
            if self.entries[id].closed || self.entries[id].fire_ts > grid_ts {
                continue;
            }
            let selected = self.eval_selected(state_t, grid_ts, &self.entries[id])?;
            self.apply_selected(id, selected, state_t, grid_ts, None, price_usd, price_bnb, true)?;
        }
        Ok(())
    }

    fn gap_scan_events(&self, state_t: usize, gap_start_ts: f64, gap_end_ts: f64) -> Vec<f64> {
        let horizon_limit = self.global_last_ts + 320000.0;
        let end = gap_end_ts.min(horizon_limit);
        if !(end > gap_start_ts) {
            return Vec::new();
        }
        let td = &self.data[state_t];
        let Some(water) = td.water_at else {
            return Vec::new();
        };
        let grid_base = self.global_first_ts;
        let first_ge = |x: f64| -> f64 {
            let k = if x <= grid_base {
                0.0
            } else {
                ((x - grid_base) / 1000.0).ceil()
            };
            grid_base + k * 1000.0
        };
        let x = gap_start_ts.max(water + 45000.0);
        let lower = x + 1e-6;
        let mut out: Vec<f64> = Vec::new();
        if let Some(subst) = td.subst_at {
            for thr in [subst + 55000.0, subst + 120000.0] {
                let target = if lower > thr { lower } else { thr };
                let g = first_ge(target);
                if g <= end && g > x && g >= thr - 1e-6 {
                    out.push(g);
                }
            }
        }
        if self.created_at_ms_state != 0.0
            && !self.created_at_ms_state.is_nan()
            && self.created_at_ms_state + 30000.0 > gap_start_ts
        {
            let thr = self.created_at_ms_state + 30000.0;
            let target = if lower > thr { lower } else { thr };
            let g = first_ge(target);
            if g <= end && g > x && g >= thr - 1e-6 {
                out.push(g);
            }
        }
        out.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        out.dedup();
        out
    }

    fn consume_graduation(
        &mut self,
        fa: &mut RichFa,
        up_to_ts: f64,
        strict_less: bool,
        price_usd: f64,
        price_bnb: f64,
        trigger_idx: usize,
    ) -> Result<(), String> {
        while self.grad_idx < self.grad_events.len() {
            let evt = self.grad_events[self.grad_idx].clone();
            let cond_ok = if strict_less {
                evt.ts_ms < up_to_ts
            } else {
                evt.ts_ms <= up_to_ts
            };
            if !cond_ok {
                break;
            }
            let funds = match &evt.funds_bnb {
                JsJsonValue::Number(n) => Some(*n),
                _ => None,
            };
            let quote = match &evt.quote_token {
                JsJsonValue::String(s) => Some(s.as_str()),
                _ => None,
            };
            fa.inner_mut()
                .note_graduation(Some(&self.token), funds, quote);
            let has_open = self.open_ids.iter().any(|id| !self.entries[*id].closed);
            if has_open {
                self.close_all_open(evt.ts_ms, price_usd, price_bnb, "graduationSell", trigger_idx);
            }
            self.grad_idx += 1;
        }
        Ok(())
    }

    fn observe_lifecycle(
        &mut self,
        fa: &mut RichFa,
        tick_ts: f64,
        block_number: i64,
    ) -> Result<(), String> {
        let (Some(cfg), Some(tracker)) = (self.lifecycle_cfg, self.tracker.as_mut()) else {
            return Ok(());
        };
        if tracker.tradable_types.is_none() {
            tracker.set_tradable_types(self.engine.buy_token_type_ids());
        }
        if block_number <= 0 {
            return Ok(());
        }
        if let Some(st) = tracker.get(&self.token) {
            if block_number <= st.last_block {
                return Ok(());
            }
        }
        let Some(fm) = fa.inner_mut().build_lifecycle_factor_map(
            &self.token,
            tick_ts,
            Some(&self.lifecycle_needed_keys[..]),
        ) else {
            return Ok(());
        };
        let fr = richer_engine::factor_adapter::adapter_for_frame(&fm);
        tracker.observe_ref_at(&self.token, cfg, block_number, tick_ts.round() as i64, &fr);
        Ok(())
    }

    fn record_frame_and_maybe_open(
        &mut self,
        fa: &mut RichFa,
        fire_ts: f64,
        anchor_idx: usize,
        meta_platform: &str,
    ) -> Result<(), String> {
        if fire_ts < self.slice_start_ms || fire_ts >= self.slice_end_ms {
            return Ok(());
        }
        let Some(mut factors) = fa.inner_mut().build_factor_map(&self.token, fire_ts) else {
            return Ok(());
        };
        if anchor_idx < self.data.len() {
            let gp = self.graduation_progress_at(anchor_idx, fire_ts);
            factors.fields.insert(
                "graduationProgress".into(),
                match gp {
                    Some(v) => FactorValue::Number(v),
                    None => FactorValue::Null,
                },
            );
        }
        let token_type = self
            .tracker
            .as_ref()
            .and_then(|tr| tr.get(&self.token).map(|st| st.token_type.clone()));
        let (tradable_total_sec, tradable_age_sec, out_sec) = match self.tracker.as_ref() {
            Some(tr) => (
                tr.tradable_total_ms(&self.token, fire_ts.round() as i64)
                    .map(|ms| ms as f64 / 1000.0),
                tr.tradable_age_ms(&self.token, fire_ts.round() as i64)
                    .map(|ms| ms as f64 / 1000.0),
                tr.out_of_tradable_ms(&self.token, fire_ts.round() as i64)
                    .map(|ms| ms as f64 / 1000.0),
            ),
            None => (None, None, None),
        };
        let price_usd = num_or_nan(&factors, "currentPrice");
        let price_bnb = num_or_nan(&factors, "currentPriceBnb");
        let (exec_entry_usd, exec_entry_bnb) =
            self.exec_price_after(anchor_idx, true, price_usd, price_bnb);
        let snapshot = fa.inner().rsi_factors(&self.token);
        let factors_val = inject_synthetic_into_jsval(
            &factor_map_to_jsval(&factors),
            token_type.as_deref(),
            snapshot.as_ref(),
        );
        let factors_val = inject_tradable_total_sec(&factors_val, tradable_total_sec);
        let factors_val = inject_tradable_age_sec(&factors_val, tradable_age_sec);
        let tf = build_factor_values_for_time_series(&factors_val);
        let mut features = vec![f32::NAN; self.schema.len()];
        if let Value::Object(map) = &tf {
            for (k, v) in map.iter() {
                match self.schema_idx.get(k) {
                    Some(idx) => {
                        let fv = match v {
                            Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
                            _ => f64::NAN,
                        };
                        features[*idx] = if fv.is_finite() { fv as f32 } else { f32::NAN };
                    }
                    None => {
                        if matches!(v, Value::Number(_)) {
                            return Err(format!(
                                "ml-dataset: 未知数值特征键 {}（token {}，请更新 schema probe）",
                                k, self.token
                            ));
                        }
                    }
                }
            }
        }
        let block_number = if anchor_idx < self.ticks.len() {
            self.ticks[anchor_idx].block_number
        } else {
            f64::NAN
        };
        let row_idx = self.rows.len();
        self.rows.push(FrameRow {
            token: self.token.clone(),
            platform: meta_platform.to_string(),
            fire_ts_ms: fire_ts,
            block_number,
            token_type,
            tradable_age_sec,
            tradable_total_sec,
            out_of_tradable_sec: out_sec,
            entry_price_usd: exec_entry_usd,
            entry_price_bnb: exec_entry_bnb,
            exit_ts_ms: f64::NAN,
            exit_price_usd: f64::NAN,
            exit_price_bnb: f64::NAN,
            exit_reason: String::new(),
            hold_sec: f64::NAN,
            pnl_pct: f64::NAN,
            pnl_bnb_pct: f64::NAN,
            features,
        });
        if price_usd > 0.0 && price_bnb > 0.0 {
            let use_exec_anchor = self
                .execution_model
                .map(|m| m.anchor_fill_price)
                .unwrap_or(false);
            self.register_entry(
                row_idx,
                fire_ts,
                anchor_idx,
                exec_entry_usd,
                exec_entry_bnb,
                if use_exec_anchor && exec_entry_bnb.is_finite() && exec_entry_bnb > 0.0 {
                    exec_entry_bnb
                } else {
                    price_bnb
                },
                meta_platform,
            );
        } else {
            self.rows[row_idx].exit_reason = "no_price".to_string();
            self.exits_by_reason
                .entry("no_price".to_string())
                .and_modify(|v| *v += 1)
                .or_insert(1);
        }
        Ok(())
    }

    fn run_token(&mut self, fa: &mut RichFa, meta_platform: &str) -> Result<(), String> {
        let tlen = self.ticks.len();
        let mut last_processed: Option<usize> = None;
        for i in 0..tlen {
            let (ts, vt, bnb_amount, block_number, block_ok, tick_val) = {
                let tick = &self.ticks[i];
                (
                    tick.timestamp,
                    tick.vt.unwrap_or(tick.timestamp),
                    tick.bnb_amount,
                    tick.block_number,
                    tick.block_number.is_finite(),
                    tick.to_json(),
                )
            };
            if i >= 1 {
                let pu = self.data[i - 1].price_usd;
                let pb = self.data[i - 1].cur_bnb;
                self.consume_graduation(fa, ts, true, pu, pb, i - 1)?;
            }
            // step ③ buy debounce advance (pre-tick state)
            let fires = self.buy_deb.advance(vt);
            for ev in fires {
                if i >= 1 {
                    let fire_ts = ev.fire_ts.to_number();
                    self.record_frame_and_maybe_open(fa, fire_ts, i - 1, meta_platform)?;
                }
            }
            // step ③ sell confirm advance (pre-tick state)
            if i >= 1 {
                self.advance_pending_at(ts, i - 1)?;
            }
            // step ⑧ process tick (dust ticks still drive sell timeline,
            // but are not fed to FA / lifecycle observe — same as replay loop)
            let dust = self.cfg.dust_tick_gate && bnb_amount < self.cfg.min_tick_bnb;
            if !dust {
                let fa_tick = tick_to_fa_tick(&self.ticks[i]);
                fa.inner_mut()
                    .process_tick(
                        &fa_tick,
                        ProcessOptions {
                            emit_factors: false,
                            defer_wallet: false,
                        },
                    )
                    .map_err(|e| format!("ml-dataset process_tick: {:?}", e))?;
                if block_ok {
                    self.observe_lifecycle(fa, ts, block_number as i64)?;
                }
            }
            // subset factor map at now=ts: only the 13 market/price keys needed
            // by sell-leg evaluation (full 515-key build is done per frame only)
            let Some(factors) = fa.inner_mut().build_factor_map_with_needed(
                &self.token,
                ts,
                Some(self.market_needed_keys),
            ) else {
                return Err(format!(
                    "ml-dataset: build_factor_map None | token={} tick_idx={}",
                    self.token, i
                ));
            };
            let snap = {
                let st = fa
                    .inner()
                    .get_token_state(&self.token)
                    .ok_or_else(|| format!("ml-dataset: token state missing {}", self.token))?;
                st.rsi.snapshot()
            };
            let (
                p,
                rel,
                subst,
                last_tick,
                esb_latest,
                created_state,
                pool_inflow,
                state_platform,
                state_quote,
                state_supply,
                state_grad_thr,
            ) = {
                let st = fa
                    .inner()
                    .get_token_state(&self.token)
                    .ok_or_else(|| format!("ml-dataset: token state missing {}", self.token))?;
                (
                    st.current_price_bnb,
                    st._rel_price_bnb,
                    st.last_substantial_tick_at,
                    st.last_tick_at,
                    latest_qualifying_esb_ts(st, ts),
                    st.created_at_ms,
                    st.pool_inflow_bnb,
                    st.platform.clone(),
                    st.quote_token.clone(),
                    st.total_supply,
                    st.graduation_threshold_bnb,
                )
            };
            if let Some(pl) = state_platform {
                if !pl.is_empty() {
                    self.fa_platform = pl;
                }
            }
            if state_quote.is_some() {
                self.quote_token_state = state_quote;
            }
            if state_supply > 0.0 {
                self.total_supply_state = state_supply;
            }
            if state_grad_thr.is_some() {
                self.graduation_threshold_bnb = state_grad_thr;
            }
            if self.created_at_ms_state == 0.0 && created_state != 0.0 && !created_state.is_nan() {
                self.created_at_ms_state = created_state;
            }
            let mut m = [f64::NAN; 16];
            m[0] = num_or_nan(&factors, "idleSecSinceLastSubstantialTick");
            m[1] = num_or_nan(&factors, "tradesPerSecSinceLaunch");
            m[2] = num_or_nan(&factors, "sinceLaunchTrades");
            m[3] = num_or_nan(&factors, "tradesNetBuyRatioLongWin");
            m[4] = num_or_nan(&factors, "holdersExSybil");
            m[5] = num_or_nan(&factors, "graduationProgress");
            m[6] = num_or_nan(&factors, "fallLegDepthPct");
            m[7] = num_or_nan(&factors, "tokenAgeSec");
            m[8] = num_or_nan(&factors, "famousLifetimeBuyBnb");
            m[9] = num_or_nan(&factors, "tradedBlkChg10Pct");
            m[10] = num_or_nan(&factors, "curBlockSellSharePct");
            m[11] = snap.block_vol_shrink_pct.unwrap_or(f64::NAN);
            m[12] = snap.price_vs_prev_block_close_pct.unwrap_or(f64::NAN);
            m[13] = snap.rsi_life.unwrap_or(f64::NAN);
            m[14] = snap.rsi_life_prev.unwrap_or(f64::NAN);
            m[15] = num_or_nan(&factors, "recentFamousSellBnb");
            let price_usd = num_or_nan(&factors, "currentPrice");
            self.data[i] = TickData {
                ts,
                price_usd,
                cur_bnb: p,
                rel_bnb: rel,
                market: m,
                subst_at: subst,
                water_at: subst.or(last_tick),
                esb_latest,
                pool_inflow_bnb: pool_inflow,
            };
            // corrected graduationProgress (global learned quote threshold timeline)
            self.data[i].market[5] = self
                .graduation_progress_at(i, ts)
                .unwrap_or(f64::NAN);
            self.p_tree.update(i, p);
            self.rel_tree.update(i, rel);
            // sell evaluation at tick i (post process_tick)
            self.process_tick_sell_eval(i)?;
            // graduation consume at end of tick (<= ts)
            self.consume_graduation(fa, ts, false, price_usd, p, i)?;
            // buy debouncer touch at vt (after process_tick, as in replay loop)
            self.buy_deb
                .touch_virtual(&self.token, Some(&tick_val), Some(&JsNum::Number(vt)))
                .map_err(|e| format!("ml-dataset buy debounce touch: {}", e.message()))?;
            // If the next tick of this token arrives at/after the debounce due
            // time, the pending fire is dispatched before processing that tick
            // (engine advances all token debouncers on every global tick); fire
            // it now with anchor = i so the entry exists for the inter-tick gap.
            if i + 1 < tlen {
                let next_vt = self.ticks[i + 1].vt.unwrap_or(self.ticks[i + 1].timestamp);
                let early_fires = self.buy_deb.advance(next_vt);
                for ev in early_fires {
                    let fire_ts = ev.fire_ts.to_number();
                    self.record_frame_and_maybe_open(fa, fire_ts, i, meta_platform)?;
                }
            }
            // gap scan events for gap (ts, next_ts]
            if i + 1 < tlen {
                let next_ts = self.ticks[i + 1].timestamp;
                let evs = self.gap_scan_events(i, ts, next_ts);
                for g in evs {
                    self.process_scan_event(i, g, true)?;
                }
            }
            last_processed = Some(i);
            if ts >= self.slice_end_ms && self.open_count == 0 {
                break;
            }
        }
        let Some(last_i) = last_processed else {
            return Ok(());
        };
        if last_i + 1 < tlen && self.open_count == 0 {
            return Ok(());
        }
        // trailing buy-debounce fires (engine post-loop advance(+10min))
        let last_vt = self.ticks[last_i].vt.unwrap_or(self.ticks[last_i].timestamp);
        let tail_buy_fires = self.buy_deb.advance(last_vt + 600000.0);
        for ev in tail_buy_fires {
            let fire_ts = ev.fire_ts.to_number();
            self.record_frame_and_maybe_open(fa, fire_ts, last_i, meta_platform)?;
        }
        if self.open_count == 0 {
            return Ok(());
        }
        let last_ts = self.ticks[last_i].timestamp;
        let horizon_end = self.global_last_ts + 320000.0;
        let evs = self.gap_scan_events(last_i, last_ts, horizon_end);
        let price_usd_last = self.data[last_i].price_usd;
        let price_bnb_last = self.data[last_i].cur_bnb;
        for g in evs {
            if g <= self.global_last_ts {
                self.process_scan_event(last_i, g, true)?;
            }
        }
        // graduation events consumed during main loop remainder (<= last_global_ts)
        self.consume_graduation(
            fa,
            self.global_last_ts,
            false,
            price_usd_last,
            price_bnb_last,
            last_i,
        )?;
        // post-loop stall horizon scans beyond last_global_ts (no sell advance interleave)
        let evs2 = self.gap_scan_events(last_i, last_ts, horizon_end);
        for g in evs2 {
            if g > self.global_last_ts {
                self.process_scan_event(last_i, g, false)?;
            }
        }
        if self.open_count == 0 {
            return Ok(());
        }
        // sell confirm tail advance: last_tick_ts + max_sell_debounce_ms + 1
        let mut max_deb = 0.0f64;
        for leg in &self.pack.legs {
            if let Some(v) = leg.max_wait_ms {
                if v.is_finite() && v > max_deb {
                    max_deb = v;
                }
            }
            if let Some(v) = leg.debounce_ms {
                if v.is_finite() && v > max_deb {
                    max_deb = v;
                }
            }
        }
        let tail_ts = self.global_last_ts + max_deb + 1.0;
        self.advance_pending_at(tail_ts, last_i)?;
        // graduation tail: all remaining events (INFINITY)
        self.consume_graduation(
            fa,
            f64::INFINITY,
            false,
            price_usd_last,
            price_bnb_last,
            last_i,
        )?;
        // force sell remaining at last_tick_ts (global)
        if self.open_count > 0 {
            self.close_all_open(
                self.global_last_ts,
                price_usd_last,
                price_bnb_last,
                "force_sell",
                last_i,
            );
        }
        Ok(())
    }
}

fn build_feature_schema(
    cfg: &BacktestConfig,
    lifecycle_cfg: Option<&TokenLifecycleConfig>,
) -> Result<Vec<String>, String> {
    let mut probe = RichFa::from_backtest(cfg, &cfg.ws_config);
    let token = "__ml_dataset_probe__";
    let info = TokenInfo {
        created_at_ms: Some(1000.0),
        total_supply: Some(1_000_000_000.0),
        name: Some("probe".to_string()),
        symbol: Some("PRB".to_string()),
        creator_address: Some("0x0000000000000000000000000000000000000001".to_string()),
        create_tx_hash: Some("0xprobe".to_string()),
        platform: Some("fourmeme".to_string()),
        launch_price_bnb: Some(1e-9),
        graduation_threshold_bnb: None,
    };
    probe.inner_mut().register_token(token, &info, 1000.0);
    let tick = FaTick {
        token_address: token.to_string(),
        trade_type: Some(richer_core::jsnum::JsValue::Str("buy".to_string())),
        trader_address: Some("0x0000000000000000000000000000000000000002".to_string()),
        sender_address: None,
        price_bnb: 1e-6,
        price_usd: Some(1.0),
        bnb_amount: 0.01,
        token_amount: 10_000.0,
        offers: None,
        funds_bnb: None,
        block_number: Some(1),
        timestamp: Some(1000.0),
        tx_hash: Some("0xprobe_tx".to_string()),
        log_index: Some(0),
        platform: Some("fourmeme".to_string()),
        quote_token: None,
        price_outlier: Some(false),
        price_accepted: None,
        vt: Some(1000.0),
    };
    probe
        .inner_mut()
        .process_tick(
            &tick,
            ProcessOptions {
                emit_factors: false,
                defer_wallet: false,
            },
        )
        .map_err(|e| format!("ml-dataset schema probe process_tick: {:?}", e))?;
    let factors = probe
        .inner_mut()
        .build_factor_map(token, 1100.0)
        .ok_or_else(|| "ml-dataset schema probe build_factor_map None".to_string())?;
    let snap = probe.inner().rsi_factors(token);
    let tt = if lifecycle_cfg.is_some() { Some("other") } else { None };
    let fv = inject_synthetic_into_jsval(&factor_map_to_jsval(&factors), tt, snap.as_ref());
    let fv = inject_tradable_total_sec(&fv, Some(0.0));
    let fv = inject_tradable_age_sec(&fv, Some(0.0));
    let tf = build_factor_values_for_time_series(&fv);
    let Value::Object(map) = tf else {
        return Err("ml-dataset schema probe: trendFactors 非对象".to_string());
    };
    let mut keys: Vec<String> = Vec::new();
    for (k, v) in map.iter() {
        if matches!(v, Value::String(_)) {
            continue;
        }
        keys.push(k.clone());
    }
    // Conditionally-emitted FA keys (e.g. holderTrend*) are not always present
    // on the single probe frame; get_factor_keys probes the full literal set.
    for k in probe.inner_mut().get_factor_keys(1100.0).into_iter() {
        if k == "tokenType" {
            continue;
        }
        keys.push(k);
    }
    keys.sort();
    keys.dedup();
    if keys.is_empty() {
        return Err("ml-dataset schema probe: 空特征键集".to_string());
    }
    Ok(keys)
}

fn register_token_from_meta(
    fa: &mut RichFa,
    token: &str,
    token_meta: &TokenMetaMap,
    first_tick: &ReplayTick,
) -> TokenInfo {
    let meta_ref = token_meta.get(token);
    let created_at_sec = meta_ref
        .and_then(|m| m.get("createdAtSec"))
        .map(|v| v.js_to_number())
        .filter(|n| *n != 0.0 && !n.is_nan())
        .unwrap_or_else(|| (first_tick.timestamp / 1000.0).floor());
    let meta_str = |key: &str| -> Option<String> {
        meta_ref
            .and_then(|m| m.get(key))
            .filter(|v| v.truthy())
            .map(|v| v.js_to_string())
    };
    let total_supply = meta_ref
        .and_then(|m| m.get("totalSupply"))
        .map(|v| v.js_to_number())
        .filter(|n| *n != 0.0 && !n.is_nan())
        .unwrap_or(0.0);
    let grad = meta_ref
        .and_then(|m| m.get("graduationThresholdBnb"))
        .and_then(|v| v.as_f64());
    let launch = meta_ref
        .and_then(|m| m.get("launchPriceBnb"))
        .and_then(|v| v.as_f64());
    let info = TokenInfo {
        created_at_ms: Some(created_at_sec * 1000.0),
        total_supply: Some(total_supply),
        name: None,
        symbol: Some(meta_str("symbol").unwrap_or_default()),
        creator_address: meta_str("creator"),
        create_tx_hash: meta_str("createTxHash"),
        platform: if first_tick.platform.is_empty() {
            None
        } else {
            Some(first_tick.platform.clone())
        },
        graduation_threshold_bnb: grad,
        launch_price_bnb: launch,
    };
    fa.inner_mut().register_token(token, &info, first_tick.timestamp);
    info
}

fn meta_platform_for(token: &str, first_tick: &ReplayTick, token_meta: &TokenMetaMap, cfg: &BacktestConfig) -> String {
    token_meta
        .get(token)
        .and_then(|m| m.get("platform"))
        .filter(|v| v.truthy())
        .map(|v| v.js_to_string())
        .or_else(|| {
            if first_tick.platform.is_empty() {
                None
            } else {
                Some(first_tick.platform.clone())
            }
        })
        .or_else(|| cfg.platforms.first().cloned())
        .unwrap_or_else(|| "fourmeme".to_string())
}

fn token_passes_tax_filter(opts: &MlDatasetOptions, token: &str) -> bool {
    match opts.tax_filter {
        None => true,
        Some(filter) => {
            let trip = opts
                .token_tax_round_trip_bps
                .as_ref()
                .and_then(|m| m.get(&token.to_lowercase()).copied());
            filter.allows(trip)
        }
    }
}

pub fn generate_ml_dataset(
    cfg: &BacktestConfig,
    engine: &StrategyEngine,
    fa: &mut RichFa,
    ticks: Vec<ReplayTick>,
    token_meta: &TokenMetaMap,
    graduation_events: &[GradEvent],
    lifecycle_cfg: Option<&TokenLifecycleConfig>,
    lifecycle_needed_keys: &[String],
    opts: &MlDatasetOptions,
    out_dir: &Path,
    logger: &dyn Logger,
) -> Result<MlDatasetSummary, String> {
    if !(opts.slice_end_ms > opts.slice_start_ms) {
        return Err("ml-dataset: slice_start_ms 必须早于 slice_end_ms".to_string());
    }
    let schema = build_feature_schema(cfg, lifecycle_cfg)?;
    let schema_idx: HashMap<String, usize> = schema
        .iter()
        .enumerate()
        .map(|(i, k)| (k.clone(), i))
        .collect();
    let pack = SellPack::from_engine(engine)?;
    let global_first_ts = ticks.first().map(|t| t.timestamp).unwrap_or(0.0);
    let global_last_ts = ticks.last().map(|t| t.timestamp).unwrap_or(0.0);
    // Global graduation threshold learning timeline (engine consumes events in
    // chronological order; first note_graduation per quote token wins).
    let mut quote_first_event: HashMap<Option<String>, (f64, f64)> = HashMap::new();
    for ev in graduation_events {
        let plat = token_meta
            .get(&ev.token)
            .and_then(|m| m.get("platform"))
            .filter(|v| v.truthy())
            .map(|v| v.js_to_string())
            .unwrap_or_default();
        if plat != "flap" {
            continue;
        }
        let funds = match &ev.funds_bnb {
            JsJsonValue::Number(n) if *n > 0.0 => *n,
            _ => continue,
        };
        let key: Option<String> = match &ev.quote_token {
            JsJsonValue::String(s) if !s.is_empty() => Some(s.to_lowercase()),
            _ => None,
        };
        let ent = quote_first_event.entry(key).or_insert((ev.ts_ms, funds));
        if ev.ts_ms < ent.0 {
            *ent = (ev.ts_ms, funds);
        }
    }
    let (fp_grad_funds, fp_grad_anchor) = {
        let fp = fa.inner().factor_params();
        (fp.graduation_funds_bnb, fp.graduation_anchor_bnb)
    };
    let market_needed_keys: IndexSet<String> = [
        "idleSecSinceLastSubstantialTick",
        "tradesPerSecSinceLaunch",
        "sinceLaunchTrades",
        "tradesNetBuyRatioLongWin",
        "holdersExSybil",
        "graduationProgress",
        "fallLegDepthPct",
        "tokenAgeSec",
        "famousLifetimeBuyBnb",
        "tradedBlkChg10Pct",
        "curBlockSellSharePct",
        "currentPrice",
        "currentPriceBnb",
        "recentFamousSellBnb",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    // Group graduation events by token.
    let mut grad_by_token: HashMap<String, Vec<GradEvent>> = HashMap::new();
    for ev in graduation_events {
        grad_by_token.entry(ev.token.clone()).or_default().push(ev.clone());
    }
    for v in grad_by_token.values_mut() {
        v.sort_by(|a, b| a.ts_ms.partial_cmp(&b.ts_ms).unwrap_or(std::cmp::Ordering::Equal));
    }

    // Group ticks by token preserving loader order.
    let mut order: Vec<String> = Vec::new();
    let mut buckets: HashMap<String, Vec<ReplayTick>> = HashMap::new();
    for t in ticks {
        let tok = t.token_address.clone();
        if !buckets.contains_key(&tok) {
            order.push(tok.clone());
        }
        buckets.entry(tok).or_default().push(t);
    }

    std::fs::create_dir_all(out_dir)
        .map_err(|e| format!("ml-dataset: create out_dir {}: {}", out_dir.display(), e))?;
    let feat_file = File::create(out_dir.join("features.f32.gz"))
        .map_err(|e| format!("ml-dataset: create features file: {}", e))?;
    let rows_file = File::create(out_dir.join("rows.jsonl.gz"))
        .map_err(|e| format!("ml-dataset: create rows file: {}", e))?;
    let mut feat_writer = GzipWriter::new(feat_file);
    let mut rows_writer = GzipWriter::new(rows_file);

    let mut summary = MlDatasetSummary::default();
    summary.feature_keys = schema.len();
    summary.tokens_seen = order.len();
    let empty_protect = IndexSet::new();

    for token in order {
        if let Some(max) = opts.max_tokens {
            if summary.tokens_processed >= max {
                break;
            }
        }
        if !token_passes_tax_filter(&opts, &token) {
            summary.tokens_skipped_tax_filter += 1;
            continue;
        }
        let tok_ticks = match buckets.remove(&token) {
            Some(v) => v,
            None => continue,
        };
        if let Some(pref) = opts.only_token_prefix.as_ref() {
            if !token.to_lowercase().starts_with(&pref.to_lowercase()) {
                continue;
            }
        }
        // Only tokens with ticks near/inside the slice can produce frames.
        let has_slice_ticks = tok_ticks.iter().any(|t| {
            t.timestamp >= opts.slice_start_ms - 5000.0
                && t.timestamp <= opts.slice_end_ms + 5000.0
        });
        if !has_slice_ticks {
            continue;
        }
        // reset FA state from previous token
        fa.inner_mut()
            .prune_stale_tokens(0.0, &empty_protect, 1e18);
        let first_tick = &tok_ticks[0];
        let _info = register_token_from_meta(fa, &token, token_meta, first_tick);
        let platform = meta_platform_for(&token, first_tick, token_meta, cfg);
        let created_at_ms_state = fa
            .inner()
            .get_token_state(&token)
            .map(|s| s.created_at_ms)
            .unwrap_or(0.0);
        let tlen = tok_ticks.len();
        let nan_td = TickData {
            ts: f64::NAN,
            price_usd: f64::NAN,
            cur_bnb: f64::NAN,
            rel_bnb: f64::NAN,
            market: [f64::NAN; 16],
            subst_at: None,
            water_at: None,
            esb_latest: None,
            pool_inflow_bnb: f64::NAN,
        };
        let tracker = if lifecycle_cfg.is_some() {
            Some(TokenLifecycleTracker::default())
        } else {
            None
        };
        let mut price_filter = richer_core::execution_model::ExecutionPriceFilter::new();
        let mut exec_points: Vec<richer_core::execution_model::ExecutionTickPoint> = Vec::new();
        for t in tok_ticks.iter() {
            if !(t.block_number.is_finite()
                && t.block_number > 0.0
                && t.price_bnb.is_finite()
                && t.price_bnb > 0.0)
            {
                continue;
            }
            if !price_filter.accept(t.price_bnb) {
                continue;
            }
            exec_points.push(richer_core::execution_model::ExecutionTickPoint {
                block: t.block_number,
                price_bnb: t.price_bnb,
                price_usd: t.price_usd.filter(|v| v.is_finite() && *v > 0.0),
            });
        }
        let grad_events = grad_by_token.remove(&token).unwrap_or_default();
        let mut sim = TokenSim {
            token: token.clone(),
            ticks: &tok_ticks,
            grad_events,
            grad_idx: 0,
            cfg,
            pack: &pack,
            engine,
            evaluator: ConditionEvaluator::new(),
            lifecycle_cfg,
            lifecycle_needed_keys,
            tracker,
            schema: &schema,
            schema_idx: &schema_idx,
            execution_model: opts.execution_model,
            exec_points,
            slice_start_ms: opts.slice_start_ms,
            slice_end_ms: opts.slice_end_ms,
            global_first_ts,
            global_last_ts,
            created_at_ms_state,
            fa_platform: platform.clone(),
            quote_token_state: None,
            total_supply_state: 0.0,
            graduation_threshold_bnb: None,
            fp_graduation_funds_bnb: fp_grad_funds,
            fp_graduation_anchor_bnb: fp_grad_anchor,
            quote_first_event: &quote_first_event,
            market_needed_keys: &market_needed_keys,
            data: vec![nan_td; tlen],
            p_tree: MaxSeg::new(tlen),
            rel_tree: MaxSeg::new(tlen),
            entries: Vec::new(),
            rows: Vec::new(),
            open_price_map: BTreeMap::new(),
            open_anchor_map: BTreeMap::new(),
            peak_wait_map: BTreeMap::new(),
            peak_ready: Vec::new(),
            pending_ids: Vec::new(),
            open_ids: Vec::new(),
            created_anchors: Vec::new(),
            buy_deb: TickDebouncer::new(
                Some(cfg.signal_debounce_ms),
                Some(cfg.signal_debounce_max_wait_ms),
                DebounceMode::Virtual,
            ),
            exits_by_reason: BTreeMap::new(),
            open_count: 0,
        };
        let tok_start = std::time::Instant::now();
        sim.run_token(fa, &platform)?;
        if sim.ticks.len() >= 2000 || opts.only_token_prefix.is_some() {
            logger.log(
                LogLevel::Info,
                cfg.experiment_id.as_deref(),
                "MlDataset",
                &format!(
                    "token done {} ticks={} rows={} entries={} elapsed_ms={} exits={:?}",
                    token,
                    sim.ticks.len(),
                    sim.rows.len(),
                    sim.entries.len(),
                    tok_start.elapsed().as_millis(),
                    sim.exits_by_reason
                ),
            );
        }
        // write rows (meta + features) for this token
        for row in &sim.rows {
            let mut feat_bytes = Vec::with_capacity(row.features.len() * 4);
            for f in &row.features {
                feat_bytes.extend_from_slice(&f.to_le_bytes());
            }
            feat_writer
                .write_bytes(&feat_bytes)
                .map_err(|e| format!("ml-dataset features write: {}", e.0))?;
            let mut m = Map::new();
            m.insert("token".into(), Value::String(row.token.clone()));
            m.insert("platform".into(), Value::String(row.platform.clone()));
            m.insert("fire_ts_ms".into(), json!(row.fire_ts_ms));
            m.insert("block_number".into(), json!(row.block_number));
            m.insert(
                "token_type".into(),
                row.token_type
                    .clone()
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            );
            m.insert("tradable_age_sec".into(), json!(row.tradable_age_sec));
            m.insert("tradable_total_sec".into(), json!(row.tradable_total_sec));
            m.insert("out_of_tradable_sec".into(), json!(row.out_of_tradable_sec));
            let opt_num = |x: f64| {
                if x.is_finite() {
                    json!(x)
                } else {
                    Value::Null
                }
            };
            m.insert("entry_price_usd".into(), opt_num(row.entry_price_usd));
            m.insert("entry_price_bnb".into(), opt_num(row.entry_price_bnb));
            m.insert("exit_ts_ms".into(), opt_num(row.exit_ts_ms));
            m.insert("exit_price_usd".into(), opt_num(row.exit_price_usd));
            m.insert("exit_price_bnb".into(), opt_num(row.exit_price_bnb));
            m.insert("exit_reason".into(), Value::String(row.exit_reason.clone()));
            m.insert("hold_sec".into(), opt_num(row.hold_sec));
            m.insert("pnl_pct".into(), opt_num(row.pnl_pct));
            m.insert("pnl_bnb_pct".into(), opt_num(row.pnl_bnb_pct));
            let line = Value::Object(m).to_string();
            rows_writer
                .write_bytes(line.as_bytes())
                .map_err(|e| format!("ml-dataset rows write: {}", e.0))?;
            rows_writer
                .write_bytes(b"\n")
                .map_err(|e| format!("ml-dataset rows write: {}", e.0))?;
        }
        summary.frames += sim.rows.len();
        summary.tokens_processed += 1;
        // merge exits counts
        for (k, v) in sim.exits_by_reason.iter() {
            *summary.exits_by_reason.entry(k.clone()).or_insert(0) += *v;
            if k == "no_price" {
                summary.no_price_frames += *v;
            }
        }
        summary.entries_opened += sim.entries.len();
        if summary.tokens_processed % 100 == 0 {
            logger.log(
                LogLevel::Info,
                cfg.experiment_id.as_deref(),
                "MlDataset",
                &format!(
                    "ml-dataset 进度: tokens={}/{} frames={} entries={}",
                    summary.tokens_processed,
                    summary.tokens_seen,
                    summary.frames,
                    summary.entries_opened
                ),
            );
        }
    }
    let (_f, feat_size) = feat_writer
        .finish()
        .map_err(|e| format!("ml-dataset features finish: {}", e.0))?;
    let (_r, rows_size) = rows_writer
        .finish()
        .map_err(|e| format!("ml-dataset rows finish: {}", e.0))?;
    let meta = json!({
        "version": ML_DATASET_VERSION,
        "experiment_id": cfg.experiment_id,
        "slice_start_ms": opts.slice_start_ms,
        "slice_end_ms": opts.slice_end_ms,
        "n_rows": summary.frames,
        "n_features": schema.len(),
        "feature_keys": schema,
        "sell_legs": pack.legs.iter().map(|l| json!({"id": l.id, "name": l.name, "immediate": l.immediate})).collect::<Vec<_>>(),
        "exits_by_reason": summary.exits_by_reason,
        "tokens_seen": summary.tokens_seen,
        "tokens_skipped_tax_filter": summary.tokens_skipped_tax_filter,
        "tokens_processed": summary.tokens_processed,
        "entries_opened": summary.entries_opened,
        "no_price_frames": summary.no_price_frames,
        "features_gzip_bytes": feat_size,
        "rows_gzip_bytes": rows_size,
        "label_spec": {
            "entry_cards": 1,
            "entry_price": if opts.execution_model.is_some() {
                "executable fill: first tick in a later block after fire tick (+ delayBlocks) with buy impact bps"
            } else {
                "factor currentPrice at buy-debounce fire"
            },
            "exit": "first triggered sell leg (pack order), confirm-window debounce, stall 1s scan, graduation event, window-end force sell",
            "exit_price": if opts.execution_model.is_some() {
                "executable fill: first tick in a later block after sell trigger tick (+ delayBlocks) with sell impact bps"
            } else {
                "currentPrice at sell trigger"
            },
            "pnl_pct": "(exit fill price / entry fill price - 1) * 100",
            "fees": "none (backtest accounting)",
            "execution_model": opts.execution_model.map(|m| json!({
                "delayBlocks": m.delay_blocks,
                "buyImpactBps": m.buy_impact_bps,
                "sellImpactBps": m.sell_impact_bps
            }))
        }
    });
    std::fs::write(
        out_dir.join("meta.json"),
        serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("ml-dataset meta write: {}", e))?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_thresholds_v54_legs() {
        let c = "profitPercent <= -30";
        assert_eq!(parse_after_key(c, "profitPercent", &["<=", "<"]), Some(("<=".to_string(), -30.0)));
        let c = "profitPercent > 100 AND fallLegDepthPct >= 5";
        assert_eq!(parse_after_key(c, "profitPercent", &[">=", ">"]), Some((">".to_string(), 100.0)));
        let c = "profitPercent >= 8 AND tradedBlkChg10Pct >= 6";
        assert_eq!(parse_after_key(c, "profitPercent", &[">=", ">"]), Some((">=".to_string(), 8.0)));
        let c = "peakProfitPct >= 180 AND tokenAgeSec >= 30 AND famousLifetimeBuyBnb < 0.47";
        assert_eq!(parse_after_key(c, "peakProfitPct", &[">=", ">"]), Some((">=".to_string(), 180.0)));
        let c = "secSinceEntrySmallSellBundle <= 30 AND drawdownFromHighestSinceLastBuy <= -20";
        assert_eq!(parse_after_key(c, "secSinceEntrySmallSellBundle", &["<=", "<"]), Some(("<=".to_string(), 30.0)));
        assert_eq!(parse_after_key(c, "drawdownFromHighestSinceLastBuy", &["<=", "<"]), Some(("<=".to_string(), -20.0)));
    }

    #[test]
    fn condition_identifiers_skip_keywords_and_strings() {
        let ids = condition_identifiers("tokenType == \"cold\" AND profitPercent >= 8 AND rsiLife IS NOT NULL");
        assert!(ids.contains(&"tokenType".to_string()));
        assert!(ids.contains(&"profitPercent".to_string()));
        assert!(ids.contains(&"rsiLife".to_string()));
        assert!(!ids.contains(&"AND".to_string()));
        assert!(!ids.contains(&"cold".to_string()));
        assert!(!ids.contains(&"NULL".to_string()));
    }

    #[test]
    fn sell_leg_hold_duration_and_famous_sell_keys_supported() {
        let c = "holdDuration >= 5 AND recentFamousSellBnb >= 0.3 AND rsiLife >= 65";
        let ids = condition_identifiers(c);
        for ident in &ids {
            assert!(
                MARKET_KEYS.contains(&ident.as_str()) || ENTRY_KEYS.contains(&ident.as_str()),
                "unsupported identifier {}",
                ident
            );
        }
        assert!(ENTRY_KEYS.contains(&"holdDuration"));
        assert!(MARKET_KEYS.contains(&"recentFamousSellBnb"));
    }

    #[test]
    fn max_seg_range_and_rightmost_match_brute() {
        let mut seg = MaxSeg::new(13);
        let vals: Vec<f64> = vec![3.0, 1.0, 4.0, 1.5, 9.0, 2.0, 6.0, 5.0, 3.5, 8.0, 7.0, 0.5, 2.5];
        for (i, v) in vals.iter().enumerate() {
            seg.update(i, *v);
        }
        for l in 0..vals.len() {
            let mut m = f64::NEG_INFINITY;
            for r in l..vals.len() {
                if vals[r] > m { m = vals[r]; }
                assert_eq!(seg.range_max(l, r), m, "range_max {}..{}", l, r);
            }
        }
        for t in 0..=vals.len() {
            for &thr in &[0.5f64, 1.0, 3.5, 5.0, 9.0, 10.0] {
                let brute = (0..t).rev().find(|&i| vals[i] >= thr);
                assert_eq!(seg.rightmost_ge(t, thr), brute, "rightmost t={} thr={}", t, thr);
            }
        }
    }

    #[test]
    fn f64_bits_ordering_for_positive_prices() {
        let mut v = vec![1e-9f64, 2e-9, 1e-6, 0.5, 1.0, 3.0];
        v.sort_by(|a, b| f64_bits(*a).cmp(&f64_bits(*b)));
        assert_eq!(v, vec![1e-9, 2e-9, 1e-6, 0.5, 1.0, 3.0]);
    }
}


#[cfg(test)]
mod tax_filter_dataset_tests {
    use super::*;
    use richer_core::tax_filter::TaxFilterConfig;

    fn opts(enabled: bool, trip: Option<f64>) -> MlDatasetOptions {
        let mut m = HashMap::new();
        if let Some(t) = trip {
            m.insert("0xabc".to_string(), t);
        }
        MlDatasetOptions {
            slice_start_ms: 0.0,
            slice_end_ms: 1.0,
            max_tokens: None,
            only_token_prefix: None,
            tax_filter: if enabled {
                Some(TaxFilterConfig { max_round_trip_bps: 600.0 })
            } else {
                None
            },
            token_tax_round_trip_bps: if enabled { Some(m) } else { None },
            execution_model: None,
        }
    }

    #[test]
    fn dataset_collection_tax_filter_is_fail_closed() {
        assert!(token_passes_tax_filter(&opts(true, Some(600.0)), "0xAbC"));
        assert!(!token_passes_tax_filter(&opts(true, Some(800.0)), "0xabc"));
        assert!(!token_passes_tax_filter(&opts(true, None), "0xabc"));
        assert!(token_passes_tax_filter(&opts(false, None), "0xabc"));
    }
}
