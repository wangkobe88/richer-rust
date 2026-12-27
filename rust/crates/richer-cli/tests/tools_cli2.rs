//! M3 analysis-tools CLI tests part 2: build-token-profiles + golden-dog-miss.
//! Zero DB / zero network (fake gateways).

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use richer_analysis::jsutil::prop;
use richer_cli::build_token_profiles::{
    parse_args as btp_parse_args, read_resume_file, run_with_opts as btp_run,
    token_create_keyset_filter, universe_fingerprint, BuildEnv, TokenProfileGateway,
};
use richer_core::{Clock, FixedClock};
use richer_strategy::JsVal;
use serde_json::{json, Value};

fn jv(tag: &str, v: Value) -> JsVal {
    let holder = richer_analysis::jsutil::decode_fixture(&json!({ tag: v })).unwrap();
    prop(&holder, tag)
}

fn tmp_dir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "richer-tools2-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&p).unwrap();
    p
}

fn fixed_clock(ms: f64) -> Rc<dyn Clock> {
    Rc::new(FixedClock::new(ms))
}

// ───────────────────────── build-token-profiles ─────────────────────────

#[test]
fn btp_pure_functions() {
    assert_eq!(
        token_create_keyset_filter(None),
        None
    );
    assert_eq!(
        token_create_keyset_filter(Some(&("2026-01-01T00:00:00Z".into(), "0xA".into()))),
        Some("block_time.gt.2026-01-01T00:00:00Z,and(block_time.eq.2026-01-01T00:00:00Z,token_address.gt.0xA)".into())
    );
    let toks: Vec<String> = vec!["0xa".into(), "0xb".into(), "0xc".into()];
    assert_eq!(
        universe_fingerprint(&toks, 2000),
        "# universe=3 first=0xa last=0xc chunk=2000 classifier=bsc-v3"
    );
    assert_eq!(
        universe_fingerprint(&[], 7),
        "# universe=0 first= last= chunk=7 classifier=bsc-v3"
    );

    let dir = tmp_dir("btp-resume");
    let f = dir.join("resume.txt").to_string_lossy().to_string();
    // no file → empty
    assert!(read_resume_file(&f, "fp").unwrap().is_empty());
    // fingerprint mismatch
    fs::write(&f, "# universe=1 first=a last=a chunk=2000 classifier=bsc-v3\n0\n").unwrap();
    let err = read_resume_file(&f, "other").unwrap_err();
    assert!(err.contains("续跑文件指纹不符，拒跑"));
    // valid + later comment lines ignored + blank lines ignored
    fs::write(
        &f,
        "# fp\n0\n\n# later comment\n2\n",
    )
    .unwrap();
    let done = read_resume_file(&f, "# fp").unwrap();
    assert!(done.contains(&0));
    assert!(done.contains(&2));
    assert_eq!(done.len(), 2);
    // invalid non-# line
    fs::write(&f, "# fp\nx\n").unwrap();
    assert!(read_resume_file(&f, "# fp")
        .unwrap_err()
        .contains("续跑文件格式非法（非块号行）"));
    // missing head
    fs::write(&f, "0\n").unwrap();
    assert!(read_resume_file(&f, "# fp")
        .unwrap_err()
        .contains("续跑文件缺首行指纹，拒跑"));
}

#[test]
fn btp_parse_args_errors() {
    let e = |a: &[&str]| btp_parse_args(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(e(&[]).unwrap_err(), "须给 --experiment <experimentId> 或 --days <N>（可同时给）");
    assert_eq!(e(&["--days", "0"]).unwrap_err(), "--days 非法: 0（须为正数）");
    assert_eq!(e(&["--days", "abc"]).unwrap_err(), "--days 非法: NaN（须为正数）");
    assert_eq!(e(&["--x"]).unwrap_err(), "未知参数: --x");
    let a = e(&["--experiment", "exp1", "--days", "14", "--resume", "r.txt"]).unwrap();
    assert_eq!(a.experiment.as_deref(), Some("exp1"));
    assert_eq!(a.days, Some(14.0));
    assert_eq!(a.resume.as_deref(), Some("r.txt"));
}

struct FakeBtpGateway {
    exp_row: Option<JsVal>,
    exp_tokens_pages: Vec<Vec<JsVal>>,
    latest: Option<JsVal>,
    create_pages: Vec<Vec<JsVal>>,
    create_calls: Rc<RefCell<Vec<String>>>,
    ticks_by_token: Vec<(String, Vec<JsVal>)>,
    upserts: Rc<RefCell<Vec<Vec<JsVal>>>>,
}

impl TokenProfileGateway for FakeBtpGateway {
    fn experiment_row(&mut self, _id: &str) -> Result<Option<JsVal>, String> {
        Ok(self.exp_row.clone())
    }
    fn experiment_tokens_page(&mut self, _e: &str, offset: usize, limit: usize) -> Result<Vec<JsVal>, String> {
        let idx = offset / limit;
        Ok(self.exp_tokens_pages.get(idx).cloned().unwrap_or_default())
    }
    fn latest_tick(&mut self) -> Result<Option<JsVal>, String> {
        Ok(self.latest.clone())
    }
    fn token_create_page(
        &mut self,
        from: &str,
        to: &str,
        cursor: Option<&(String, String)>,
        _limit: usize,
    ) -> Result<Vec<JsVal>, String> {
        self.create_calls.borrow_mut().push(format!(
            "{}~{}|{}",
            from,
            to,
            cursor.map(|(b, a)| format!("{}#{}", b, a)).unwrap_or_default()
        ));
        let idx = self.create_calls.borrow().len() - 1;
        Ok(self.create_pages.get(idx).cloned().unwrap_or_default())
    }
    fn ticks_page(&mut self, batch: &[String], offset: usize, limit: usize) -> Result<Vec<JsVal>, String> {
        let mut out = Vec::new();
        for t in batch {
            if let Some((tok, rows)) = self.ticks_by_token.iter().find(|(k, _)| k == t) {
                let _ = tok;
                if offset < rows.len() {
                    let end = (offset + limit).min(rows.len());
                    out.extend(rows[offset..end].iter().cloned());
                }
            }
        }
        Ok(out)
    }
    fn upsert_token_profiles(&mut self, batch: &[JsVal]) -> Result<(), String> {
        self.upserts.borrow_mut().push(batch.to_vec());
        Ok(())
    }
}

fn slim_db_tick(i: usize, token: &str) -> JsVal {
    let ts = 1767225600000.0 + (i as f64) * 1000.0;
    let iso = richer_analysis::jstime::to_iso_string(ts).unwrap();
    jv(
        "t",
        json!({
            "token_address": token,
            "trader_address": format!("0xW{}", i % 3),
            "trade_type": if i % 2 == 0 { "buy" } else { "sell" },
            "block_time": iso,
            "block_number": 100 + i,
            "log_index": i % 3,
            "bnb_amount": 0.02,
            "price_bnb": 1.0 + (i as f64) * 0.05,
            "price_usd": 1.0,
            "price_outlier": false,
        }),
    )
}

#[test]
fn btp_experiment_run_protocol_and_rows() {
    let tok_a = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    let tok_b = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string();
    let exp_tokens = vec![
        jv("x", json!({"token_address": tok_a, "raw_api_data": {"totalSupply": 1000}, "created_at": "2026-01-01T00:00:00Z"})),
        jv("x", json!({"token_address": tok_b, "raw_api_data": null, "created_at": "2026-01-01T00:00:01Z"})),
    ];
    let ticks: Vec<JsVal> = (0..12).map(|i| slim_db_tick(i, &tok_a)).collect();
    // deliberately shuffled row order to exercise chain-order sort
    let mut shuffled = ticks.clone();
    shuffled.reverse();
    let upserts = Rc::new(RefCell::new(Vec::new()));
    let gw = FakeBtpGateway {
        exp_row: Some(jv("x", json!({"id": "exp-12345678", "config": {"backtest": {"sourceExperimentId": "src-99999999"}}}))),
        exp_tokens_pages: vec![exp_tokens],
        latest: None,
        create_pages: vec![],
        create_calls: Rc::new(RefCell::new(Vec::new())),
        ticks_by_token: vec![(tok_a.clone(), shuffled)],
        upserts: upserts.clone(),
    };
    let mut env = BuildEnv {
        clock: fixed_clock(1_767_225_600_000.0),
        gateway: Box::new(gw),
        logs: Vec::new(),
        stderr: Vec::new(),
    };
    let code = btp_run(
        &["--experiment".into(), "exp-12345678".into()],
        Some(2000),
        &mut env,
    );
    assert_eq!(code, 0, "stderr={:?} logs={:?}", env.stderr, env.logs);
    assert_eq!(env.logs[0], "实验 exp-1234 → 代币源实验 src-9999");
    assert_eq!(env.logs[1], "--experiment token 2");
    assert_eq!(env.logs[2], "token 全集 2");
    assert!(env.logs[3].starts_with("[进度] 块 1/1（累计 token 2/2）ticks 12 已写 2（0s）"));
    assert_eq!(env.logs[4], "ticks 12 / 1 token（0ms）");
    assert_eq!(env.logs[5], "写入 token_profiles 2 行（source=offline, bsc-v3）");
    assert_eq!(env.logs[6], "── 分类分布 ──");
    // distribution has 2 entries summing to 2
    assert_eq!(env.logs.len(), 9);
    let up = upserts.borrow();
    assert_eq!(up.len(), 1);
    let rows = &up[0];
    assert_eq!(rows.len(), 2);
    let r_a = &rows[0];
    assert_eq!(prop(r_a, "token_address").js_to_string(), tok_a);
    assert_eq!(prop(r_a, "classifier_version").js_to_string(), "bsc-v3");
    let prof = prop(r_a, "profile");
    assert_eq!(prop(&prof, "version").js_to_string(), "1");
    let cs = prop(&prof, "config_snapshot");
    assert_eq!(prop(&cs, "qualityMarketCapThreshold").js_to_string(), "8000");
    let r_b = &rows[1];
    assert_eq!(prop(r_b, "category").js_to_string(), "low_activity");
    let prof_b = prop(r_b, "profile");
    assert_eq!(prop(&prof_b, "reason").js_to_string(), "low_activity: 无 ticks");
    assert!(matches!(prop(&prof_b, "config_snapshot"), JsVal::Undefined));
    assert_eq!(prop(&prof_b, "class_info"), JsVal::Null);
}

#[test]
fn btp_days_slices_keyset_and_supply() {
    // days=2 window; first slice returns 1000 rows? keep small: simulate full page then empty.
    let t0 = 1767225600000.0; // 2026-01-01T00:00:00Z
    let latest = jv("x", json!({"id": 10, "block_time": "2026-01-02T00:00:00.000Z"}));
    let row1 = jv("x", json!({"token_address": "0xa1", "platform": "flap", "payload": {}, "block_time": "2026-01-01T00:00:00.000Z"}));
    let row2 = jv("x", json!({"token_address": "0xa2", "platform": "fourmeme", "payload": {"totalSupply": 500}, "block_time": "2026-01-01T00:00:00.000Z"}));
    let calls = Rc::new(RefCell::new(Vec::new()));
    let upserts = Rc::new(RefCell::new(Vec::new()));
    let gw = FakeBtpGateway {
        exp_row: None,
        exp_tokens_pages: vec![],
        latest: Some(latest),
        create_pages: vec![vec![row1, row2]],
        create_calls: calls.clone(),
        ticks_by_token: vec![],
        upserts: upserts.clone(),
    };
    let mut env = BuildEnv {
        clock: fixed_clock(t0 + 86_400_000.0),
        gateway: Box::new(gw),
        logs: Vec::new(),
        stderr: Vec::new(),
    };
    let code = btp_run(&["--days".into(), "1".into()], Some(2000), &mut env);
    assert_eq!(code, 0, "stderr={:?}", env.stderr);
    assert_eq!(env.logs[0], "--days 1：自最新 ticks 2026-01-02T00:00:00.000Z 回溯至 2026-01-01T00:00:00.000Z，新建 token 2");
    assert_eq!(env.logs[1], "token 全集 2");
    assert_eq!(env.logs[2], "[进度] 块 1/1（累计 token 2/2）ticks 0 已写 2（0s）");
    assert_eq!(env.logs[3], "ticks 0 / 0 token（0ms）");
    assert_eq!(env.logs[4], "写入 token_profiles 2 行（source=offline, bsc-v3）");
    // one slice, one page call with null cursor
    let c = calls.borrow();
    assert_eq!(c.len(), 1);
    assert!(c[0].starts_with("2026-01-01T00:00:00.000Z~2026-01-02T00:00:00.001Z|"));
    // both tokens have no ticks → low_activity 2
    assert_eq!(env.logs[5], "── 分类分布 ──");
    assert_eq!(env.logs[6], "  low_activity        2");
}

#[test]
fn btp_resume_skip_and_mismatch() {
    let dir = tmp_dir("btp-run-resume");
    let resume = dir.join("r.txt").to_string_lossy().to_string();
    let tok = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
    let exp_tokens = vec![jv("x", json!({"token_address": tok, "raw_api_data": {"totalSupply": 100}, "created_at": "2026-01-01T00:00:00Z"}))];
    let fp = format!("# universe=1 first={} last={} chunk=2000 classifier=bsc-v3", tok, tok);
    fs::write(&resume, format!("{}\n0\n", fp)).unwrap();
    let upserts = Rc::new(RefCell::new(Vec::new()));
    let gw = FakeBtpGateway {
        exp_row: Some(jv("x", json!({"id": "exp", "config": {}}))),
        exp_tokens_pages: vec![exp_tokens.clone()],
        latest: None,
        create_pages: vec![],
        create_calls: Rc::new(RefCell::new(Vec::new())),
        ticks_by_token: vec![],
        upserts: upserts.clone(),
    };
    let mut env = BuildEnv {
        clock: fixed_clock(1_767_225_600_000.0),
        gateway: Box::new(gw),
        logs: Vec::new(),
        stderr: Vec::new(),
    };
    let code = btp_run(
        &["--experiment".into(), "exp".into(), "--resume".into(), resume.clone()],
        Some(2000),
        &mut env,
    );
    assert_eq!(code, 0, "stderr={:?}", env.stderr);
    assert!(env.logs.iter().any(|l| l.contains("已完成 1 块，跳过")));
    assert!(upserts.borrow().is_empty());
    assert!(env.logs.iter().any(|l| l == "写入 token_profiles 0 行（source=offline, bsc-v3）"));

    // Mismatch fingerprint → FATAL exit1
    let resume2 = dir.join("r2.txt").to_string_lossy().to_string();
    fs::write(&resume2, "# old\n0\n").unwrap();
    let gw2 = FakeBtpGateway {
        exp_row: Some(jv("x", json!({"id": "exp", "config": {}}))),
        exp_tokens_pages: vec![exp_tokens],
        latest: None,
        create_pages: vec![],
        create_calls: Rc::new(RefCell::new(Vec::new())),
        ticks_by_token: vec![],
        upserts: Rc::new(RefCell::new(Vec::new())),
    };
    let mut env2 = BuildEnv {
        clock: fixed_clock(1_767_225_600_000.0),
        gateway: Box::new(gw2),
        logs: Vec::new(),
        stderr: Vec::new(),
    };
    let code2 = btp_run(
        &["--experiment".into(), "exp".into(), "--resume".into(), resume2],
        Some(2000),
        &mut env2,
    );
    assert_eq!(code2, 1);
    assert!(env2.stderr[0].starts_with("FATAL 续跑文件指纹不符，拒跑"));
}
