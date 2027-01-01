//! Experiment-level token tax filter (`config.taxFilter`).
//!
//! `"taxFilter": { "maxRoundTripBps": 600 }` excludes tokens whose
//! `taxRoundTripBps` factor is missing / non-numeric / greater than the
//! threshold from trading (fail-closed). Shared by engine (virtual/live),
//! backtest runtime, and ML-dataset collection; training scripts apply the
//! same tax<=600 rule when filtering training rows.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TaxFilterConfig {
    pub max_round_trip_bps: f64,
}

impl TaxFilterConfig {
    /// `None` / non-finite / above threshold => rejected (fail-closed).
    pub fn allows(&self, tax_round_trip_bps: Option<f64>) -> bool {
        matches!(tax_round_trip_bps, Some(v) if v.is_finite() && v <= self.max_round_trip_bps)
    }
}

/// Parse top-level `config.taxFilter`.
/// - absent / null / `enabled:false` => `Ok(None)` (filter off)
/// - object with `maxRoundTripBps` finite >= 0 => `Ok(Some(..))`
/// - unknown keys / wrong types / negative or non-finite threshold => Err
pub fn parse_tax_filter_config(v: Option<&Value>) -> Result<Option<TaxFilterConfig>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(m)) => {
            for k in m.keys() {
                if k != "enabled" && k != "maxRoundTripBps" {
                    return Err(format!("taxFilter 含未知键: {k}"));
                }
            }
            let enabled = match m.get("enabled") {
                None | Some(Value::Null) => true,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err("taxFilter.enabled 必须是布尔值".to_string()),
            };
            if !enabled {
                return Ok(None);
            }
            let raw = m
                .get("maxRoundTripBps")
                .ok_or_else(|| "taxFilter.maxRoundTripBps 必填".to_string())?;
            let n = raw
                .as_f64()
                .filter(|x| x.is_finite())
                .ok_or_else(|| "taxFilter.maxRoundTripBps 必须是有限数字".to_string())?;
            if n < 0.0 {
                return Err("taxFilter.maxRoundTripBps 必须 >= 0".to_string());
            }
            Ok(Some(TaxFilterConfig {
                max_round_trip_bps: n,
            }))
        }
        Some(_) => Err("taxFilter 必须是对象".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_and_allows_semantics() {
        assert!(parse_tax_filter_config(None).unwrap().is_none());
        assert!(parse_tax_filter_config(Some(&json!(null))).unwrap().is_none());
        assert!(parse_tax_filter_config(Some(&json!({"enabled": false}))).unwrap().is_none());
        let f = parse_tax_filter_config(Some(&json!({"maxRoundTripBps": 600})))
            .unwrap()
            .unwrap();
        assert_eq!(f.max_round_trip_bps, 600.0);
        assert!(f.allows(Some(0.0)));
        assert!(f.allows(Some(600.0)));
        assert!(!f.allows(Some(600.0001)));
        assert!(!f.allows(None));
        assert!(!f.allows(Some(f64::NAN)));
        assert!(parse_tax_filter_config(Some(&json!({}))).is_err());
        assert!(parse_tax_filter_config(Some(&json!({"maxRoundTripBps": -1}))).is_err());
        assert!(parse_tax_filter_config(Some(&json!({"maxRoundTripBps": "600"}))).is_err());
        assert!(parse_tax_filter_config(Some(&json!({"maxRoundTripBps": 600, "x": 1}))).is_err());
    }
}
