//! `richer-cli ml-dataset -e <experimentId> --out <dir> [--slice-start ISO]
//! [--slice-end ISO] [--max-tokens N]` — read-only research dataset generator.
//!
//! Loads the experiment config + strategy pack from DB (SELECT only; never
//! updates experiment status/config), reads frozen tick cache sidecars, runs
//! the same FA/roster/lifecycle setup as the backtest engine, and calls
//! `richer_backtest::ml_dataset::generate_ml_dataset`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use richer_backtest::config::parse_backtest_config;
use richer_backtest::data_sources::{
    apply_token_address_filter, load_token_metadata_from_window, GraduationTrace, WindowMetaConfig,
};
use richer_backtest::determinism::{Clock, IdGenerator, SystemIdGenerator, SystemSiteClock};
use richer_backtest::gate0::{check_gate0_config, json_value_to_js_val, Gate0Input};
use richer_backtest::init::{
    build_backtest_strategy_bundle, run_load_pipeline, LoadPipelineInput,
};
use richer_backtest::js_json::{self, JsonValue};
use richer_backtest::logging::{LogLevel, Logger};
use richer_backtest::ml_dataset::{
    generate_ml_dataset, MlDatasetOptions, ML_DATASET_VERSION,
};
use richer_backtest::prod::{
    init_fa_rosters_and_fresh_profile, FaRosterInit, PostgrestBacktestClient,
};
use richer_backtest::replay::RichFa;
use richer_backtest::runtime::{Sleeper, ThreadSleeper};
use richer_backtest::tick_cache::sidecar::WindowCreateTrace;
use richer_backtest::time_iso;
use richer_engine::traits::{RepoError, RepoResult, StrategyPackRepo};
use richer_strategy::strategy::token_lifecycle::compile_token_lifecycle_config;
use richer_strategy::strategy::value::JsVal;
use richer_strategy::FactorKeySets;
use serde_json::Value;

use crate::backtest::load_base_config_file;
use crate::backtest::PostgrestExperimentRepository;
use crate::logger::{FileLogger, StdLogOutput, SystemLogClock};

const USAGE: &str = "用法: richer-cli ml-dataset -e <实验id> --out <目录> [--slice-start <ISO>] [--slice-end <ISO>] [--max-tokens N] [--only-token <addr前缀>]";

#[derive(Debug, Clone)]
struct Args {
    experiment_id: String,
    out_dir: PathBuf,
    slice_start: Option<String>,
    slice_end: Option<String>,
    max_tokens: Option<usize>,
    only_token: Option<String>,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut experiment_id: Option<String> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut slice_start = None;
    let mut slice_end = None;
    let mut max_tokens = None;
    let mut only_token = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" | "help" => return Err(USAGE.to_string()),
            "-e" | "--experiment-id" => {
                let v = args.get(i + 1).ok_or_else(|| format!("缺少 -e 值\n{}", USAGE))?;
                experiment_id = Some(v.clone());
                i += 2;
            }
            "--out" => {
                let v = args.get(i + 1).ok_or_else(|| format!("缺少 --out 值\n{}", USAGE))?;
                out_dir = Some(PathBuf::from(v));
                i += 2;
            }
            "--slice-start" => {
                let v = args.get(i + 1).ok_or_else(|| format!("缺少 --slice-start 值\n{}", USAGE))?;
                slice_start = Some(v.clone());
                i += 2;
            }
            "--slice-end" => {
                let v = args.get(i + 1).ok_or_else(|| format!("缺少 --slice-end 值\n{}", USAGE))?;
                slice_end = Some(v.clone());
                i += 2;
            }
            "--max-tokens" => {
                let v = args.get(i + 1).ok_or_else(|| format!("缺少 --max-tokens 值\n{}", USAGE))?;
                max_tokens = Some(v.parse::<usize>().map_err(|e| format!("--max-tokens 非法: {}", e))?);
                i += 2;
            }
            "--only-token" => {
                let v = args.get(i + 1).ok_or_else(|| format!("缺少 --only-token 值\n{}", USAGE))?;
                only_token = Some(v.clone());
                i += 2;
            }
            other => return Err(format!("未知参数: {}\n{}", other, USAGE)),
        }
    }
    Ok(Args {
        experiment_id: experiment_id.ok_or_else(|| format!("缺少实验 id\n{}", USAGE))?,
        out_dir: out_dir.ok_or_else(|| format!("缺少 --out\n{}", USAGE))?,
        slice_start,
        slice_end,
        max_tokens,
        only_token,
    })
}

fn jsval_to_serde(v: &JsVal) -> Value {
    serde_json::from_str(&v.js_json_stringify()).unwrap_or(Value::Null)
}

struct RepoPackAdapter<'a> {
    repo: &'a PostgrestExperimentRepository,
}

impl StrategyPackRepo for RepoPackAdapter<'_> {
    fn find_by_id(&self, id: &str) -> RepoResult<Option<Value>> {
        use crate::backtest::ExperimentRepository;
        match self.repo.load_strategy_pack(id) {
            Ok(Some(row)) => {
                let mut m = serde_json::Map::new();
                m.insert("id".into(), jsval_to_serde(&row.id));
                m.insert("name".into(), jsval_to_serde(&row.name));
                m.insert("version".into(), jsval_to_serde(&row.version));
                m.insert("definition".into(), jsval_to_serde(&row.definition));
                Ok(Some(Value::Object(m)))
            }
            Ok(None) => Ok(None),
            Err(e) => Err(RepoError::Db(e)),
        }
    }
}

fn raw_signal_gate_real(cfg: &JsonValue) -> bool {
    matches!(
        cfg.get("backtest")
            .and_then(|b| b.get("signalGateReal")),
        Some(JsonValue::Bool(true))
    )
}

fn raw_fa_pre_filter(cfg: &JsonValue) -> bool {
    !matches!(
        cfg.get("backtest").and_then(|b| b.get("faPreFilter")),
        Some(JsonValue::Bool(false))
    )
}

fn parse_iso_ms(v: &str) -> Result<f64, String> {
    let js = JsonValue::String(v.to_string());
    let ms = time_iso::js_date_value_ms(Some(&js));
    if !ms.is_finite() {
        return Err(format!("非法时间: {}", v));
    }
    Ok(ms)
}

pub fn run_cli(args: &[String]) -> i32 {
    let parsed = match parse_args(args) {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("{}", msg);
            return if args.iter().any(|a| a == "-h" || a == "--help" || a == "help") {
                0
            } else {
                1
            };
        }
    };
    match run(&parsed) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("❌ ml-dataset 失败: {}", e);
            1
        }
    }
}

fn run(args: &Args) -> Result<(), String> {
    let started = Instant::now();
    let clock: Arc<dyn Clock> = Arc::new(SystemSiteClock);
    let ids: Arc<dyn IdGenerator> = Arc::new(SystemIdGenerator);
    let log_id = format!("ml-dataset-{}", &args.experiment_id[..args.experiment_id.len().min(8)]);
    let logger_owned = FileLogger::new_owned(
        "./logs",
        log_id.clone(),
        Arc::new(SystemLogClock),
        Arc::new(StdLogOutput),
    )
    .map_err(|e| format!("创建日志失败: {}", e))?;
    let logger: &dyn Logger = &logger_owned;
    let base_config = load_base_config_file("config/default.json")?;
    let env_frozen = std::env::var("BACKTEST_TICK_CACHE_FROZEN")
        .map(|v| v == "1")
        .unwrap_or(false);
    if !env_frozen {
        return Err("ml-dataset 需要 frozen tick cache：请设 BACKTEST_TICK_CACHE_FROZEN=1".to_string());
    }
    let env = richer_engine::r#abstract::live::adapters::prod::StdEnvConfig::from_process()
        .with_dotenv_file("config/.env");
    let store =
        richer_engine::r#abstract::live::adapters::prod::PostgrestStore::from_env_concurrent(&env)
            .map_err(|e| format!("DB 配置错误: {}", e))?;
    let repo = PostgrestExperimentRepository { store: store.clone() };
    use crate::backtest::ExperimentRepository;
    let record = repo
        .load_experiment(&args.experiment_id)?
        .ok_or_else(|| format!("实验不存在: {}", args.experiment_id))?;
    if record.trading_mode != "backtest" {
        return Err(format!(
            "实验 {} 不是 backtest 模式 (trading_mode={})",
            args.experiment_id, record.trading_mode
        ));
    }
    let cfg_js = json_value_to_js_val(&record.config);
    let config_only = Gate0Input::new(&cfg_js, None);
    check_gate0_config(&config_only).map_err(|e| e.message.clone())?;
    let pack_adapter = RepoPackAdapter { repo: &repo };
    let mut bundle = build_backtest_strategy_bundle(
        &cfg_js,
        &record.id,
        "",
        &pack_adapter,
        None,
        &[],
        raw_signal_gate_real(&record.config),
        raw_fa_pre_filter(&record.config),
        None,
    )
    .map_err(|e| format!("{}: {}", e.code(), e.message()))?;
    let mut cfg = parse_backtest_config(&record.config, base_config.as_ref(), env_frozen)
        .map_err(|e| e.0.clone())?;
    cfg.experiment_id = Some(record.id.clone());

    // lifecycle config
    let experiment_config_serde = richer_backtest::js_json::to_serde_value(&record.config);
    let lifecycle_raw = crate::token_lifecycle_config::resolve_runtime_token_lifecycle_from_file(
        &experiment_config_serde,
        Path::new("config/token-lifecycle/default.json"),
    )?;
    let (lifecycle_cfg, lifecycle_needed_keys) = if lifecycle_raw.is_null() {
        (None, Vec::new())
    } else {
        let known_keys: std::collections::HashSet<String> = FactorKeySets::baseline()
            .fa
            .iter()
            .filter_map(|v| match v {
                richer_strategy::js_value::JsValue::String(s) => Some(s.to_string()),
                _ => None,
            })
            .collect();
        match compile_token_lifecycle_config(&lifecycle_raw, Some(&known_keys))? {
            Some(lc) => {
                let mut keys: Vec<String> = lc
                    .classes
                    .iter()
                    .flat_map(|cl| cl.refs.iter().cloned())
                    .collect();
                keys.sort();
                keys.dedup();
                (Some(lc), keys)
            }
            None => (None, Vec::new()),
        }
    };

    // token metadata (frozen sidecar; zero DB)
    let cache_dir = PathBuf::from("data/tick-cache/backtest");
    let sleeper: Arc<dyn Sleeper> = Arc::new(ThreadSleeper);
    let mut db = PostgrestBacktestClient::new(store.clone());
    let mut meta_client = db.clone();
    let scope = cfg.tick_cache_scope_key.clone().unwrap_or_default();
    let start_ms = cfg.start_time_ms.unwrap_or(f64::NAN);
    let end_ms = cfg.end_time_ms.unwrap_or(f64::NAN);
    let meta_cfg = WindowMetaConfig {
        platforms: &cfg.platforms,
        scope_key: &scope,
        start_ms,
        end_ms,
        cache_dir: &cache_dir,
        can_use_sidecar: cfg.cache_enabled && cfg.tick_cache_scope_key.is_some(),
        frozen: cfg.frozen_tick_cache,
        experiment_id: Some(&record.id),
        clock: &*clock,
        logger,
        sleeper: &*sleeper,
        completion_order: None,
    };
    let mut trace = WindowCreateTrace::default();
    let mut token_meta = load_token_metadata_from_window(&mut meta_client, &meta_cfg, &mut trace)
        .map_err(|e| e.0)?;
    apply_token_address_filter(
        &mut token_meta,
        cfg.token_address_filter.as_deref(),
        logger,
        Some(&record.id),
    );
    let addresses: Vec<String> = token_meta.keys();
    let token_tax_round_trip_bps = if cfg.tax_filter.is_some() {
        let rows = db
            .load_token_tax_profiles(&addresses)
            .map_err(|e| format!("加载 token_tax_profiles 失败: {e}"))?;
        let mut map = std::collections::HashMap::new();
        for row in &rows {
            if let Some(addr) = row.get("token_address").and_then(|v| v.as_str()) {
                if let Some(snap) = richer_fa::snapshot_from_tax_row(row) {
                    if let Some(v) = snap.get("taxRoundTripBps").and_then(|x| x.as_f64()) {
                        if v.is_finite() {
                            map.insert(addr.to_lowercase(), v);
                        }
                    }
                }
            }
        }
        Some(map)
    } else {
        None
    };

    // FA + rosters + fresh profiles
    let mut fa = RichFa::from_backtest(&cfg, &cfg.ws_config);
    {
        let roster_init = FaRosterInit {
            roster_dir: Path::new("config/rosters"),
            store: &store,
            ws_config: &cfg.ws_config,
            logger,
            experiment_id: Some(&record.id),
            sleeper: &*sleeper,
        };
        init_fa_rosters_and_fresh_profile(&fa, &roster_init)?;
    }

    // ticks + graduation (frozen cache)
    let mut grad_client = db.clone();
    let mut grad_trace = GraduationTrace::default();
    let pipeline = {
        let mut input = LoadPipelineInput {
            config: &cfg,
            addresses: &addresses,
            token_meta_len: token_meta.len(),
            cache_dir: &cache_dir,
            experiment_id: Some(&record.id),
            logger,
            sleeper: &*sleeper,
            clock: &*clock,
            tick_client: &mut db,
            graduation_source: &mut grad_client,
            settle_script: None,
            graduation_trace: &mut grad_trace,
        };
        run_load_pipeline(&mut input).map_err(|e| e.0.clone())?
    };

    let slice_start_ms = match &args.slice_start {
        Some(s) => parse_iso_ms(s)?,
        None => start_ms,
    };
    let slice_end_ms = match &args.slice_end {
        Some(s) => parse_iso_ms(s)?,
        None => end_ms,
    };
    let opts = MlDatasetOptions {
        slice_start_ms,
        slice_end_ms,
        max_tokens: args.max_tokens,
        only_token_prefix: args.only_token.clone(),
        tax_filter: cfg.tax_filter,
        token_tax_round_trip_bps,
        execution_model: cfg.execution_model,
    };
    logger.log(
        LogLevel::Info,
        Some(&record.id),
        "MlDataset",
        &format!(
            "ml-dataset {} | exp={} | ticks={} tokens_meta={} | slice=[{}, {}) | out={}",
            ML_DATASET_VERSION,
            record.id,
            pipeline.ticks.len(),
            token_meta.len(),
            time_iso::to_iso_string(slice_start_ms).unwrap_or_default(),
            time_iso::to_iso_string(slice_end_ms).unwrap_or_default(),
            args.out_dir.display()
        ),
    );
    let summary = generate_ml_dataset(
        &cfg,
        &bundle.strategy_engine,
        &mut fa,
        pipeline.ticks,
        &token_meta,
        &pipeline.graduation_events,
        lifecycle_cfg.as_ref(),
        &lifecycle_needed_keys,
        &opts,
        &args.out_dir,
        logger,
    )?;
    let _ = &mut bundle;
    let out = serde_json::json!({
        "ok": true,
        "experimentId": record.id,
        "outDir": args.out_dir.display().to_string(),
        "frames": summary.frames,
        "tokensProcessed": summary.tokens_processed,
        "tokensSeen": summary.tokens_seen,
        "tokensSkippedTaxFilter": summary.tokens_skipped_tax_filter,
        "entriesOpened": summary.entries_opened,
        "featureKeys": summary.feature_keys,
        "exitsByReason": summary.exits_by_reason,
        "elapsedMs": started.elapsed().as_millis() as u64,
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    let _ = js_json::parse_json;
    Ok(())
}
