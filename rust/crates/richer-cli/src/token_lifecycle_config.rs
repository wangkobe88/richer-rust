//! 运行时 tokenLifecycle 配置加载：类别定义单一真相源
//! `config/token-lifecycle/default.json`（实验 config.tokenLifecycle 只作开关，
//! 内嵌 classes 一律忽略——防止 clone 链把旧实验类别一路带下去）。

use std::path::{Path, PathBuf};

use richer_strategy::strategy::token_lifecycle::{
    experiment_token_lifecycle_enabled, resolve_runtime_token_lifecycle,
};
use serde_json::Value;

/// 默认分类配置文件相对仓库根的路径。
pub const DEFAULT_TOKEN_LIFECYCLE_REL_PATH: &str = "config/token-lifecycle/default.json";

/// 由 base 配置路径（缺省 `config/default.json`）推导 `token-lifecycle/default.json`
/// 同级路径：`<base 目录>/token-lifecycle/default.json`。
pub fn token_lifecycle_path_for_base_config(base_config_path: &str) -> PathBuf {
    let base = Path::new(base_config_path);
    let dir = base.parent().filter(|p| !p.as_os_str().is_empty());
    match dir {
        Some(d) => d.join("token-lifecycle").join("default.json"),
        None => PathBuf::from("token-lifecycle/default.json"),
    }
}

/// 读取并解析默认分类配置 JSON；缺失/非法 JSON/非对象 → Err（fail-fast）。
pub fn load_default_token_lifecycle_config(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取 tokenLifecycle 默认配置失败 {}: {}", path.display(), e))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| format!("解析 tokenLifecycle 默认配置失败 {}: {}", path.display(), e))?;
    if !value.is_object() {
        return Err(format!(
            "tokenLifecycle 默认配置必须是 JSON 对象: {}",
            path.display()
        ));
    }
    Ok(value)
}

/// 按实验 config 开关解析运行期生效的 tokenLifecycle 配置：
/// - 实验 config.tokenLifecycle 缺失/null/false/`{enabled:false}` → 关闭（返回 Null，不读文件）；
/// - 开启 → 从 `default_path` 读默认配置作为类别定义（实验内嵌 classes 忽略）。
pub fn resolve_runtime_token_lifecycle_from_file(
    experiment_config: &Value,
    default_path: &Path,
) -> Result<Value, String> {
    if !experiment_token_lifecycle_enabled(experiment_config)? {
        return Ok(Value::Null);
    }
    let default_cfg = load_default_token_lifecycle_config(default_path)?;
    resolve_runtime_token_lifecycle(experiment_config, Some(&default_cfg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_file(name: &str, body: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "richer-tlc-{}-{}-{}",
            std::process::id(),
            name,
            name.len()
        ));
        std::fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn path_is_derived_from_base_config_dir() {
        assert_eq!(
            token_lifecycle_path_for_base_config("config/default.json"),
            PathBuf::from("config/token-lifecycle/default.json")
        );
        assert_eq!(
            token_lifecycle_path_for_base_config("/opt/app/config/default.json"),
            PathBuf::from("/opt/app/config/token-lifecycle/default.json")
        );
        assert_eq!(
            token_lifecycle_path_for_base_config("default.json"),
            PathBuf::from("token-lifecycle/default.json")
        );
    }

    #[test]
    fn disabled_experiment_returns_null_without_reading_file() {
        let missing = std::env::temp_dir().join("richer-tlc-definitely-missing.json");
        for cfg in [
            json!({}),
            json!({"tokenLifecycle": null}),
            json!({"tokenLifecycle": false}),
            json!({"tokenLifecycle": {"enabled": false, "classes": [{"id": "x"}]}}),
        ] {
            let resolved = resolve_runtime_token_lifecycle_from_file(&cfg, &missing).unwrap();
            assert_eq!(resolved, Value::Null);
        }
    }

    #[test]
    fn enabled_experiment_reads_default_file_and_ignores_embedded_classes() {
        let path = temp_file(
            "ok",
            r#"{"version":1,"fallback":"other","classes":[{"id":"cold"}]}"#,
        );
        let cfg = json!({
            "tokenLifecycle": {
                "classes": [{"id": "zhuang_self_play"}],
                "minTradableAgeSec": 12
            }
        });
        let resolved = resolve_runtime_token_lifecycle_from_file(&cfg, &path).unwrap();
        assert_eq!(resolved["classes"][0]["id"], "cold");
        assert!(resolved.get("minTradableAgeSec").is_none());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn enabled_experiment_fails_fast_on_missing_or_malformed_file() {
        let cfg = json!({"tokenLifecycle": {"classes": []}});
        let missing = std::env::temp_dir().join("richer-tlc-missing-2.json");
        assert!(resolve_runtime_token_lifecycle_from_file(&cfg, &missing).is_err());
        let bad = temp_file("bad", "{not json");
        assert!(resolve_runtime_token_lifecycle_from_file(&cfg, &bad).is_err());
        let arr = temp_file("arr", "[]");
        assert!(resolve_runtime_token_lifecycle_from_file(&cfg, &arr).is_err());
        let _ = std::fs::remove_file(bad);
        let _ = std::fs::remove_file(arr);
    }
}
