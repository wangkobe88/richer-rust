//! Legacy FA entry-premise state trait (pointType premise 机制已删除；仅保留
//! FA 状态读写接口与 `entryPremiseFailed` 因子契约，不再有任何 premise 武装路径)。

use richer_fa::types::{EntryPremise, PremiseArg};

pub const PREMISE_FAIL_FACTOR: &str = "entryPremiseFailed";

/// `isPremiseFailLeg(leg)`: condition / conditionText contains `entryPremiseFailed`.
pub fn is_premise_fail_leg(condition: Option<&str>, condition_text: Option<&str>) -> bool {
    let text = condition.filter(|s| !s.is_empty()).or(condition_text).unwrap_or("");
    text.contains(PREMISE_FAIL_FACTOR)
}

/// FA per-token premise state surface (implemented by `richer_fa::FactorAggregator`).
pub trait PremiseState {
    fn get_entry_premise(&self, token: &str) -> Option<EntryPremise>;
    fn set_entry_premise(&mut self, token: &str, arg: PremiseArg) -> bool;
    fn mark_entry_premise_checking(&mut self, token: &str) -> bool;
    fn release_entry_premise_checking(&mut self, token: &str);
    fn confirm_entry_premise(&mut self, token: &str, at_ms: Option<f64>) -> bool;
    fn mark_entry_premise_failed(&mut self, token: &str) -> bool;
    fn revert_entry_anchors(&mut self, token: &str) -> bool;
}

impl PremiseState for richer_fa::FactorAggregator {
    fn get_entry_premise(&self, token: &str) -> Option<EntryPremise> {
        self.get_entry_premise(token)
    }
    fn set_entry_premise(&mut self, token: &str, arg: PremiseArg) -> bool {
        self.set_entry_premise(token, arg)
    }
    fn mark_entry_premise_checking(&mut self, token: &str) -> bool {
        self.mark_entry_premise_checking(token)
    }
    fn release_entry_premise_checking(&mut self, token: &str) {
        self.release_entry_premise_checking(token)
    }
    fn confirm_entry_premise(&mut self, token: &str, at_ms: Option<f64>) -> bool {
        self.confirm_entry_premise(token, at_ms)
    }
    fn mark_entry_premise_failed(&mut self, token: &str) -> bool {
        self.mark_entry_premise_failed(token)
    }
    fn revert_entry_anchors(&mut self, token: &str) -> bool {
        self.revert_entry_anchors(token)
    }
}
