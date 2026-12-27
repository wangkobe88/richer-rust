//! richer-analysis — sell gate layer / sell-side analysis helpers /
//! token classifier / wallet profiles / TPA profile library.
//!
//! Pure functions; clock/DB/builder/scorer are injected via traits in
//! `tpa_io`. No DB/network/system-clock in pure paths.

pub const CRATE_NAME: &str = "richer-analysis";

pub mod case_collection;
pub mod copy_scan;
pub mod engine_contract;
pub mod factor_sell_filter;
pub mod jstime;
pub mod jsutil;
pub mod participant_profile;
pub mod roster;
pub mod sell_gate_layer;
pub mod sell_side;
pub mod strategy_library;
pub mod token_classifier;
pub mod tpa_conviction;
pub mod tpa_gate;
pub mod tpa_io;
pub mod tpa_service;
pub mod v8_sort;
pub mod wallet;
