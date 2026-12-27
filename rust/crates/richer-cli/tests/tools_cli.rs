//! M3 analysis-tools CLI tests: daily_parse protocol, scan-unknown-factors
//! (pure + pagination + exit codes), cheat-regression (list / dry / replay /
//! update-expect / live-LLM guard). Zero DB / zero network (fake gateways).

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use richer_analysis::jsutil::prop;
use richer_cli::daily_parse::{
    parse_sybil_build_run, parse_sybil_scan_run, parse_token_profile_run,
    parse_wallet_profiles_run,
};
use richer_cli::scan_unknown_factors::{run_with_env as scan_run, ScanEnv, ScanGateway};
use richer_core::{Clock, FixedClock};
use richer_strategy::JsVal;
use serde_json::{json, Value};

// ───────────────────────── daily_parse ─────────────────────────

#[test]
fn daily_parse_token_profile_protocol() {
    let out = [
        "[build-token-profiles] virtual 实验 572033ad-xxxx 处理中（sc=bsc-v2）",
        "拉取全史 ticks ...",
        "token 全集 1234",
        "ticks 456789 / 1200 token（34567ms）",
        "── 分类分布 ──",
        "  wash             123",
        "  high_mcap_wash    45",
        "  normal           900",
        "  pump_dump         66",
        "  low_activity     100",
        "写入 token_profiles 1234 行（source=offline, bsc-v2.4）",
        "完成",
    ]
    .join("\n");
    let r = parse_token_profile_run(&out);
    assert_eq!(r["tokens"], json!(1234));
    assert_eq!(r["ticks"], json!(456789));
    assert_eq!(r["tokens_with_ticks"], json!(1200));
    assert_eq!(r["fetch_ms"], json!(34567));
    assert_eq!(r["written"], json!(1234));
    assert_eq!(r["classifier_version"], json!("bsc-v2.4"));
    assert_eq!(
        r["category_counts"],
        json!({"wash":123,"high_mcap_wash":45,"normal":900,"pump_dump":66,"low_activity":100})
    );
    // 反例：无缩进分类行不匹配
    let c = parse_token_profile_run("── 分类分布 ──\n  wash   1\nwash 2\n   wash 3")
        ["category_counts"]
        .clone();
    assert_eq!(c, json!({"wash": 1}));
    // 容错
    let e = parse_token_profile_run("完全无关的输出\n另一行");
    assert_eq!(e["tokens"], Value::Null);
    assert_eq!(e["ticks"], Value::Null);
    assert_eq!(e["written"], Value::Null);
    assert_eq!(e["classifier_version"], Value::Null);
    assert_eq!(e["category_counts"], json!({}));
}

#[test]
fn daily_parse_wallet_profiles_protocol() {
    let out = [
        "[GlobalTickCache] STALE: 复用 1200000 行，增量拉取 ...",
        "[阶段1] stale 1234567 行 / 45.6 万 trader / HF(count≥3)=12345 / 89s",
        "[阶段2] HF 钱包 64 磁盘桶 spill ...",
        "[阶段3] 8901 token → 有分类行 7654（85.9%）/ 1s",
        "[阶段4] 12345 个 HF 钱包 profile / 45s",
        "  upsert 200/12345",
        "  upsert 12000/12345",
        "=== 完成 === upsert 12345 行（threshold=3 days=14）/ offline cache 已失效 / 总耗时 123s",
    ]
    .join("\n");
    let r = parse_wallet_profiles_run(&out);
    assert_eq!(r["cache_source"], json!("stale"));
    assert_eq!(r["rows_scanned"], json!(1234567));
    assert_eq!(r["threshold"], json!(3));
    assert_eq!(r["high_freq_found"], json!(12345));
    assert_eq!(r["tp_tokens"], json!(8901));
    assert_eq!(r["tp_hit"], json!(7654));
    assert_eq!(r["hf_profiles"], json!(12345));
    assert_eq!(r["upserted"], json!(12345));
    let out2 = "[阶段4] 100 个 HF 钱包 profile / 1s\n  upsert 50/100";
    let r2 = parse_wallet_profiles_run(out2);
    assert_eq!(r2["upserted"], Value::Null);
    let r3 = parse_wallet_profiles_run("无关输出");
    assert_eq!(r3["cache_source"], Value::Null);
    assert_eq!(r3["rows_scanned"], Value::Null);
    assert_eq!(r3["high_freq_found"], Value::Null);
    assert_eq!(r3["tp_tokens"], Value::Null);
    assert_eq!(r3["hf_profiles"], Value::Null);
    assert_eq!(r3["upserted"], Value::Null);
    assert_eq!(r3["threshold"], json!(3));
}

#[test]
fn daily_parse_sybil_protocol() {
    let scan = [
        "[参数] days=14 minTokens=5 blockWin=5 sellWin=8 commit=false",
        "[拉取] 500000 行（内存 406887），0.5 min",
        "[拉取] 完成：DB 4494487 行 → 内存 3628398 行（362.8 万，3.8 min）",
        "[Pass1] 钱包 81167 → 活跃（>= 5 token）19895",
        "[Pass2] token 首买索引 34644，配对评估 1,573,556 次，pair 总数 827,188",
        "[缓存] pair 统计 dump → /home/ubuntu/richer-js/data/offline-cache/copy-trade-pairs.json.gz（827,188 对，12.8 MB）",
        "（dry-run：未写名单文件。矩阵选档后带参数加 --commit 重跑）",
    ]
    .join("\n");
    let r = parse_sybil_scan_run(&scan);
    assert_eq!(r["rows_db"], json!(4494487));
    assert_eq!(r["rows_memory"], json!(3628398));
    assert_eq!(r["wallets_seen"], json!(81167));
    assert_eq!(r["min_tokens"], json!(5));
    assert_eq!(r["active_wallets"], json!(19895));
    assert_eq!(r["tokens_indexed"], json!(34644));
    assert_eq!(r["pair_evals"], json!(1573556));
    assert_eq!(r["pairs"], json!(827188));
    assert_eq!(r["cache_mb"], json!(12.8));
    let e = parse_sybil_scan_run("无关输出");
    assert_eq!(e["rows_db"], Value::Null);
    assert_eq!(e["pairs"], Value::Null);
    assert_eq!(e["active_wallets"], Value::Null);

    let build = [
        "[警告] 无",
        "pair 缓存: 827188 条（days=14，wallets 统计 19895 个）",
        "判据模式: edgeMode=and (一档两比>=0.7 / 二档两比>=0.85)",
        "一档强边(co>=50 且 同步卖>=0.7 且 等额>=0.7): 768 条",
        "二档强边(co>=20 且 同步卖>=0.85 且 等额>=0.85): 617 条",
        "分发号(零买入纯卖 tokens>=50): 148 个",
        "大簇(size>=3): 149 个，钱包并集（含分发号）798 个",
        "簇大小分布: 20:1 11:1 10:4",
        "Top10 簇:",
        "  #0 size=20 maxCo=59 pairs=190 0xaa…",
        "乌龟案探针 0x3719…: 未命中（簇可能滑出 14 天窗）",
        "已写入 /home/ubuntu/richer-js/config/rosters/sybil-clusters.json（149 簇 + 148 分发号 / 798 钱包）",
    ]
    .join("\n");
    let b = parse_sybil_build_run(&build);
    assert_eq!(b["cache_pairs"], json!(827188));
    assert_eq!(b["source_days"], json!(14));
    assert_eq!(b["wallets_stat_count"], json!(19895));
    assert_eq!(b["edge_mode"], json!("and"));
    assert_eq!(b["tier1_edges"], json!(768));
    assert_eq!(b["tier2_edges"], json!(617));
    assert_eq!(b["dist_tokens"], json!(50));
    assert_eq!(b["distributors"], json!(148));
    assert_eq!(b["min_size"], json!(3));
    assert_eq!(b["clusters"], json!(149));
    assert_eq!(b["wallets"], json!(798));
    assert_eq!(b["written_clusters"], json!(149));
    assert_eq!(b["written_distributors"], json!(148));
    assert_eq!(b["written_wallets"], json!(798));
    let old = parse_sybil_build_run(
        "pair 缓存: 10 条（days=14，wallets 统计 无（老缓存））\n判据模式: edgeMode=and",
    );
    assert_eq!(old["cache_pairs"], json!(10));
    assert_eq!(old["wallets_stat_count"], Value::Null);
    assert_eq!(old["edge_mode"], json!("and"));
}

#[test]
fn daily_parse_write_version_whitespace_backtrack_b1() {
    // JS `/^写入 token_profiles\s+(\d+)\s*行（source=offline,\s*([^）]+)）/m`:
    // `\s*` backtracks so `[^）]+` eats one whitespace when only whitespace
    // precedes `）`; trim yields "". Zero chars between comma and `）` fails.
    let cases: [(&str, Option<u64>, Option<&str>); 6] = [
        ("写入 token_profiles 7 行（source=offline, ）", Some(7), Some("")),
        ("写入 token_profiles 7 行（source=offline, \n）", Some(7), Some("")),
        (
            "写入 token_profiles 7 行（source=offline,\u{feff}\u{2028}\u{2029} \r\n\t）",
            Some(7),
            Some(""),
        ),
        (
            "写入 token_profiles 7 行（source=offline, \n\u{2028}\u{feff} bsc-v3\u{3000}）",
            Some(7),
            Some("bsc-v3"),
        ),
        ("写入 token_profiles 7 行（source=offline,）", None, None),
        ("写入 token_profiles 7 行（source=offline, \u{00a0}）", Some(7), Some("")),
    ];
    for (text, exp_written, exp_ver) in cases {
        let r = parse_token_profile_run(text);
        let got_written = r["written"].as_u64();
        let got_ver = r["classifier_version"].as_str();
        assert_eq!(got_written, exp_written, "written for {text:?}");
        assert_eq!(got_ver, exp_ver, "classifier_version for {text:?}");
    }
    // Mixed whitespace around version keeps inner whitespace after JS trim.
    let r = parse_token_profile_run(
        "写入 token_profiles 7 行（source=offline, \u{2028} bsc v3 \t）",
    );
    assert_eq!(r["written"], json!(7));
    assert_eq!(r["classifier_version"], json!("bsc v3"));
}

// ───────────────────────── scan-unknown-factors ─────────────────────────

struct FakeScanGateway {
    exp_pages: Vec<Vec<JsVal>>,
    pack_pages: Vec<Vec<JsVal>>,
    fail_exp: Option<String>,
    calls: Rc<RefCell<Vec<String>>>,
}

impl ScanGateway for FakeScanGateway {
    fn fetch_experiments_page(&mut self, offset: usize, limit: usize) -> Result<Vec<JsVal>, String> {
        self.calls
            .borrow_mut()
            .push(format!("experiments:{}:{}", offset, limit));
        if let Some(e) = &self.fail_exp {
            return Err(e.clone());
        }
        let idx = offset / 1000;
        Ok(self.exp_pages.get(idx).cloned().unwrap_or_default())
    }
    fn fetch_strategy_library_page(&mut self, offset: usize, _limit: usize) -> Result<Vec<JsVal>, String> {
        self.calls
            .borrow_mut()
            .push(format!("packs:{}", offset));
        let idx = offset / 1000;
        Ok(self.pack_pages.get(idx).cloned().unwrap_or_default())
    }
}

fn scan_doc(tag: &str, v: Value) -> JsVal {
    let holder =
        richer_analysis::jsutil::decode_fixture(&json!({ tag: v })).unwrap_or(JsVal::Undefined);
    richer_analysis::jsutil::prop(&holder, tag)
}

fn run_scan(
    exp_pages: Vec<Vec<Value>>,
    pack_pages: Vec<Vec<Value>>,
    fail_exp: Option<&str>,
) -> (i32, Vec<String>, Vec<String>, Vec<String>) {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let gw = FakeScanGateway {
        exp_pages: exp_pages
            .into_iter()
            .map(|p| p.into_iter().map(|v| scan_doc("x", v)).collect())
            .collect(),
        pack_pages: pack_pages
            .into_iter()
            .map(|p| p.into_iter().map(|v| scan_doc("x", v)).collect())
            .collect(),
        fail_exp: fail_exp.map(|s| s.to_string()),
        calls: calls.clone(),
    };
    let mut env = ScanEnv {
        gateway: Box::new(gw),
        logs: Vec::new(),
        stderr: Vec::new(),
    };
    let code = scan_run(&mut env);
    let calls_out = calls.borrow().clone();
    (code, env.logs, env.stderr, calls_out)
}

#[test]
fn scan_unknown_clean_and_findings() {
    // Clean documents: valid pack ref + legacy shape.
    let packs = vec![json!({
        "id": "p1", "name": "pack1", "version": 1,
        "definition": {
            "buyLegs": [{"condition": "tokenAgeSec >= 15 AND tradeCount >= 1"}],
            "sellLegs": [{"condition": "profitPercent > 100"}],
        }
    })];
    let exps = vec![
        json!({"id": "e1", "experiment_name": "exp1", "status": "stopped", "config": {"strategyId": "p1"}}),
        json!({"id": "e2", "experiment_name": "exp2", "status": "stopped", "config": {"strategiesConfig": {
            "buyStrategies": [{"condition": "tradeCount >= 2"}],
            "sellStrategies": [{"condition": "profitPercent > 10"}],
        }}}),
    ];
    let (code, logs, stderr, _calls) = run_scan(vec![exps], vec![packs.clone()], None);
    assert_eq!(code, 0, "clean scan exit 0; stderr={:?}", stderr);
    assert_eq!(logs[0], "experiments: 2 行");
    assert_eq!(logs[1], "strategy_library: 1 策略包");
    assert_eq!(logs[2], "");
    assert_eq!(logs[3], "════════ 扫描结果 ════════");
    assert_eq!(
        logs[4],
        "✓ 全部条件字段干净——未知因子 fail-fast 上线零拒启风险"
    );

    // Findings: missing pack, unknown FA/PB/GM keys, syntax error, mutual exclusion.
    let bad_packs = vec![
        json!({
            "id": "p2", "name": "badpack", "version": 3,
            "definition": {
                "buyLegs": [
                    {"condition": "unknownFaKey > 1"},
                    {"condition": "tradeCount >= "},
                    {"condition": "tradeCount >= 1", "narrativeTriggerCondition": "a > 1", "narrativeCallCondition": "b > 1"},
                    {"preBuyCheckCondition": "unknownPbKey > 1"},
                    {"gmgnCheckCondition": "gmgnRiskCovered > 0 AND tradeCount > 1"},
                ],
                "sellLegs": [{"condition": "notARealFactor >= 1"}],
            }
        }),
        // referenced pack also gets findings (duplicate finding behavior preserved)
        json!({
            "id": "p1", "name": "refpack", "version": 1,
            "definition": {"buyLegs": [{"condition": "bogusKey > 1"}], "sellLegs": []}
        }),
    ];
    let bad_exps = vec![
        json!({"id": "e1", "experiment_name": "refExp", "status": "stopped", "config": {"strategyId": "p1"}}),
        json!({"id": "e2", "experiment_name": "missingPackExp", "status": "stopped", "config": {"strategyId": "nope"}}),
        json!({"id": "e3", "experiment_name": "legacyExp", "status": "stopped", "config": {"strategiesConfig": {
            "buyStrategies": [{"condition": "oldUnknown > 1", "narrativeTriggerCondition": "x > 1", "narrativeCallCondition": "y > 1"}],
            "sellStrategies": [{"repeatBuyCheckCondition": "nopePb > 1"}],
        }}}),
    ];
    let (code, logs, stderr, _calls) = run_scan(vec![bad_exps], vec![bad_packs], None);
    assert_eq!(code, 1, "findings exit 1; stderr={:?}", stderr);
    let finding_lines: Vec<&String> = logs.iter().filter(|l| l.starts_with('✗')).collect();
    assert!(finding_lines.iter().any(|l| l.contains("实验[refExp]→包[refpack] buy腿[0] condition: 未知因子: bogusKey")));
    assert!(finding_lines.iter().any(|l| l.contains("实验[missingPackExp] strategyId=nope 在 strategy_library 无对应策略包（重启将被拒）")));
    assert!(finding_lines.iter().any(|l| l.contains("实验[legacyExp] buy腿[0] condition: 未知因子: oldUnknown")));
    assert!(finding_lines.iter().any(|l| l.contains("实验[legacyExp] buy腿[0] narrativeTriggerCondition 与 narrativeCallCondition 互斥（T202 后属旧形状，重启将被拒）")));
    assert!(finding_lines.iter().any(|l| l.contains("实验[legacyExp] sell腿[0] repeatBuyCheckCondition: 未知因子: nopePb")));
    assert!(finding_lines.iter().any(|l| l.contains("库[badpack] buy腿[0] condition: 未知因子: unknownFaKey")));
    assert!(finding_lines.iter().any(|l| l.contains("库[badpack] buy腿[1] condition 语法错误:")));
    assert!(finding_lines.iter().any(|l| l.contains("库[badpack] buy腿[2] narrativeTriggerCondition 与 narrativeCallCondition 互斥（更新将被 400）")));
    assert!(finding_lines.iter().any(|l| l.contains("库[badpack] buy腿[3] preBuyCheckCondition: 未知因子: unknownPbKey")));
    assert!(finding_lines.iter().any(|l| l.contains("库[badpack] buy腿[4] gmgnCheckCondition: 未知因子: tradeCount")));
    assert!(finding_lines.iter().any(|l| l.contains("库[badpack] sell腿[0] condition: 未知因子: notARealFactor")));
    // Referenced pack is also scanned in the library loop → duplicate finding (JS quirk preserved).
    let dup_count = finding_lines
        .iter()
        .filter(|l| l.contains("bogusKey"))
        .count();
    assert_eq!(dup_count, 2);
    let total = finding_lines.len();
    assert!(logs.last().unwrap().contains(&format!("共 {} 处未知因子/语法问题", total)));
}

#[test]
fn scan_unknown_paginates_over_1000_rows() {
    // DIV-M3-TOOLS-002: page 2 tail row must be scanned (JS truncates at 1000).
    let mut page1: Vec<Value> = (0..1000)
        .map(|i| json!({"id": format!("e{i}"), "experiment_name": format!("exp{i}"), "config": {"strategiesConfig": {"buyStrategies": [{"condition": "tradeCount >= 1"}]}}}))
        .collect();
    page1.push(json!({"id": "e_tail", "experiment_name": "tailExp", "config": {"strategyId": "missingPack"}}));
    let (code, logs, _stderr, calls) = run_scan(vec![page1], vec![vec![]], None);
    assert_eq!(code, 1);
    assert!(calls.iter().any(|c| c == "experiments:0:1000"));
    assert!(calls.iter().any(|c| c == "experiments:1000:1000"));
    assert!(logs.iter().any(|l| l.contains("实验[tailExp] strategyId=missingPack")));
    assert!(logs.iter().any(|l| l == "experiments: 1001 行"));
}

#[test]
fn scan_unknown_query_error_is_fatal() {
    let (code, logs, stderr, _calls) = run_scan(vec![], vec![], Some("boom"));
    assert_eq!(code, 1);
    assert!(logs.is_empty());
    assert_eq!(stderr, vec!["FATAL experiments 查询失败: boom".to_string()]);
}
