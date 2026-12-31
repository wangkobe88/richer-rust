//! Baseline constants and factor key-set providers (single source for validation).

use crate::js_value::FactorKeySet;

include!("constants_generated.rs");

/// `SELL_DEBOUNCE_KEYS` export (order = error/display/normalization order).
pub const SELL_DEBOUNCE_KEYS: &[&str] = &["debounceMs", "minTicks", "maxWaitMs"];

/// `SELL_PASS_GATE_IDS` export (`sell-gate-layer.js`).
pub const SELL_PASS_GATE_IDS: &[&str] = &["weak_zhuang"];

/// Rust-only 税率因子键（与 `richer_fa::TAX_FACTOR_KEYS` 同步；条件可用，
/// 不进 JS 490 键 probe/对拍宇宙）。
pub const TAX_FACTOR_KEYS: [&str; 5] = [
    "buyTaxBps",
    "sellTaxBps",
    "taxRoundTripBps",
    "isTaxToken",
    "protocolFeeBps",
];

pub fn fa_baseline_key_set() -> FactorKeySet {
    let mut set = FactorKeySet::from_strings(FA_BASELINE_FACTOR_IDS.iter().copied());
    for k in TAX_FACTOR_KEYS {
        set.insert_str(k);
    }
    set
}

pub fn pre_buy_baseline_key_set() -> FactorKeySet {
    FactorKeySet::from_strings(PRE_BUY_CONDITION_FACTOR_KEYS.iter().copied())
}

pub fn gmgn_baseline_key_set() -> FactorKeySet {
    FactorKeySet::from_strings(GMGN_CONDITION_FACTOR_KEYS.iter().copied())
}

/// `FactorBuilder.getAvailableFactorIds()` semantics: hardcoded 59 ∪ FA keys.
pub fn get_available_factor_ids_from(fa_keys: &FactorKeySet) -> FactorKeySet {
    let mut out = fa_keys.clone();
    for k in HARDCODED_AVAILABLE_FACTOR_IDS {
        out.insert_str(k);
    }
    // 外部模型推理合成键（条件串可引用；值由引擎评估前注入，未加载模型时 null）
    out.insert_str(richer_core::synthetic::ML_EARLY_SCORE_KEY);
    out
}

/// Baseline `FactorBuilder.getAvailableFactorIds()` (490 keys).
pub fn get_available_factor_ids() -> FactorKeySet {
    get_available_factor_ids_from(&fa_baseline_key_set())
}

/// Full three-set bundle required by `validate_legs` / `validate_pack` (non-optional per Q27).
#[derive(Debug, Clone)]
pub struct FactorKeySets {
    pub fa: FactorKeySet,
    pub pre_buy: FactorKeySet,
    pub gmgn: FactorKeySet,
}

impl FactorKeySets {
    pub fn baseline() -> Self {
        Self {
            fa: get_available_factor_ids(),
            pre_buy: pre_buy_baseline_key_set(),
            gmgn: gmgn_baseline_key_set(),
        }
    }

    pub fn from_fa(fa: FactorKeySet) -> Self {
        Self {
            fa,
            pre_buy: pre_buy_baseline_key_set(),
            gmgn: gmgn_baseline_key_set(),
        }
    }
}

impl Default for FactorKeySets {
    fn default() -> Self {
        Self::baseline()
    }
}
