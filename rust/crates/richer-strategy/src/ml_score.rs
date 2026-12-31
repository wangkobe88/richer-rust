//! 外部 XGBoost 早期买点模型的轻量推理层。
//!
//! 模型文件由环境变量 `ML_EARLY_MODEL_PATH` 指定（custom 扁平 JSON：
//! `{base_score, features[], trees[].nodes[{f,t,l,r,m,v}]}`）；未设置或解析失败时
//! `inject` 返回 None（不改变因子表，条件里的 `mlEarlyScore` 为 null → fail-closed）。
//! 特征提取规则与 `ml-dataset` 一致：数值因子仅取有限 Number，其它类型/缺失 → NaN；
//! `row_token_type=<t>` 是 tokenType 的 one-hot；`row_tradable_age_sec` /
//! `row_has_tradable_age` 映射到 `tradableAgeSec` 合成因子。

use std::sync::OnceLock;

use serde::Deserialize;

use crate::js_value::{FactorResults, JsValue};
use richer_core::synthetic::ML_EARLY_SCORE_KEY;

#[derive(Debug, Clone, Deserialize)]
struct Node {
    f: i32,
    t: f64,
    l: u32,
    r: u32,
    m: u32,
    v: f64,
}

#[derive(Debug, Clone, Deserialize)]
struct Tree {
    nodes: Vec<Node>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Model {
    pub base_score: f64,
    pub features: Vec<String>,
    pub trees: Vec<Tree>,
}

static MODEL: OnceLock<Option<Model>> = OnceLock::new();

fn load_model() -> Option<Model> {
    let path = std::env::var("ML_EARLY_MODEL_PATH").ok()?;
    if path.trim().is_empty() {
        return None;
    }
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Model>(&text) {
            Ok(m) => Some(m),
            Err(e) => {
                eprintln!("[ml_score] 模型解析失败 {}: {}", path, e);
                None
            }
        },
        Err(e) => {
            eprintln!("[ml_score] 模型读取失败 {}: {}", path, e);
            None
        }
    }
}

pub fn model() -> Option<&'static Model> {
    MODEL.get_or_init(load_model).as_ref()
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
        return if num_value(fr, "tradableAgeSec").is_finite() { 1.0 } else { 0.0 };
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
        loop {
            let n = &tree.nodes[idx];
            if n.f < 0 {
                sum += n.v;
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

pub fn score(fr: &FactorResults) -> Option<f64> {
    let m = model()?;
    Some(score_with_model(m, fr))
}

/// 计算并注入 `mlEarlyScore`（返回 None 表示未加载模型 / 不做修改）。
pub fn inject(fr: &FactorResults) -> Option<FactorResults> {
    let s = score(fr)?;
    Some(fr.with_extra_numbers([(ML_EARLY_SCORE_KEY, Some(s))]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_parses_tree_and_token_type_and_missing() {
        let json = r#"{
          "base_score": 0.5,
          "features": ["a", "row_token_type=cold"],
          "trees": [{"nodes": [
            {"f": 0, "t": 10.0, "l": 1, "r": 2, "m": 2, "v": 0.0},
            {"f": -1, "t": 0.0, "l": 0, "r": 0, "m": 0, "v": 1.25},
            {"f": 1, "t": 0.5, "l": 3, "r": 4, "m": 4, "v": 0.0},
            {"f": -1, "t": 0.0, "l": 0, "r": 0, "m": 0, "v": -0.25},
            {"f": -1, "t": 0.0, "l": 0, "r": 0, "m": 0, "v": 0.75}
          ]}]
        }"#;
        let m: Model = serde_json::from_str(json).unwrap();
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
}
