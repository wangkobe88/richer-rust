//! W6 real loopback smoke tests through `richer_web::server::Server`
//! (127.0.0.1 ephemeral port, FakeDb + MemoryFs injection, zero external
//! network): W6 pages (template bytes), 11 API routes, auth middleware.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use richer_core::time::FixedClock;
use richer_web::app::{WebApp, WebAppState};
use richer_web::config::WebEnv;
use richer_web::db::FakeDb;
use richer_web::fs::{MemoryFs, RealFs, WebFs, WebRoots};
use richer_web::logger::MemoryLogger;
use richer_web::server::Server;
use richer_web::time_fmt::WebClock;

const FIXED_MS: i64 = 1_798_156_800_000;
const TOKEN_A: &str = "0x00000000000000000000000000000000000000aa";
const TOKEN_B: &str = "0x00000000000000000000000000000000000000bb";
const W1: &str = "0x0000000000000000000000000000000000000001";
const EXP: &str = "exp-w6-1";
const T0: &str = "2026-12-24T23:00:00.000Z";
const T1: &str = "2026-12-24T23:00:01.000Z";
const T5: &str = "2026-12-24T23:00:05.000Z";

struct TestServer {
    addr: std::net::SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start(
        state: Value,
        errors: Value,
        env_pairs: &[(&str, &str)],
        fs: Arc<dyn WebFs>,
        roots: WebRoots,
    ) -> (Self, Arc<FakeDb>) {
        let mut pairs: Vec<(String, Option<String>)> = vec![
            ("SUPABASE_URL".to_string(), Some("http://127.0.0.1:9".to_string())),
            ("SUPABASE_SERVICE_KEY".to_string(), Some("svc-key".to_string())),
        ];
        for (k, v) in env_pairs {
            pairs.push(((*k).to_string(), Some((*v).to_string())));
        }
        let env = WebEnv::from_pairs(pairs);
        let clock: Arc<dyn WebClock> = Arc::new(FixedClock::from_i64(FIXED_MS));
        let db = Arc::new(FakeDb::from_fixture(Some(&state), Some(&errors)).expect("fake"));
        let logger = Arc::new(MemoryLogger::new());
        let st = WebAppState::new(clock, env, db.clone(), fs, logger, roots);
        let app = Arc::new(WebApp::new(st));
        let server = Server::bind("127.0.0.1", 0, app).expect("bind");
        let addr = server.local_addr();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = stop.clone();
        let handle = thread::spawn(move || {
            let _ = server.serve_until(stop_clone);
        });
        (
            Self {
                addr,
                stop,
                handle: Some(handle),
            },
            db,
        )
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct RawResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl RawResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("json body")
    }
}

fn http_request(
    addr: std::net::SocketAddr,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> RawResponse {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    let mut head = format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        head.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).expect("write head");
    if let Some(b) = body {
        stream.write_all(b.as_bytes()).expect("write body");
    }
    let mut all = Vec::new();
    stream.read_to_end(&mut all).expect("read");
    let sep = all.windows(4).position(|w| w == b"\r\n\r\n").expect("sep");
    let head_text = String::from_utf8_lossy(&all[..sep]).to_string();
    let mut lines = head_text.lines();
    let status: u16 = lines
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut hdrs = Vec::new();
    for line in lines {
        if let Some(idx) = line.find(':') {
            hdrs.push((
                line[..idx].trim().to_ascii_lowercase(),
                line[idx + 1..].trim().to_string(),
            ));
        }
    }
    RawResponse {
        status,
        headers: hdrs,
        body: all[sep + 4..].to_vec(),
    }
}

fn template_bytes(name: &str) -> Vec<u8> {
    let root = WebRoots::default_repo_root().repo_root;
    std::fs::read(root.join("src/web/templates").join(name)).expect("template")
}

fn sample_state() -> Value {
    let tick = |bt: &str, block: i64, log: i64, token: &str, trade: &str, price: &str, tx: &str| {
        json!({
            "block_time": bt, "block_number": block, "log_index": log,
            "token_address": token, "trade_type": trade, "bnb_amount": "1",
            "token_amount": "1000", "price_usd": price, "price_bnb": "0.0001",
            "trader_address": W1, "sender_address": W1,
            "tx_hash": tx, "platform": "fourmeme", "price_outlier": false,
            "experiment_id": EXP
        })
    };
    json!({
        "wss_price_ticks": [
            tick(T0, 1, 1, TOKEN_A, "buy", "0.001", "0xt1"),
            tick(T1, 2, 1, TOKEN_A, "sell", "0.002", "0xt2"),
            tick(T5, 3, 1, TOKEN_B, "buy", "0.003", "0xt3"),
        ],
        "experiment_tokens": [
            {"token_address": TOKEN_A, "token_symbol": "OLD", "creator_address": "0xc", "platform": "fourmeme", "blockchain": "bsc", "discovered_at": T0, "experiment_id": EXP},
            {"token_address": TOKEN_A, "token_symbol": "AAA", "creator_address": "0xc", "platform": "flap", "blockchain": "bsc", "discovered_at": T1, "experiment_id": EXP},
            {"token_address": TOKEN_B, "token_symbol": "BBB", "creator_address": "0xc", "platform": "fourmeme", "blockchain": "bsc", "discovered_at": T0, "experiment_id": EXP},
        ],
        "token_profiles": [
            {"token_address": TOKEN_A, "category": "good", "source": null, "profile": null, "classified_at": null, "peak_mcap_usd": 100, "max_change_percent": "5.5", "final_change_percent": null, "classifier_version": "v3"},
        ],
        "experiments": [
            {"id": EXP, "experiment_name": "W6 Exp", "trading_mode": "virtual"},
        ],
        "gmgn_wallet_profiles": [
            {"address": W1, "tags": ["arbitrager", "other"], "created_at_sec": 1700000000, "stats_period": "30d", "buy_count": 1, "sell_count": 2, "token_num": 3, "realized_profit": "4.5", "winrate": "0.5"},
        ],
        "token_lifecycle_runs": [
            {"id": 7, "experiment_id": "old-exp", "classifier_version": "TL-old", "definitions": {"fallback": "other", "classes": []}, "source": "engine", "status": "active", "created_at": "2026-12-24T22:00:00.000Z"},
            {"id": 8, "experiment_id": EXP, "classifier_version": "TL-new", "definitions": {"fallback": "other", "classes": [{"tokenType": "cold"}]}, "source": "engine", "status": "active", "created_at": "2026-12-24T23:00:00.000Z"},
        ],
        "token_lifecycle_segments": [
            {"id": 101, "run_id": 7, "token_address": TOKEN_A, "token_type": "popular", "label": "热门币", "family": "heat", "start_block": 1, "start_time": T0, "end_block": 2, "end_time": T1, "rule": "old", "evidence": null},
            {"id": 102, "run_id": 8, "token_address": TOKEN_A, "token_type": "cold", "label": "冷门币", "family": "cold", "start_block": 1, "start_time": T0, "end_block": 2, "end_time": T1, "rule": "new", "evidence": null},
        ],
        "strategy_signals": [
            {
                "id": "sig-old", "experiment_id": EXP, "token_address": TOKEN_A, "signal_type": "BUY", "action": "buy",
                "reason": "买入策略 P20", "created_at": T0,
                "metadata": {
                    "strategyName": "买入策略 P20",
                    "trendFactors": {
                        "tradedBlkChg10Pct": -10.0, "blockVolShrinkPct": 50.0, "curBlockSellSharePct": 10.0,
                        "curBlockSellBundleDump": 0.0, "sellStreakBlocks": 0.0, "reboundFromPostPeakLowPct": 2.0,
                        "chg5Pct": -5.0, "rsiLife": 30.0, "tokenType": "cold"
                    }
                }
            },
            {
                "id": "sig-new", "experiment_id": EXP, "token_address": TOKEN_B, "signal_type": "BUY", "action": "buy",
                "reason": "买入策略 P25", "created_at": T1,
                "metadata": {
                    "strategyName": "买入策略 P25",
                    "patternType": {"id": "downtrend_small_rebound", "label": "下跌后小反弹", "family": "rebound", "color": "#c084fc"},
                    "trendFactors": {"tokenType": "other"}
                }
            },
            {
                "id": "sig-sell-old", "experiment_id": EXP, "token_address": TOKEN_A, "signal_type": "SELL", "action": "sell",
                "reason": "上涨后缩量反转全清（分支B：利润≥6%）", "created_at": T1,
                "metadata": {
                    "strategyName": "上涨后缩量反转全清（分支B：利润≥6%）",
                    "profitPercent": 7.5,
                    "trendFactors": {"tokenType": "cold", "rsiLife": 40.0, "rsiLifePrev": 50.0}
                }
            },
            {
                "id": "sig-sell-new", "experiment_id": EXP, "token_address": TOKEN_B, "signal_type": "SELL", "action": "sell",
                "reason": "上涨后缩量滞涨全清（RSI 高位·分支A）", "created_at": T5,
                "metadata": {
                    "strategyName": "上涨后缩量滞涨全清（RSI 高位·分支A）",
                    "profitPercent": 12.0,
                    "patternType": {"id": "rsi_exhaust_stall", "label": "上涨后缩量滞涨（RSI 高位）", "side": "sell"},
                    "trendFactors": {"tokenType": "other"}
                }
            }
        ],
    })
}

fn w6_fs() -> (Arc<dyn WebFs>, WebRoots) {
    let root = PathBuf::from("/fixture-w6");
    let mut mem = MemoryFs::new();
    let real_root = WebRoots::default_repo_root().repo_root;
    mem.insert_dir(root.join("src/web/templates"));
    for name in ["token_ticks.html", "trader_detail.html"] {
        let bytes = std::fs::read(real_root.join("src/web/templates").join(name)).expect("template");
        mem.insert_file(root.join("src/web/templates").join(name), bytes);
    }
    mem.insert_dir(root.join("config/rosters"));
    mem.insert_file(
        root.join("config/rosters/famous-copy-wallets.json"),
        r#"{"version":"v1","wallets":["0xAbC"],"behavior":{"0xabc":"swing"},"behaviorTaxonomy":{"swing":{"label":"中短波段"}}}"#.as_bytes().to_vec(),
    );
    mem.insert_file(
        root.join("config/rosters/smartmoney-accum.json"),
        r#"{"snapshots":2,"sources":{"smartmoney":{"0xAA":{"twitter":"tw"}}}}"#.as_bytes().to_vec(),
    );
    mem.insert_dir(root.join("config/pattern-types"));
    let pat_bytes = std::fs::read(real_root.join("config/pattern-types/default.json"))
        .expect("pattern-types config");
    mem.insert_file(root.join("config/pattern-types/default.json"), pat_bytes);
    (Arc::new(mem), WebRoots::from_repo_root(root))
}

#[test]
fn loopback_w6_pages_and_api_roundtrips() {
    let (fs, roots) = w6_fs();
    let (server, _db) = TestServer::start(sample_state(), json!({}), &[], fs, roots);
    let addr = server.addr;

    // W6 pages: template bytes + Content-Type; misses 404.
    for (path, template) in [
        ("/token-ticks", "token_ticks.html"),
        ("/trader/0xabc", "trader_detail.html"),
    ] {
        let r = http_request(addr, "GET", path, &[], None);
        assert_eq!(r.status, 200, "page {path}");
        assert_eq!(r.header("content-type"), Some("text/html; charset=utf-8"));
        assert_eq!(r.body, template_bytes(template), "page {path} bytes");
    }
    for path in ["/trader/", "/trader/0xabc/extra", "/token-ticks/extra"] {
        let r = http_request(addr, "GET", path, &[], None);
        assert_eq!(r.status, 404, "{path}");
        assert_eq!(r.json(), json!({"success": false, "error": "Not found"}));
    }

    // /api/ticks + withinSeconds.
    let r = http_request(
        addr,
        "GET",
        &format!("/api/ticks?tokenAddress={TOKEN_A}&withinSeconds=2"),
        &[],
        None,
    );
    assert_eq!(r.status, 200);
    let j = r.json();
    assert_eq!(j["data"].as_array().unwrap().len(), 2);
    assert_eq!(j["pagination"], json!({"total": 2, "limit": 1000, "offset": 0}));

    // holder-series / price-series.
    let r = http_request(
        addr,
        "GET",
        &format!("/api/tokens/holder-series?tokenAddress={TOKEN_A}"),
        &[],
        None,
    );
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["meta"], json!({"totalRows": 2, "holders": 0}));
    assert_eq!(r.json()["data"].as_array().unwrap().len(), 2);
    let r = http_request(
        addr,
        "GET",
        &format!("/api/tokens/price-series?tokenAddress={TOKEN_A}"),
        &[],
        None,
    );
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["data"].as_array().unwrap().len(), 2);

    // token-ticks info.
    let r = http_request(
        addr,
        "GET",
        &format!("/api/token-ticks/info?token={TOKEN_A}"),
        &[],
        None,
    );
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["data"]["token_symbol"], "AAA");
    assert_eq!(r.json()["data"]["platform"], "flap");

    // POST /api/tokens/profiles.
    let body = json!({"addresses": [TOKEN_A, TOKEN_A]}).to_string();
    let r = http_request(
        addr,
        "POST",
        "/api/tokens/profiles",
        &[("Content-Type", "application/json")],
        Some(&body),
    );
    assert_eq!(r.status, 200);
    let j = r.json();
    assert_eq!(j["count"], 1);
    assert_eq!(j["data"][TOKEN_A]["category"], "good");
    assert_eq!(j["data"][TOKEN_A]["max_change_percent"], "5.5");

    // rosters.
    let r = http_request(addr, "GET", "/api/rosters/famous-wallets", &[], None);
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["data"]["version"], "v1");
    assert_eq!(r.json()["data"]["wallets"], json!(["0xabc"]));
    assert_eq!(r.json()["data"]["behavior"]["0xabc"], "swing");
    let r = http_request(addr, "GET", "/api/rosters/smart-money-wallets", &[], None);
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["data"]["wallets"], json!(["0xaa"]));
    let r = http_request(addr, "GET", "/api/rosters/arb-bot-wallets", &[], None);
    assert_eq!(r.status, 200);
    let arb = r.json();
    assert_eq!(arb["data"]["wallets"], json!([W1]));
    assert_eq!(arb["data"]["profiles"][W1]["tags"], json!(["arbitrager"]));
    assert_eq!(arb["data"]["profiles"][W1]["realizedProfitUsd"], 4.5);

    // trader trades (inline legacy: trader_address + block_time desc).
    let r = http_request(addr, "GET", &format!("/api/trader/{W1}/trades"), &[], None);
    assert_eq!(r.status, 200);
    let j = r.json();
    assert_eq!(j["total"], 3);
    assert_eq!(j["truncated"], false);
    assert_eq!(j["data"][0]["tx_hash"], "0xt3", "latest block_time first");
    assert_eq!(j["tokenSymbols"][TOKEN_A], "AAA");
    assert_eq!(j["tokenPlatforms"][TOKEN_A], "flap");
    assert_eq!(j["tokenClassifications"][TOKEN_A]["category"], "good");
    assert_eq!(
        j["experimentInfo"][EXP],
        json!({"name": "W6 Exp", "mode": "virtual"})
    );

    // gmgn profiles read-only.
    let r = http_request(
        addr,
        "GET",
        &format!("/api/gmgn-wallet-profiles?wallets={W1}"),
        &[],
        None,
    );
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["data"][W1]["tags"], json!(["arbitrager", "other"]));

    // token-lifecycle: experiment-scoped route + global (latest run containing token).
    let r = http_request(
        addr,
        "GET",
        &format!("/api/experiment/{EXP}/token-lifecycle?token={TOKEN_A}"),
        &[],
        None,
    );
    assert_eq!(r.status, 200);
    let j = r.json();
    assert_eq!(j["success"], true);
    assert_eq!(j["data"]["available"], true);
    assert_eq!(j["data"]["runId"], 8);
    assert_eq!(j["data"]["classifierVersion"], "TL-new");
    assert_eq!(j["data"]["segments"].as_array().unwrap().len(), 1);
    assert_eq!(j["data"]["segments"][0]["tokenType"], "cold");
    assert!(j["data"]["rsiSeries"].as_array().unwrap().len() >= 1);
    assert_eq!(j["data"]["patternTypes"].as_array().unwrap().len(), 5);
    assert!(j["data"]["patternTypesVersion"].as_str().unwrap().starts_with("PAT-"));
    assert!(
        j["data"]["patternEvalFrames"].as_u64().unwrap() >= 1,
        "逐帧评估帧数（不依赖信号行）"
    );
    assert!(j["data"]["patternEvalPoints"].is_array(), "逐帧命中点数组恒在场");
    let pps = j["data"]["patternPoints"].as_array().unwrap();
    assert_eq!(pps.len(), 1, "旧信号用 trendFactors 表达式回溯分类");
    assert_eq!(pps[0]["signalId"], "sig-old");
    assert_eq!(pps[0]["patternType"]["id"], "shrink_pullback_stabilize");
    assert_eq!(pps[0]["patternType"]["label"], "缩量下跌企稳");
    assert_eq!(j["data"]["sellPatternTypes"].as_array().unwrap().len(), 2);
    assert_eq!(j["data"]["sellPatternTypes"][0]["side"], "sell");
    assert!(j["data"]["sellPatternEvalPoints"].is_array(), "卖出逐帧命中点数组恒在场");
    assert!(
        j["data"]["sellPatternEvalFrames"].as_u64().unwrap() >= 1,
        "卖出逐帧评估帧数"
    );
    let spts = j["data"]["sellPatternPoints"].as_array().unwrap();
    assert_eq!(spts.len(), 1, "旧卖信号按 strategyName 匹配 legNames 回溯");
    assert_eq!(spts[0]["signalId"], "sig-sell-old");
    assert_eq!(spts[0]["action"], "sell");
    assert_eq!(spts[0]["patternType"]["id"], "rsi_exhaust_reversal");
    assert_eq!(spts[0]["profitPercent"], 7.5);

    let r = http_request(
        addr,
        "GET",
        &format!("/api/token-lifecycle?token={TOKEN_A}"),
        &[],
        None,
    );
    assert_eq!(r.status, 200);
    let j = r.json();
    assert_eq!(j["data"]["available"], true, "global picks latest run by created_at");
    assert_eq!(j["data"]["runId"], 8);
    assert_eq!(j["data"]["classifierVersion"], "TL-new");
    assert_eq!(j["data"]["segments"][0]["tokenType"], "cold");
    assert_eq!(j["data"]["segments"][0]["label"], "冷门币");
    assert_eq!(j["data"]["segments"][0]["startTime"], 1_798_153_200_000i64);
    assert!(j["data"]["rsiSeries"].as_array().unwrap().len() >= 1);
    assert_eq!(j["data"]["reason"], serde_json::Value::Null);

    // Optional experiment pin → old run.
    let r = http_request(
        addr,
        "GET",
        &format!("/api/token-lifecycle?token={TOKEN_A}&experiment=old-exp"),
        &[],
        None,
    );
    assert_eq!(r.status, 200);
    let j = r.json();
    assert_eq!(j["data"]["runId"], 7);
    assert_eq!(j["data"]["segments"][0]["tokenType"], "popular");

    // Token without lifecycle segments → available=false + no_run (RSI still returned).
    let r = http_request(
        addr,
        "GET",
        &format!("/api/token-lifecycle?token={TOKEN_B}"),
        &[],
        None,
    );
    assert_eq!(r.status, 200);
    let j = r.json();
    assert_eq!(j["data"]["available"], false);
    assert_eq!(j["data"]["reason"], "no_run");
    assert_eq!(j["data"]["segments"].as_array().unwrap().len(), 0);
    assert!(j["data"]["rsiSeries"].as_array().unwrap().len() >= 1);
    let pps_b = j["data"]["patternPoints"].as_array().unwrap();
    assert_eq!(pps_b.len(), 1, "新信号读 metadata.patternType");
    assert_eq!(pps_b[0]["signalId"], "sig-new");
    assert_eq!(pps_b[0]["patternType"]["id"], "downtrend_small_rebound");
    let spts_b = j["data"]["sellPatternPoints"].as_array().unwrap();
    assert_eq!(spts_b.len(), 1, "新卖信号读 metadata.patternType");
    assert_eq!(spts_b[0]["signalId"], "sig-sell-new");
    assert_eq!(spts_b[0]["patternType"]["id"], "rsi_exhaust_stall");

    // pattern-types definitions endpoint（信号卡「买入条件配置」按 patternType 拆解展示源）。
    let r = http_request(addr, "GET", "/api/pattern-types", &[], None);
    assert_eq!(r.status, 200);
    let j = r.json();
    assert_eq!(j["success"], true);
    assert!(j["data"]["version"].as_str().unwrap().starts_with("PAT-"));
    assert_eq!(j["data"]["patterns"].as_array().unwrap().len(), 5);
    assert!(!j["data"]["patterns"][0]["condition"].as_str().unwrap().is_empty());
    assert_eq!(j["data"]["sellPatterns"].as_array().unwrap().len(), 2);
    assert!(j["data"]["sellPatterns"][0]["legNames"].is_array());
    assert_eq!(j["data"]["sellPatterns"][0]["side"], "sell");

    // Missing token → 400.
    let r = http_request(addr, "GET", "/api/token-lifecycle", &[], None);
    assert_eq!(r.status, 400);
    assert_eq!(r.json(), json!({"success": false, "error": "缺少必需参数: token"}));

    // Unknown paths / method misses → 404 Not found.
    for (m, p) in [
        ("GET", "/api/ticks/extra"),
        ("POST", "/api/ticks"),
        ("DELETE", "/api/rosters/famous-wallets"),
    ] {
        let r = http_request(addr, m, p, &[], None);
        assert_eq!(r.status, 404, "{m} {p}");
        assert_eq!(r.json(), json!({"success": false, "error": "Not found"}));
    }
}

#[test]
fn loopback_w6_auth_middleware() {
    let (server, _db) = TestServer::start(
        json!({"wss_price_ticks": []}),
        json!({}),
        &[("API_TOKEN", "T")],
        Arc::new(RealFs),
        WebRoots::default_repo_root(),
    );
    let addr = server.addr;
    // W6 API unauthorized → JSON 401.
    let r = http_request(addr, "GET", &format!("/api/ticks?tokenAddress={TOKEN_A}"), &[], None);
    assert_eq!(r.status, 401);
    assert_eq!(r.header("content-type"), Some("application/json; charset=utf-8"));
    assert_eq!(
        r.json(),
        json!({"error": "未授权访问，请在 URL 中添加 ?token=xxx"})
    );
    // W6 page unauthorized → plain text 401.
    let r = http_request(addr, "GET", "/token-ticks", &[], None);
    assert_eq!(r.status, 401);
    assert_eq!(
        String::from_utf8_lossy(&r.body),
        "未授权访问，请在 URL 中添加 ?token=xxx"
    );
    // Query token authorizes + sets cookie.
    let r = http_request(
        addr,
        "GET",
        &format!("/api/ticks?tokenAddress={TOKEN_A}&token=T"),
        &[],
        None,
    );
    assert_eq!(r.status, 200);
    let set_cookie = r.header("set-cookie").expect("set-cookie");
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();
    let r = http_request(
        addr,
        "GET",
        "/token-ticks",
        &[("Cookie", &cookie_pair)],
        None,
    );
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("text/html; charset=utf-8"));
}
