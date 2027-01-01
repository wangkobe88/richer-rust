//! M2 migrated unit anchors: SHA, time/ISO, gzip corrupt streams, meta parser,
//! row id guards, token meta mapping, sequence hash naming.

use richer_backtest::gzip;
use richer_backtest::js_json;
use richer_backtest::sha::{sha1_hex_str, sha256_hex};
use richer_backtest::tick_cache::codec;
use richer_backtest::time_iso;

#[test]
fn sha_known_vectors() {
    assert_eq!(sha1_hex_str(""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
    assert_eq!(
        sha1_hex_str("abc"),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    assert_eq!(
        &sha1_hex_str("win-20261010t000000000z_20261012t000000000z|flap+fourmeme")[..16],
        "86b9d44ec6a0ec86"
    );
    let addrs = ["0xBBB", "0xAAA"];
    let mut sorted: Vec<&str> = addrs.to_vec();
    sorted.sort();
    assert_eq!(
        sha1_hex_str(&sorted.join(",")),
        "dcc44f3ffe393d112893f9d63586827cd70d5fb4"
    );
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn time_iso_parse_and_format() {
    assert_eq!(
        time_iso::js_date_parse_ms("2026-10-04T22:18:20+00:00"),
        1791152300000.0
    );
    assert_eq!(
        time_iso::js_date_parse_ms("2026-10-04T22:18:20Z"),
        1791152300000.0
    );
    assert_eq!(
        time_iso::js_date_parse_ms("2026-10-04T22:18:20.417123+00:00"),
        1791152300417.0
    );
    assert_eq!(
        time_iso::js_date_parse_ms("2026-10-05T06:18:20+08:00"),
        1791152300000.0
    );
    assert!(time_iso::js_date_parse_ms("bad").is_nan());
    assert_eq!(
        time_iso::to_iso_string(1791152300417.0).unwrap(),
        "2026-10-04T22:18:20.417Z"
    );
    assert_eq!(
        time_iso::to_iso_string(0.0).unwrap(),
        "1970-01-01T00:00:00.000Z"
    );
    assert_eq!(
        time_iso::window_scope_key(1797234600000.0, 1797407400000.0).unwrap(),
        "win-20261214t075000000z_20261216t075000000z"
    );
}

#[test]
fn gzip_corrupt_and_small_roundtrip() {
    assert_eq!(gzip::crc32(b"123456789"), 0xCBF43926);
    for input in [
        b"".as_slice(),
        b"hello world",
        b"{\"a\":1}\n",
    ] {
        let gz = gzip::gzip(input);
        assert_eq!(gzip::gunzip(&gz).unwrap(), input);
    }
    let gz = gzip::gzip(b"hello world");
    let mut bad = gz.clone();
    let n = bad.len();
    bad[n - 5] ^= 0xFF;
    assert!(gzip::gunzip(&bad).is_err());
    assert!(gzip::gunzip(&gz[..gz.len() - 4]).is_err());
    let mut bad2 = gz.clone();
    bad2[0] = 0;
    assert!(gzip::gunzip(&bad2).is_err());
}

#[test]
fn json_parse_stringify_and_number_boundaries() {
    let v = js_json::parse_json(r#"{"a":1,"b":2,"a":3}"#).unwrap();
    assert_eq!(v.stringify(), r#"{"a":3,"b":2}"#);
    assert_eq!(js_json::parse_json("-0").unwrap().stringify(), "0");
    assert_eq!(
        js_json::parse_json("1e20").unwrap().stringify(),
        "100000000000000000000"
    );
    let s = "a\"b\\c\n\t\r\u{0008}\u{000C}\u{0001}中文😀\u{2028}\u{2029}";
    assert_eq!(
        js_json::stringify_string(s),
        "\"a\\\"b\\\\c\\n\\t\\r\\b\\f\\u0001中文😀\u{2028}\u{2029}\""
    );
}

#[test]
fn meta_invalid_branches_and_row_id_and_token_meta() {
    let ok = r#"{"version":1,"maxId":2,"rows":2,"gzipBytes":257,"savedAt":"x","tokenCount":1,"columnsTag":null,"baseMaxId":2,"baseRows":2,"deltaRows":0}"#;
    assert!(codec::read_meta_str(ok, None).is_some());
    let legacy = r#"{"version":1,"maxId":5,"rows":5,"gzipBytes":20}"#;
    let m = codec::read_meta_str(legacy, None).unwrap();
    assert_eq!((m.base_max_id, m.base_rows, m.delta_rows), (5.0, 5.0, 0.0));
    assert!(codec::read_meta_str(r#"{"version":2,"maxId":1,"rows":1}"#, None).is_none());
    assert!(codec::read_meta_str(r#"{"version":1,"maxId":"5","rows":1}"#, None).is_none());
    assert!(codec::read_meta_str(r#"{"version":1,"maxId":1,"rows":1,"baseRows":1}"#, None).is_none());
    assert!(codec::read_meta_str(r#"{"version":1,"maxId":1,"rows":5,"baseRows":1,"deltaRows":1,"baseMaxId":1}"#, None).is_none());
    assert!(codec::read_meta_str(ok, Some("other")).is_none());

    let r = codec::TickRow::from_raw(r#"{"id":9007199254740992}"#).unwrap();
    assert!(codec::validate_row_id(&r).unwrap_err().0.contains("MAX_SAFE_INTEGER"));
    assert_eq!(codec::validate_row_id(&codec::TickRow::from_raw(r#"{"id":null}"#).unwrap()).unwrap(), 0.0);
    assert_eq!(codec::validate_row_id(&codec::TickRow::from_raw(r#"{"id":"5"}"#).unwrap()).unwrap(), 5.0);
    assert_eq!(codec::validate_row_id(&codec::TickRow::from_raw(r#"{"id":-1}"#).unwrap()).unwrap(), -1.0);
    assert!(codec::validate_row_id(&codec::TickRow::from_raw(r#"{}"#).unwrap()).is_err());

    let payload = js_json::parse_json(
        r#"{"symbol":"FOO","name":"Foo","totalSupply":"1000","creator":"0xC","gradAmtBnb":"20","txHash":"0xT","launchPriceBnb":"1e-8"}"#,
    )
    .unwrap();
    let bt = js_json::JsonValue::String("2026-10-04T22:18:20+00:00".into());
    let meta = codec::token_meta_from_create_payload(
        Some(&js_json::JsonValue::String("fourmeme".into())),
        Some(&payload),
        Some(&bt),
    );
    assert_eq!(
        meta.stringify(),
        r#"{"symbol":"FOO","name":"Foo","platform":"fourmeme","createdAtSec":1791152300,"totalSupply":1000,"creator":"0xC","graduationThresholdBnb":20,"createTxHash":"0xT","launchPriceBnb":null}"#
    );
    let flap = codec::token_meta_from_create_payload(
        Some(&js_json::JsonValue::String("flap".into())),
        Some(&payload),
        None,
    );
    assert_eq!(flap.get("totalSupply").unwrap().as_f64(), Some(1e9));
    assert!(flap.get("createdAtSec").unwrap().is_null());
}

#[test]
fn backtest_ml_model_config_load_and_fail_fast() {
    use richer_backtest::config::parse_backtest_config;
    let path = std::env::temp_dir().join(format!(
        "richer_bt_ml_model_test_{}.json",
        std::process::id()
    ));
    std::fs::write(
        &path,
        r#"{"base_score":0.5,"features":["a"],"trees":[{"nodes":[{"f":-1,"t":0,"l":0,"r":0,"m":0,"v":1.0}]}]}"#,
    )
    .unwrap();
    let escaped = path.to_string_lossy().replace('\\', "\\\\");
    let cfg_json = js_json::parse_json(&format!(
        r#"{{"backtest":{{"startTime":"2026-12-10T00:00:00Z","endTime":"2026-12-10T01:00:00Z"}},"mlModel":{{"path":"{}","name":"toy","version":"v1"}}}}"#,
        escaped
    ))
    .unwrap();
    let cfg = parse_backtest_config(&cfg_json, None, false).unwrap();
    let lm = cfg.ml_model.as_ref().expect("mlModel loaded");
    assert_eq!(lm.config.name.as_deref(), Some("toy"));
    assert_eq!(lm.model.features, vec!["a".to_string()]);

    let bad = js_json::parse_json(
        r#"{"backtest":{"startTime":"2026-12-10T00:00:00Z","endTime":"2026-12-10T01:00:00Z"},"mlModel":{"path":"/definitely/not/here/richer_ml_model.json"}}"#,
    )
    .unwrap();
    let err = parse_backtest_config(&bad, None, false).unwrap_err();
    assert!(err.0.contains("读取失败"), "{}", err.0);
    let plain = js_json::parse_json(
        r#"{"backtest":{"startTime":"2026-12-10T00:00:00Z","endTime":"2026-12-10T01:00:00Z"}}"#,
    )
    .unwrap();
    assert!(parse_backtest_config(&plain, None, false).unwrap().ml_model.is_none());
    let _ = std::fs::remove_file(&path);
}


#[test]
fn backtest_tax_filter_config_parse_and_fail_fast() {
    use richer_backtest::config::parse_backtest_config;
    let ok = js_json::parse_json(
        r#"{"backtest":{"startTime":"2026-12-10T00:00:00Z","endTime":"2026-12-10T01:00:00Z"},"taxFilter":{"maxRoundTripBps":600}}"#,
    )
    .unwrap();
    let cfg = parse_backtest_config(&ok, None, false).unwrap();
    assert_eq!(cfg.tax_filter.unwrap().max_round_trip_bps, 600.0);
    let plain = js_json::parse_json(
        r#"{"backtest":{"startTime":"2026-12-10T00:00:00Z","endTime":"2026-12-10T01:00:00Z"}}"#,
    )
    .unwrap();
    assert!(parse_backtest_config(&plain, None, false).unwrap().tax_filter.is_none());
    let bad = js_json::parse_json(
        r#"{"backtest":{"startTime":"2026-12-10T00:00:00Z","endTime":"2026-12-10T01:00:00Z"},"taxFilter":{"maxRoundTripBps":-1}}"#,
    )
    .unwrap();
    assert!(parse_backtest_config(&bad, None, false).is_err());
}

#[test]
fn backtest_execution_model_config_parse_and_fail_fast() {
    use richer_backtest::config::parse_backtest_config;
    let ok = js_json::parse_json(
        r#"{"backtest":{"startTime":"2026-12-10T00:00:00Z","endTime":"2026-12-10T01:00:00Z"},"executionModel":{"enabled":true,"delayBlocks":2,"buyImpactBps":150,"sellImpactBps":200}}"#,
    )
    .unwrap();
    let cfg = parse_backtest_config(&ok, None, false).unwrap();
    let m = cfg.execution_model.unwrap();
    assert_eq!(m.delay_blocks, 2);
    assert_eq!(m.buy_impact_bps, 150.0);
    assert_eq!(m.sell_impact_bps, 200.0);
    let plain = js_json::parse_json(
        r#"{"backtest":{"startTime":"2026-12-10T00:00:00Z","endTime":"2026-12-10T01:00:00Z"}}"#,
    )
    .unwrap();
    assert!(parse_backtest_config(&plain, None, false)
        .unwrap()
        .execution_model
        .is_none());
    let off = js_json::parse_json(
        r#"{"backtest":{"startTime":"2026-12-10T00:00:00Z","endTime":"2026-12-10T01:00:00Z"},"executionModel":{"enabled":false}}"#,
    )
    .unwrap();
    assert!(parse_backtest_config(&off, None, false)
        .unwrap()
        .execution_model
        .is_none());
    let bad = js_json::parse_json(
        r#"{"backtest":{"startTime":"2026-12-10T00:00:00Z","endTime":"2026-12-10T01:00:00Z"},"executionModel":{"delayBlocks":0}}"#,
    )
    .unwrap();
    assert!(parse_backtest_config(&bad, None, false).is_err());
}
