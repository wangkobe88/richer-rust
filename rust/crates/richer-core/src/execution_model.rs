//! Experiment-level execution price model (`config.executionModel`).
//!
//! Signal evaluation remains at the trigger tick.  When enabled:
//! - Backtest / ML-dataset fills use the first tick of the same token in a
//!   later block (`delayBlocks`, default 1), plus optional explicit adverse
//!   price impact (`buyImpactBps` / `sellImpactBps`).
//! - Virtual/live engine fills apply the configured adverse impact bps to the
//!   virtual signal-tick price (live uses actual on-chain fills unchanged).
//!
//! Absent / null / `enabled: false` => None (legacy same-tick behavior).

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExecutionModelConfig {
    /// Minimum block distance from the trigger tick block (>= 1).
    pub delay_blocks: u32,
    /// Adverse price impact for buys in basis points (fill = raw * (1 + bps/10000)).
    pub buy_impact_bps: f64,
    /// Adverse price impact for sells in basis points (fill = raw * (1 - bps/10000)).
    pub sell_impact_bps: f64,
    /// Use executable fill price as FA buy anchor (profitPercent/peak/drawdown)
    /// instead of signal fire price. Default false (legacy anchor).
    pub anchor_fill_price: bool,
}

impl ExecutionModelConfig {
    pub fn buy_fill_price(&self, raw: f64) -> f64 {
        raw * (1.0 + self.buy_impact_bps / 10_000.0)
    }

    pub fn sell_fill_price(&self, raw: f64) -> f64 {
        raw * (1.0 - self.sell_impact_bps / 10_000.0)
    }

    pub fn fill_price(&self, raw: f64, is_buy: bool) -> f64 {
        if is_buy {
            self.buy_fill_price(raw)
        } else {
            self.sell_fill_price(raw)
        }
    }
}


/// 一笔可用于执行价查表的 tick 价格点（按链上真序排列）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExecutionTickPoint {
    pub block: f64,
    pub price_bnb: f64,
    pub price_usd: Option<f64>,
}

/// 解析可成交价：触发块之后首个满足 `block >= trigger_block + delayBlocks`
/// 的价格点作为原始成交价；无后续点（或 trigger_block 缺失）回落信号价。
/// 最后统一叠加买卖不利冲击 bps。
pub fn resolve_execution_fill(
    points: Option<&[ExecutionTickPoint]>,
    trigger_block: Option<f64>,
    cfg: Option<ExecutionModelConfig>,
    is_buy: bool,
    raw_usd: f64,
    raw_bnb: f64,
) -> (f64, f64) {
    let Some(cfg) = cfg else {
        return (raw_usd, raw_bnb);
    };
    let mut fill_usd = raw_usd;
    let mut fill_bnb = raw_bnb;
    if let (Some(tb), Some(pts)) = (trigger_block.filter(|v| v.is_finite() && *v > 0.0), points) {
        let target = tb + cfg.delay_blocks as f64;
        // 目标成交区块 = trigger_block + delayBlocks。只允许：
        // 1) 目标区块内首笔同 token tick（成交发生在该块内的近似）；
        // 2) 若目标区块内没有同 token tick，则取目标块之前、触发块之后
        //    最后一笔 tick（= 进入目标块时的曲线状态价）；
        // 3) 两者都没有 → 回落触发 tick 价（触发后无新成交，曲线状态未变）。
        // 绝不拿更晚区块的 tick 当成交价（会错误吃到未来行情）。
        let mut lo = 0usize;
        let mut hi = pts.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            let b = pts[mid].block;
            if b.is_finite() && b >= target {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        let chosen: Option<&ExecutionTickPoint> = if let Some(p) = pts.get(lo) {
            if p.block == target && p.block > tb {
                Some(p)
            } else if lo > 0 {
                let prev = &pts[lo - 1];
                if prev.block.is_finite() && prev.block > tb && prev.block < target {
                    Some(prev)
                } else {
                    None
                }
            } else {
                None
            }
        } else if lo > 0 {
            let prev = &pts[lo - 1];
            if prev.block.is_finite() && prev.block > tb && prev.block < target {
                Some(prev)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(p) = chosen {
            if p.price_bnb.is_finite() && p.price_bnb > 0.0 {
                fill_bnb = p.price_bnb;
                fill_usd = match p.price_usd {
                    Some(v) if v.is_finite() && v > 0.0 => v,
                    _ if raw_bnb > 0.0 && raw_usd > 0.0 => {
                        raw_usd * (p.price_bnb / raw_bnb)
                    }
                    _ => raw_usd,
                };
            }
        }
    }
    if fill_usd.is_finite() && fill_usd > 0.0 {
        fill_usd = cfg.fill_price(fill_usd, is_buy);
    }
    if fill_bnb.is_finite() && fill_bnb > 0.0 {
        fill_bnb = cfg.fill_price(fill_bnb, is_buy);
    }
    (fill_usd, fill_bnb)
}


const PRICE_OUTLIER_RATIO: f64 = 1000.0;

/// Rolling price-acceptance filter mirroring FA `accept_price`: once 3 accepted
/// prices exist, reject prices outside 1000x of the median of the last <=5
/// accepted prices. Keeps dust trades FA accepts, drops corrupt spikes/crashes.
#[derive(Debug, Default)]
pub struct ExecutionPriceFilter {
    recent: Vec<f64>,
}

impl ExecutionPriceFilter {
    pub fn new() -> Self {
        Self { recent: Vec::new() }
    }

    pub fn accept(&mut self, price_bnb: f64) -> bool {
        if self.recent.len() >= 3 {
            let mut v = self.recent.clone();
            v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let mid = v[v.len() / 2];
            if mid > 0.0 && (price_bnb > mid * PRICE_OUTLIER_RATIO || price_bnb < mid / PRICE_OUTLIER_RATIO) {
                return false;
            }
        }
        self.recent.push(price_bnb);
        if self.recent.len() > 5 {
            self.recent.remove(0);
        }
        true
    }
}

/// Parse top-level `config.executionModel`.
/// - absent / null / `enabled:false` => `Ok(None)`
/// - object with optional `delayBlocks` (default 1), `buyImpactBps` (default 0),
///   `sellImpactBps` (default 0) => `Ok(Some(..))`
/// - unknown keys / wrong types / out-of-range values => Err
pub fn parse_execution_model_config(
    v: Option<&Value>,
) -> Result<Option<ExecutionModelConfig>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(m)) => {
            for k in m.keys() {
                if k != "enabled"
                    && k != "delayBlocks"
                    && k != "buyImpactBps"
                    && k != "sellImpactBps"
                    && k != "anchorFillPrice"
                {
                    return Err(format!("executionModel 含未知键: {k}"));
                }
            }
            let enabled = match m.get("enabled") {
                None | Some(Value::Null) => true,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err("executionModel.enabled 必须是布尔值".to_string()),
            };
            if !enabled {
                return Ok(None);
            }
            let delay_blocks = match m.get("delayBlocks") {
                None | Some(Value::Null) => 1u32,
                Some(Value::Number(n)) => {
                    let f = n.as_f64().ok_or_else(|| "executionModel.delayBlocks 必须是整数".to_string())?;
                    if !f.is_finite() || f.fract() != 0.0 || f < 1.0 || f > 1000.0 {
                        return Err("executionModel.delayBlocks 必须是 1..=1000 的整数".to_string());
                    }
                    f as u32
                }
                Some(_) => return Err("executionModel.delayBlocks 必须是整数".to_string()),
            };
            let parse_bps = |key: &str| -> Result<f64, String> {
                match m.get(key) {
                    None | Some(Value::Null) => Ok(0.0),
                    Some(Value::Number(n)) => {
                        let f = n.as_f64().ok_or_else(|| format!("executionModel.{key} 必须是有限数字"))?;
                        if !f.is_finite() || f < 0.0 || f >= 10_000.0 {
                            return Err(format!("executionModel.{key} 必须在 [0, 10000) 内"));
                        }
                        Ok(f)
                    }
                    Some(_) => Err(format!("executionModel.{key} 必须是有限数字")),
                }
            };
            let buy_impact_bps = parse_bps("buyImpactBps")?;
            let sell_impact_bps = parse_bps("sellImpactBps")?;
            let anchor_fill_price = match m.get("anchorFillPrice") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err("executionModel.anchorFillPrice 必须是布尔值".to_string()),
            };
            Ok(Some(ExecutionModelConfig {
                delay_blocks,
                buy_impact_bps,
                sell_impact_bps,
                anchor_fill_price,
            }))
        }
        Some(_) => Err("executionModel 必须是对象".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_and_fill_semantics() {
        assert!(parse_execution_model_config(None).unwrap().is_none());
        assert!(parse_execution_model_config(Some(&json!(null))).unwrap().is_none());
        assert!(parse_execution_model_config(Some(&json!({"enabled": false}))).unwrap().is_none());
        let cfg = parse_execution_model_config(Some(&json!({}))).unwrap().unwrap();
        assert_eq!(cfg.delay_blocks, 1);
        assert_eq!(cfg.buy_impact_bps, 0.0);
        assert_eq!(cfg.sell_impact_bps, 0.0);
        let cfg = parse_execution_model_config(Some(&json!({
            "delayBlocks": 2,
            "buyImpactBps": 150.0,
            "sellImpactBps": 200.0
        })))
        .unwrap()
        .unwrap();
        assert_eq!(cfg.delay_blocks, 2);
        assert!((cfg.buy_fill_price(100.0) - 101.5).abs() < 1e-12);
        assert!((cfg.sell_fill_price(100.0) - 98.0).abs() < 1e-12);
        assert!(parse_execution_model_config(Some(&json!({"delayBlocks": 0}))).is_err());
        assert!(parse_execution_model_config(Some(&json!({"delayBlocks": 1.5}))).is_err());
        assert!(parse_execution_model_config(Some(&json!({"buyImpactBps": -1}))).is_err());
        assert!(parse_execution_model_config(Some(&json!({"sellImpactBps": 10000}))).is_err());
        assert!(parse_execution_model_config(Some(&json!({"x": 1}))).is_err());
        assert!(parse_execution_model_config(Some(&json!({"anchorFillPrice": true})))
            .unwrap()
            .unwrap()
            .anchor_fill_price);
        assert!(parse_execution_model_config(Some(&json!({"anchorFillPrice": "yes"}))).is_err());
        assert!(parse_execution_model_config(Some(&json!("yes"))).is_err());
    }

    #[test]
    fn resolve_next_block_fill_and_impact() {
        let cfg = ExecutionModelConfig {
            delay_blocks: 1,
            buy_impact_bps: 100.0,
            sell_impact_bps: 100.0,
            anchor_fill_price: false,
        };
        let pts = vec![
            ExecutionTickPoint { block: 100.0, price_bnb: 1.0, price_usd: Some(10.0) },
            ExecutionTickPoint { block: 100.0, price_bnb: 2.0, price_usd: Some(20.0) },
            ExecutionTickPoint { block: 101.0, price_bnb: 3.0, price_usd: Some(30.0) },
            ExecutionTickPoint { block: 102.0, price_bnb: 4.0, price_usd: None },
        ];
        // same block ignored; first tick of next block selected; buy impact +1%
        let (usd, bnb) = resolve_execution_fill(Some(&pts), Some(100.0), Some(cfg), true, 10.0, 1.0);
        assert!((usd - 30.3).abs() < 1e-9);
        assert!((bnb - 3.03).abs() < 1e-9);
        // delayBlocks=2 selects block 102, usd derived from bnb ratio; sell impact -1%
        let cfg2 = ExecutionModelConfig { delay_blocks: 2, ..cfg };
        let (usd, bnb) = resolve_execution_fill(Some(&pts), Some(100.0), Some(cfg2), false, 10.0, 1.0);
        assert!((usd - 39.6).abs() < 1e-9);
        assert!((bnb - 3.96).abs() < 1e-9);
        // no later point -> fallback raw + impact
        let (usd, _) = resolve_execution_fill(Some(&pts), Some(102.0), Some(cfg), true, 10.0, 1.0);
        assert!((usd - 10.1).abs() < 1e-9);
        // cfg absent -> unchanged
        let (usd, bnb) = resolve_execution_fill(Some(&pts), Some(100.0), None, true, 10.0, 1.0);
        assert_eq!((usd, bnb), (10.0, 1.0));
        // gap: next tick is in block 106, target is 101 -> must NOT use future block 106;
        // no tick in 101 -> fallback trigger price + impact
        let gap_pts = vec![
            ExecutionTickPoint { block: 100.0, price_bnb: 1.0, price_usd: Some(10.0) },
            ExecutionTickPoint { block: 106.0, price_bnb: 99.0, price_usd: Some(990.0) },
        ];
        let (usd, bnb) =
            resolve_execution_fill(Some(&gap_pts), Some(100.0), Some(cfg), true, 10.0, 1.0);
        assert!((usd - 10.1).abs() < 1e-9);
        assert!((bnb - 1.01).abs() < 1e-9);
        // delayBlocks=2 target=102: tick at 101 updates curve state; no tick at 102 ->
        // use last tick before target (block 101)
        let gap2 = vec![
            ExecutionTickPoint { block: 100.0, price_bnb: 1.0, price_usd: Some(10.0) },
            ExecutionTickPoint { block: 101.0, price_bnb: 3.0, price_usd: Some(30.0) },
            ExecutionTickPoint { block: 106.0, price_bnb: 99.0, price_usd: Some(990.0) },
        ];
        let (usd, _) =
            resolve_execution_fill(Some(&gap2), Some(100.0), Some(cfg2), true, 10.0, 1.0);
        assert!((usd - 30.3).abs() < 1e-9);
    }

    #[test]
    fn price_filter_matches_fa_dynamic_outlier_semantics() {
        let mut f = ExecutionPriceFilter::new();
        assert!(f.accept(2.0e-8));
        assert!(f.accept(2.1e-8));
        assert!(f.accept(1.9e-8));
        // corrupt tiny price (~1e-47) rejected like FA accept_price
        assert!(!f.accept(6.1e-47));
        // dust-priced but within ratio accepted like FA (FA updates price on dust)
        assert!(f.accept(0.5e-8));
        assert!(f.accept(2.0e-8));
    }
}
