//! 实验级外部 XGBoost 早期买点模型推理层。
//!
//! 模型信息来自实验配置 `config.mlModel`（`{path, name?, version?, sha256?, enabled?}`）；
//! 模型文件为 custom 扁平 JSON：`{base_score, features[], trees[].nodes[{f,t,l,r,m,v}]}`。
//! `mlEarlyScore` 是合成因子键：引擎/回测在策略评估前调用 [`inject`] 计算并注入；
//! 特征提取规则与 `ml-dataset` 一致：数值因子仅取有限 Number，其它类型/缺失 → NaN；
//! `row_token_type=<t>` 是 tokenType 的 one-hot；`row_tradable_age_sec` /
//! `row_has_tradable_age` 映射到 `tradableAgeSec` 合成因子。

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::Value;

use richer_core::crypto::{hex_encode, sha256};
use richer_core::synthetic::ML_EARLY_SCORE_KEY;

use crate::js_value::{FactorResults, JsValue};

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Node {
    f: i32,
    t: f64,
    l: u32,
    r: u32,
    m: u32,
    v: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Tree {
    nodes: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Model {
    pub base_score: f64,
    pub features: Vec<String>,
    pub trees: Vec<Tree>,
}

/// 实验配置 `config.mlModel` 解析结果（只有路径是功能必需，其余为可追溯元数据）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelConfig {
    pub path: String,
    pub name: Option<String>,
    pub version: Option<String>,
    pub sha256: Option<String>,
}

impl ModelConfig {
    /// 读取模型文件、校验可选 sha256、解析并校验模型结构；任何失败 fail-fast。
    pub fn load(&self) -> Result<LoadedModel, String> {
        let text = std::fs::read_to_string(&self.path)
            .map_err(|e| format!("mlModel 模型文件读取失败 {}: {}", self.path, e))?;
        if let Some(expected) = self.sha256.as_deref() {
            let actual = hex_encode(&sha256(text.as_bytes()));
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(format!(
                    "mlModel 模型文件 sha256 不匹配 {}: 配置={} 实际={}",
                    self.path, expected, actual
                ));
            }
        }
        let model: Model = serde_json::from_str(&text)
            .map_err(|e| format!("mlModel 模型 JSON 解析失败 {}: {}", self.path, e))?;
        model
            .validate()
            .map_err(|e| format!("mlModel 模型结构非法 {}: {}", self.path, e))?;
        Ok(LoadedModel {
            config: self.clone(),
            model,
        })
    }
}

/// 已加载的模型 + 来源配置（实验启动日志/审计用）。
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedModel {
    pub config: ModelConfig,
    pub model: Model,
}

impl LoadedModel {
    pub fn describe(&self) -> String {
        format!(
            "name={} version={} path={} sha256={} base_score={:.6} features={} trees={}",
            self.config.name.as_deref().unwrap_or("-"),
            self.config.version.as_deref().unwrap_or("-"),
            self.config.path,
            self.config.sha256.as_deref().unwrap_or("-"),
            self.model.base_score,
            self.model.features.len(),
            self.model.trees.len(),
        )
    }

    pub fn short_label(&self) -> String {
        let name = self
            .config
            .name
            .as_deref()
            .unwrap_or(self.config.path.as_str());
        match self.config.version.as_deref() {
            Some(v) if !v.is_empty() => format!("{} {}", name, v),
            _ => name.to_string(),
        }
    }
}

fn opt_string(map: &serde_json::Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("mlModel.{key} 必须是字符串")),
    }
}

/// 解析实验配置顶层 `mlModel`（传 `experiment_config.get("mlModel")`）。
/// 缺省/null/`enabled:false` → `None`；启用时要求非空 `path`；未知键/类型错误 fail-fast。
pub fn parse_model_config(raw: Option<&Value>) -> Result<Option<ModelConfig>, String> {
    let obj = match raw {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(m)) => m,
        Some(_) => return Err("mlModel 必须是对象".to_string()),
    };
    const ALLOWED: [&str; 5] = ["enabled", "path", "name", "version", "sha256"];
    if let Some((k, _)) = obj.iter().find(|(k, _)| !ALLOWED.contains(&k.as_str())) {
        return Err(format!(
            "mlModel 未知键 {}（仅支持 {}）",
            k,
            ALLOWED.join("/")
        ));
    }
    let enabled = match obj.get("enabled") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("mlModel.enabled 必须是布尔值".to_string()),
    };
    let path = match obj.get("path") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                return Err("mlModel.path 不能为空".to_string());
            }
            Some(s.clone())
        }
        Some(_) => return Err("mlModel.path 必须是字符串".to_string()),
    };
    let name = opt_string(obj, "name")?.filter(|s| !s.trim().is_empty());
    let version = opt_string(obj, "version")?.filter(|s| !s.trim().is_empty());
    let sha256 = match opt_string(obj, "sha256")? {
        Some(s) => {
            let s = s.trim().to_ascii_lowercase();
            if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("mlModel.sha256 必须是 64 位十六进制，实际 {}", s));
            }
            Some(s)
        }
        None => None,
    };
    if !enabled {
        return Ok(None);
    }
    let path = path.ok_or_else(|| "mlModel 启用时必须提供 path".to_string())?;
    Ok(Some(ModelConfig {
        path,
        name,
        version,
        sha256,
    }))
}

impl Model {
    /// 结构校验：特征非空且不重复、树/节点非空、分支索引合法、内部节点无环。
    pub fn validate(&self) -> Result<(), String> {
        if self.features.is_empty() {
            return Err("features 为空".to_string());
        }
        let mut seen = HashSet::new();
        for f in &self.features {
            if f.is_empty() {
                return Err("features 含空特征名".to_string());
            }
            if !seen.insert(f.as_str()) {
                return Err(format!("features 重复特征名 {}", f));
            }
        }
        if !self.base_score.is_finite() {
            return Err("base_score 非有限数".to_string());
        }
        if self.trees.is_empty() {
            return Err("trees 为空".to_string());
        }
        for (ti, tree) in self.trees.iter().enumerate() {
            if tree.nodes.is_empty() {
                return Err(format!("trees[{ti}] nodes 为空"));
            }
            for (ni, n) in tree.nodes.iter().enumerate() {
                if n.f < -1 {
                    return Err(format!("trees[{ti}].nodes[{ni}] 非法 f={}", n.f));
                }
                if n.f == -1 {
                    if !n.v.is_finite() {
                        return Err(format!("trees[{ti}].nodes[{ni}] 叶子值非有限数"));
                    }
                    continue;
                }
                if n.f as usize >= self.features.len() {
                    return Err(format!(
                        "trees[{ti}].nodes[{ni}] 特征索引 {} 越界（features={}）",
                        n.f,
                        self.features.len()
                    ));
                }
                if !n.t.is_finite() {
                    return Err(format!("trees[{ti}].nodes[{ni}] 阈值非有限数"));
                }
                for (label, idx) in [("l", n.l), ("r", n.r), ("m", n.m)] {
                    if idx as usize >= tree.nodes.len() {
                        return Err(format!(
                            "trees[{ti}].nodes[{ni}].{label}={idx} 越界（nodes={}）",
                            tree.nodes.len()
                        ));
                    }
                }
            }
            // DFS 检测环（三值状态：0=未访问 1=在栈 2=完成）。
            let mut state = vec![0u8; tree.nodes.len()];
            fn dfs(tree: &Tree, idx: usize, state: &mut [u8]) -> Result<(), String> {
                if state[idx] == 1 {
                    return Err("内部节点分支成环".to_string());
                }
                if state[idx] == 2 {
                    return Ok(());
                }
                state[idx] = 1;
                let n = &tree.nodes[idx];
                if n.f >= 0 {
                    for next in [n.l, n.r, n.m] {
                        dfs(tree, next as usize, state)?;
                    }
                }
                state[idx] = 2;
                Ok(())
            }
            dfs(tree, 0, &mut state)?;
        }
        Ok(())
    }
}

fn num_value(fr: &FactorResults, key: &str) -> f64 {
    match fr.get_str(key) {
        Some(JsValue::Number(n)) if n.is_finite() => *n,
        _ => f64::NAN,
    }
}

fn feature_value(fr: &FactorResults, token_type: Option<&str>, feather: &str) -> f64 {
    if let Some(t) = feather.strip_prefix("row_token_type=") {
        return if token_type == Some(t) { 1.0 } else { 0.0 };
    }
    if feather == "row_tradable_age_sec" {
        return num_value(fr, "tradableAgeSec");
    }
    if feather == "row_has_tradable_age" {
        return if num_value(fr, "tradableAgeSec").is_finite() {
            1.0
        } else {
            0.0
        };
    }
    num_value(fr, feather)
}

pub fn score_with_model(model: &Model, fr: &FactorResults) -> f64 {
    let token_type = match fr.get_str("tokenType") {
        Some(JsValue::String(s)) => Some(s.as_str()),
        _ => None,
    };
    let mut vals = Vec::with_capacity(model.features.len());
    for feat in &model.features {
        vals.push(feature_value(fr, token_type, feat));
    }
    let mut sum = model.base_score;
    for tree in &model.trees {
        if tree.nodes.is_empty() {
            continue;
        }
        let mut idx = 0usize;
        let mut steps = 0usize;
        loop {
            let n = &tree.nodes[idx];
            if n.f < 0 {
                sum += n.v;
                break;
            }
            steps += 1;
            if steps > tree.nodes.len() {
                break;
            }
            let fi = n.f as usize;
            let val = vals.get(fi).copied().unwrap_or(f64::NAN);
            let next = if !val.is_finite() {
                n.m
            } else if val < n.t {
                n.l
            } else {
                n.r
            };
            let ni = next as usize;
            if ni >= tree.nodes.len() || ni == idx {
                break;
            }
            idx = ni;
        }
    }
    sum
}

/// 计算并注入 `mlEarlyScore`（保留原因子表全部键）。
pub fn inject(fr: &FactorResults, model: &Model) -> FactorResults {
    let s = score_with_model(model, fr);
    fr.with_extra_numbers([(ML_EARLY_SCORE_KEY, Some(s))])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toy_model_json() -> &'static str {
        r#"{
          "base_score": 0.5,
          "features": ["a", "row_token_type=cold"],
          "trees": [{"nodes": [
            {"f": 0, "t": 10.0, "l": 1, "r": 2, "m": 2, "v": 0.0},
            {"f": -1, "t": 0.0, "l": 0, "r": 0, "m": 0, "v": 1.25},
            {"f": 1, "t": 0.5, "l": 3, "r": 4, "m": 4, "v": 0.0},
            {"f": -1, "t": 0.0, "l": 0, "r": 0, "m": 0, "v": -0.25},
            {"f": -1, "t": 0.0, "l": 0, "r": 0, "m": 0, "v": 0.75}
          ]}]
        }"#
    }

    #[test]
    fn score_parses_tree_and_token_type_and_missing() {
        let m: Model = serde_json::from_str(toy_model_json()).unwrap();
        assert!(m.validate().is_ok());
        let fr = FactorResults::from_object_pairs([
            ("a", JsValue::Number(5.0)),
            ("tokenType", JsValue::String("cold".to_string())),
        ]);
        // a=5 < 10 -> leaf 1.25; base 0.5 => 1.75
        assert!((score_with_model(&m, &fr) - 1.75).abs() < 1e-9);
        let fr2 = FactorResults::from_object_pairs([
            ("a", JsValue::Number(f64::NAN)),
            ("tokenType", JsValue::String("cold".to_string())),
        ]);
        // missing -> node 2 -> one-hot 1 >= 0.5 -> no branch leaf 0.75; base 0.5 => 1.25
        assert!((score_with_model(&m, &fr2) - 1.25).abs() < 1e-9);
    }

    #[test]
    fn inject_preserves_existing_keys_and_sets_score() {
        let m: Model = serde_json::from_str(toy_model_json()).unwrap();
        let fr = FactorResults::from_object_pairs([
            ("a", JsValue::Number(5.0)),
            ("tokenType", JsValue::String("cold".to_string())),
        ]);
        let out = inject(&fr, &m);
        assert!(matches!(out.get_str("a"), Some(JsValue::Number(n)) if (*n - 5.0).abs() < 1e-9));
        assert!(matches!(out.get_str(ML_EARLY_SCORE_KEY), Some(JsValue::Number(n)) if (*n - 1.75).abs() < 1e-9));
    }

    #[test]
    fn config_parse_defaults_and_validation() {
        assert_eq!(parse_model_config(None).unwrap(), None);
        assert_eq!(parse_model_config(Some(&Value::Null)).unwrap(), None);
        assert_eq!(
            parse_model_config(Some(&serde_json::json!({"path": "/x.json", "enabled": false})))
                .unwrap(),
            None
        );
        let cfg = parse_model_config(Some(&serde_json::json!({
            "path": "/tmp/model.json",
            "name": "c200_base",
            "version": "v1",
            "sha256": "A".repeat(64),
        })))
        .unwrap()
        .unwrap();
        assert_eq!(cfg.path, "/tmp/model.json");
        assert_eq!(cfg.name.as_deref(), Some("c200_base"));
        assert_eq!(cfg.version.as_deref(), Some("v1"));
        let a64 = "a".repeat(64);
        assert_eq!(cfg.sha256.as_deref(), Some(a64.as_str()));

        assert!(parse_model_config(Some(&serde_json::json!({"enabled": true}))).is_err());
        assert!(parse_model_config(Some(&serde_json::json!({"path": ""}))).is_err());
        assert!(parse_model_config(Some(&serde_json::json!({"path": "/x", "foo": 1}))).is_err());
        assert!(parse_model_config(Some(&serde_json::json!({"path": "/x", "enabled": 1}))).is_err());
        assert!(parse_model_config(Some(&serde_json::json!({"path": "/x", "sha256": "abc"}))).is_err());
        assert!(parse_model_config(Some(&serde_json::json!("bad"))).is_err());
    }

    #[test]
    fn config_load_checks_file_and_sha256() {
        let path = std::env::temp_dir().join(format!(
            "richer_ml_score_test_{}_{}.json",
            std::process::id(),
            std::thread::current().name().unwrap_or("t").replace("::", "_")
        ));
        let text = toy_model_json();
        std::fs::write(&path, text).unwrap();
        let hash = hex_encode(&sha256(text.as_bytes()));
        let cfg = ModelConfig {
            path: path.to_string_lossy().to_string(),
            name: Some("toy".to_string()),
            version: None,
            sha256: Some(hash),
        };
        let loaded = cfg.load().unwrap();
        assert_eq!(loaded.model.features.len(), 2);
        assert!(loaded.describe().contains("features=2"));
        let bad = ModelConfig {
            sha256: Some("0".repeat(64)),
            ..cfg.clone()
        };
        assert!(bad.load().unwrap_err().contains("sha256"));
        let missing = ModelConfig {
            path: "/definitely/not/here/model.json".to_string(),
            name: None,
            version: None,
            sha256: None,
        };
        assert!(missing.load().unwrap_err().contains("读取失败"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn model_validation_rejects_malformed() {
        let bad: Model = serde_json::from_str(
            r#"{"base_score":0,"features":["a"],"trees":[{"nodes":[
                {"f":1,"t":0,"l":0,"r":0,"m":0,"v":0},
                {"f":-1,"t":0,"l":0,"r":0,"m":0,"v":0}
            ]}]}"#,
        )
        .unwrap();
        assert!(bad.validate().unwrap_err().contains("越界"));
        let cycle: Model = serde_json::from_str(
            r#"{"base_score":0,"features":["a"],"trees":[{"nodes":[
                {"f":0,"t":0,"l":1,"r":0,"m":0,"v":0},
                {"f":0,"t":0,"l":0,"r":1,"m":0,"v":0}
            ]}]}"#,
        )
        .unwrap();
        assert!(cycle.validate().unwrap_err().contains("成环"));
    }
}
