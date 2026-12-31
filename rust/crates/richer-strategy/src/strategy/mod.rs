//! M1-T2: `StrategyEngine` load / validate / leg assembly + strategy-library validation.
//!
//! Semantic spec: `docs/rust-migration/specs/richer-strategy/strategy-engine-legs.md`
//! JS source: `src/strategies/StrategyEngine.js`, `src/web/services/StrategyLibraryService.js`.

pub mod clone_config;
pub mod constants;
pub mod engine;
pub mod error;
pub mod leg;
pub mod normalize;
pub mod pack;
pub mod pattern_type;
pub mod priority;
pub mod sell_debounce_migration;
pub mod token_lifecycle;
pub mod validate;
pub mod value;

pub use constants::{
    FactorKeySets, SELL_DEBOUNCE_KEYS, SELL_PASS_GATE_IDS, get_available_factor_ids,
    get_available_factor_ids_from, fa_baseline_key_set, TAX_FACTOR_KEYS, pre_buy_baseline_key_set,
    gmgn_baseline_key_set, FA_BASELINE_FACTOR_IDS, HARDCODED_AVAILABLE_FACTOR_IDS,
    PRE_BUY_CONDITION_FACTOR_KEYS, GMGN_CONDITION_FACTOR_KEYS,
};
pub use engine::{EvalOptions, LogSink, StrategyEngine};
pub use error::StrategyError;
pub use leg::{
    strategies_to_fixture_json, status_summary_to_json, strategy_status_to_json, Strategy,
    STRATEGY_KEYS, STRATEGY_KEY_COUNT,
};
pub use normalize::{
    normalize_cards, normalize_sell_debounce, normalize_sell_kind,
    normalize_sell_leg_debounce, normalize_signal_gate, Cards, NormalizeResult,
    SellDebounceParams, SellDebounceSection, SellKind, SellKindNormalized,
    SellLegDebounceResult, SignalGate,
};
pub use pack::{
    apply_strategy_resolved_writeback, build_strategy_config_without_pack, resolve_strategy_pack,
    ConfigUpdateOutcome, PackResolveDeps, PackRow, ResolvedStrategyPack, WritebackOutcome,
};
pub use priority::sort_permutation_by_priority;
pub use validate::{
    validate_burst_cooldown_section, validate_legs, validate_legs_value, validate_pack,
    ValidationOutcome,
};
pub use value::{
    is_js_integer, is_js_integer_value, js_lt, js_lte, js_priority_compare as js_priority_compare_val,
    js_to_string_val, number_to_fixture_json, JsVal, OrderedMap,
};
