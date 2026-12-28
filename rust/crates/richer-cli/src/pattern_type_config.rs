//! 点位模式类型（patternType）默认配置加载：`config/pattern-types/default.json` 为单一真相源。

use std::path::{Path, PathBuf};

use serde_json::Value;

pub const DEFAULT_PATTERN_TYPES_REL_PATH: &str = "config/pattern-types/default.json";

/// 生产默认配置路径：优先 `<exe>/../../../config/pattern-types/default.json`
/// （`rust/target/{release,debug}/richer-cli` 布局 → 仓库根；二进制由 cargo 构建），
/// 否则回落相对 cwd 的 `config/pattern-types/default.json`（仓库根启动惯例）。
pub fn default_pattern_types_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let mut root = dir.to_path_buf();
            for _ in 0..3 {
                if !root.pop() {
                    break;
                }
            }
            let cand = root.join(DEFAULT_PATTERN_TYPES_REL_PATH);
            if cand.is_file() {
                return cand;
            }
        }
    }
    PathBuf::from(DEFAULT_PATTERN_TYPES_REL_PATH)
}

/// 由 base 配置路径（缺省 `config/default.json`）推导 `<base 目录>/pattern-types/default.json`。
pub fn pattern_types_path_for_base_config(base_config_path: &str) -> PathBuf {
    let base = Path::new(base_config_path);
    let dir = base.parent().filter(|p| !p.as_os_str().is_empty());
    match dir {
        Some(d) => d.join("pattern-types").join("default.json"),
        None => PathBuf::from("pattern-types/default.json"),
    }
}

/// 读取并解析点位模式配置 JSON；缺失/非法 JSON/非对象 → Err（fail-fast）。
pub fn load_default_pattern_type_config(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取点位模式配置失败 {}: {}", path.display(), e))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| format!("解析点位模式配置失败 {}: {}", path.display(), e))?;
    if !value.is_object() {
        return Err(format!(
            "点位模式配置必须是 JSON 对象: {}",
            path.display()
        ));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_is_derived_from_base_config_dir() {
        assert_eq!(
            pattern_types_path_for_base_config("config/default.json"),
            PathBuf::from("config/pattern-types/default.json")
        );
        assert_eq!(
            pattern_types_path_for_base_config("/opt/app/config/default.json"),
            PathBuf::from("/opt/app/config/pattern-types/default.json")
        );
    }
}
