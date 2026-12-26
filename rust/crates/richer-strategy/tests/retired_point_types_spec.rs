//! 退役 15 个旧 pointType（墓碑兼容语义，零 DB 零网络）。
//!
//! 注册表只剩 14 类（含 normal）；旧实验/旧策略包残留的退役绑定按停用兼容：
//! - `active_lookup` 对退役 id 恒 false
//! - `resolve_point_type_override_for` / `card_quota` 忽略退役键（不报未知）
//! - `assert_leg_point_type_bindings_for` 容忍退役绑定（模块启用时仍返回绑定，由组装期过滤）
//! - 非退役未知 id 仍报错

use richer_strategy::strategy::*;
use richer_strategy::JsVal;

fn js(text: &str) -> JsVal {
    serde_json::from_str::<JsVal>(text).expect("test json must parse")
}

#[test]
fn registry_excludes_all_retired_ids() {
    assert_eq!(RETIRED_POINT_TYPE_IDS.len(), 15);
    let ids = point_type_ids();
    assert_eq!(ids.len(), 14);
    assert_eq!(ids.last().map(String::as_str), Some("normal"));
    for retired in RETIRED_POINT_TYPE_IDS {
        assert!(is_retired_point_type(retired), "{retired}");
        assert!(!ids.iter().any(|k| k == retired), "{retired} 不应在注册表内");
    }
    assert!(!is_retired_point_type("normal"));
    assert!(!is_retired_point_type("market_maker_regular_pit"));
}

#[test]
fn active_lookup_treats_retired_as_disabled() {
    let active = effective_point_type_active(None);
    for retired in RETIRED_POINT_TYPE_IDS {
        // 即使 override 表里残留 true，寄存器外退役 id 也恒 false
        let mut with_legacy = active.clone();
        with_legacy.insert(retired.to_string(), JsVal::Bool(true));
        assert_eq!(active_lookup(&with_legacy, retired), Some(false), "{retired}");
    }
    assert_eq!(active_lookup(&active, "normal"), Some(true));
    assert_eq!(active_lookup(&active, "不存在的类型"), None);
}

#[test]
fn override_ignores_retired_keys_and_still_rejects_unknown() {
    let mut active = String::from("{");
    for (i, retired) in RETIRED_POINT_TYPE_IDS.iter().enumerate() {
        if i > 0 {
            active.push(',');
        }
        active.push_str(&format!("\"{retired}\":true"));
    }
    active.push_str(",\"normal\":true,\"high_hold_retail\":false}");
    let cfg = js(&format!(
        "{{\"active\":{active},\"cardQuota\":{{\"downtrend_recovery_reentry\":0.5,\"high_hold_retail\":0.25}}}}"
    ));
    let out = resolve_point_type_override(&cfg).expect("退役键应被忽略").expect("Some");
    for retired in RETIRED_POINT_TYPE_IDS {
        assert!(out.get(retired).is_none(), "{retired} 不应进入归一化覆盖表");
    }
    assert_eq!(out.entries().len(), 2);
    assert_eq!(out.get("normal"), Some(&JsVal::Bool(true)));
    assert_eq!(out.get("high_hold_retail"), Some(&JsVal::Bool(false)));

    let bad = js("{\"active\":{\"normal\":true,\"no_such_type\":true}}");
    let err = resolve_point_type_override(&bad).expect_err("非退役未知类型仍应报错");
    assert!(err.contains("no_such_type"), "{err}");
}

#[test]
fn leg_binding_tolerates_retired_id() {
    let buy_legs = js(
        "[{\"priority\":21,\"pointType\":\"downtrend_recovery_reentry\",\"condition\":\"tokenAgeSec >= 15\"}]",
    );
    let bindings = assert_leg_point_type_bindings(&buy_legs, true)
        .expect("退役绑定应兼容（不判非法）");
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].point_type, "downtrend_recovery_reentry");

    // normal 仍非法
    let normal_leg = js("[{\"priority\":1,\"pointType\":\"normal\"}]");
    assert!(assert_leg_point_type_bindings(&normal_leg, true).is_err());
    // 非退役未知 id 仍非法
    let unknown_leg = js("[{\"priority\":1,\"pointType\":\"no_such_type\"}]");
    assert!(assert_leg_point_type_bindings(&unknown_leg, true).is_err());
}
