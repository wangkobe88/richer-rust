//! Lifecycle / query / build façade APIs (`registerToken`, `_perTokenLaunch`,
//! `setLaunchPriceBnb`, `noteGraduation`, `pruneStaleTokens`, `preFilter`,
//! `buildFactorMap`, `getFactorKeys`, snapshot encoding).

use indexmap::IndexSet;
use richer_core::jsnum;
use serde_json::{Map, Value};

use crate::encode::{encode_state_field, is_allowed_state_field};
use crate::factor_map::{build_factor_map_inner, merge_gradual_keys};
use crate::flap_p0::fit_flap_p0_with_cache;
use crate::prefilter::{in_any_range, AgeRange};
use crate::state::TokenState;
use crate::types::{
    FaError, FactorMap, FlapFitTick, TimeMs, TokenInfo, TradedBlockPrice,
};
use crate::util::{js_max2, js_truthy_f64, js_truthy_str};
use crate::FactorAggregator;

fn truthy_or_zero_f64(v: TimeMs) -> f64 {
    if js_truthy_f64(v) {
        v
    } else {
        0.0
    }
}

impl FactorAggregator {
    /// JS `registerToken(tokenAddress, info)`.
    pub fn register_token(&mut self, token_address: &str, info: &TokenInfo, now_ms: TimeMs) {
        if token_address.is_empty() {
            return;
        }
        if !self.states.contains_key(token_address) {
            let created = match info.created_at_ms {
                Some(v) if js_truthy_f64(v) => v,
                _ => now_ms,
            };
            self.states.insert(
                token_address.to_string(),
                TokenState::new(token_address.to_string(), created),
            );
        }
        // Cross-prune chain reattachment (JS L1600–1608).
        let saved_chain = self.traded_block_chains_by_token.get(token_address).cloned();
        if let Some(saved) = saved_chain {
            let count = self
                .traded_block_counts_by_token
                .get(token_address)
                .copied()
                .unwrap_or(0);
            if let Some(state) = self.states.get_mut(token_address) {
                state._traded_block_prices = saved;
                state._traded_block_count = count;
                state.traded_chain_attached = true;
            }
        } else {
            let (chain, count) = match self.states.get(token_address) {
                Some(s) => (s._traded_block_prices.clone(), s._traded_block_count),
                None => (Vec::new(), 0),
            };
            self.traded_block_chains_by_token
                .insert(token_address.to_string(), chain);
            self.traded_block_counts_by_token
                .insert(token_address.to_string(), count);
            if let Some(state) = self.states.get_mut(token_address) {
                state.traded_chain_attached = true;
            }
        }

        let state = match self.states.get_mut(token_address) {
            Some(s) => s,
            None => return,
        };
        state.registered = true;
        if let Some(c) = info.created_at_ms {
            if js_truthy_f64(c) && c < state.created_at_ms {
                state.created_at_ms = c;
            }
        }
        if let Some(ts) = info.total_supply {
            if ts > 0.0 {
                state.total_supply = ts;
            }
        }
        if let Some(v) = info.name.as_ref() {
            if !v.is_empty() {
                state.name = Some(v.clone());
            }
        }
        if let Some(v) = info.symbol.as_ref() {
            if !v.is_empty() {
                state.symbol = Some(v.clone());
            }
        }
        if let Some(v) = info.creator_address.as_ref() {
            if !v.is_empty() {
                state.creator_address = Some(v.clone());
            }
        }
        if let Some(v) = info.create_tx_hash.as_ref() {
            let has_create = js_truthy_str(state.create_tx_hash.as_ref()).is_some();
            if !v.is_empty() && !has_create {
                state.create_tx_hash = Some(v.clone());
            }
        }
        if let Some(v) = info.creator_address.as_ref() {
            if !v.is_empty() {
                state._dev_wallets.insert(v.to_lowercase());
            }
        }
        if let Some(v) = info.platform.as_ref() {
            if !v.is_empty() {
                state.platform = Some(v.clone());
            }
        }
        if let Some(p) = info.launch_price_bnb {
            if p > 0.0 && !(state.launch_price_bnb > 0.0) {
                state.launch_price_bnb = p;
            }
        }
        if state.graduation_threshold_bnb.is_none() {
            if let Some(g) = info.graduation_threshold_bnb {
                if g > 0.0 {
                    state.graduation_threshold_bnb = Some(g);
                }
            }
        }
        self.stats.tokens_registered += 1;
    }

    pub fn get_tracked_tokens(&self) -> Vec<String> {
        self.states.keys().cloned().collect()
    }

    pub fn get_token_state(&self, token: &str) -> Option<&TokenState> {
        self.states.get(token)
    }

    pub fn get_token_state_mut(&mut self, token: &str) -> Option<&mut TokenState> {
        self.states.get_mut(token)
    }

    /// 当前代币的 RSI/量能/背离因子快照（合成因子，不进入全量因子表）。
    /// 同时按当前持仓填充 `reboundFromBuyLowPct`（自买入后最低价上行幅度 %），
    /// 并按 `_rel_price_trend` 摆动结构填充 `nearestFallLegMaxDrop3sPct`（买入点位
    /// 最邻近的下跌腿内 3 秒最大跌幅 %）。
    pub fn rsi_factors(&self, token: &str) -> Option<richer_core::rsi::RsiFactorSnapshot> {
        let shared_guard = crate::lock_shared(&self.shared);
        self.states.get(token).map(|s| {
            let mut snap = s.rsi.snapshot();
            let pos = match s._last_position_key.as_deref() {
                Some(k) if !k.is_empty() => s._positions.get(k),
                _ => None,
            };
            if let Some(pos) = pos {
                let low = pos.lowest_price_since_buy_bnb.cmp_num();
                let cur = crate::util::js_or_zero(s.current_price_bnb);
                if low > 0.0 && cur > 0.0 {
                    snap.rebound_from_buy_low_pct = Some((cur - low) / low * 100.0);
                }
            }
            snap.nearest_fall_leg_max_drop3s_pct =
                crate::trend_cognition::nearest_fall_leg_max_drop3s_pct_from_state(s);
            snap.recent_famous_sell_30s_bnb = s
                .last_tick_at
                .map(|now| crate::famous::famous_sell_window_bnb_30s(s, now));
            snap.token_age_at_highest_price_sec = if s.created_at_ms_null {
                None
            } else {
                richer_core::synthetic::token_age_at_highest_price_sec(
                    Some(s.created_at_ms),
                    s.highest_price_at,
                )
            };
            snap.post_peak_buy_share_pct = richer_core::synthetic::post_peak_buy_share_pct(
                Some(s._post_peak_buy_bnb),
                Some(s._post_peak_total_bnb),
            );
            snap.post_peak_buy_intensity_pct =
                crate::post_peak::post_peak_buy_intensity_pct_of(
                    Some(&s._sec_vol),
                    Some(&s._sec_buy_vol),
                );
            // max5sDropPct：有可靠价 tick 才输出（无 → None 裸比较 fail-closed）。
            snap.max5s_drop_pct = if s._rel_price_trend.is_empty() {
                None
            } else {
                Some(crate::util::round_fixed(s._max5s_drop_pct, 2))
            };
            // 最近下行腿（as-of）：60s 窗内可靠价序列最大跌幅峰→谷腿（小反弹不计入）。
            let now_ms = s.last_tick_at.or_else(|| {
                s._rel_price_trend
                    .last()
                    .and_then(|v| v.get("ts"))
                    .and_then(|v| v.as_f64())
            });
            if let Some(now_ms) = now_ms {
                let pairs = crate::momentum::extract_rel_pairs(&s._rel_price_trend);
                let dl = richer_core::synthetic::recent_down_leg_factors(
                    &pairs,
                    now_ms,
                    richer_core::synthetic::RECENT_DOWN_LEG_WINDOW_MS,
                );
                snap.recent_down_leg_drop_pct = dl.drop_pct;
                snap.recent_down_leg_sec = dl.sec;
                snap.recent_down_leg_speed_pct_per_sec = dl.speed_pct_per_sec;
                snap.sec_since_recent_down_leg_trough = dl.trough_age_sec;

                // 下跌腿内「≥4 钱包小额捆绑卖出块」计数（P49 C 口径门控，T547）：
                // 只统计块首刻落在下跌腿峰→谷区间内的块；块级逐钱包卖额复用
                // `_entry_small_sell_blocks` + 块买额 `_block_buy_bnb_all`。
                let dl_span = richer_core::synthetic::recent_down_leg_span(
                    &pairs,
                    now_ms,
                    richer_core::synthetic::RECENT_DOWN_LEG_WINDOW_MS,
                );
                let mut dls_count = 0.0f64;
                if let Some((peak_ts, trough_ts)) = dl_span {
                    if let Some(blocks) = s._entry_small_sell_blocks.as_ref() {
                        for (bn, e) in blocks.iter() {
                            let ts = s._block_first_ts_all.get(bn).copied().unwrap_or(e.ts);
                            if !ts.is_finite() || ts < peak_ts || ts > trough_ts {
                                continue;
                            }
                            if e.per_w.len()
                                < richer_core::synthetic::DOWN_LEG_SMALL_SELL_BUNDLE_MIN_WALLETS
                            {
                                continue;
                            }
                            let buy = s._block_buy_bnb_all.get(bn).copied().unwrap_or(0.0);
                            if richer_core::synthetic::small_sell_bundle_block_qualifies_down_leg(
                                e.per_w.values().copied(),
                                buy,
                            ) {
                                dls_count += 1.0;
                            }
                        }
                    }
                }
                if dl.drop_pct.is_some() {
                    snap.down_leg_small_sell_bundle_block_count = Some(dls_count);
                }

                // 块级「纯卖小额捆绑砸盘块」事件（as-of，30s 窗）：逐块逐钱包卖额
                // （`_entry_small_sell_blocks`）+ 块买入额（`_block_buy_bnb_all`）+
                // 块首刻（`_block_first_ts_all`，缺则用块内首卖 tick 时刻）。
                let mut psb_count30 = 0.0f64;
                let mut psb_sec_since: Option<f64> = None;
                if let Some(blocks) = s._entry_small_sell_blocks.as_ref() {
                    for (bn, e) in blocks.iter() {
                        let ts = s._block_first_ts_all.get(bn).copied().unwrap_or(e.ts);
                        if !ts.is_finite() || ts > now_ms {
                            continue;
                        }
                        let per_w: Vec<f64> = e.per_w.values().copied().collect();
                        let buy = s._block_buy_bnb_all.get(bn).copied().unwrap_or(0.0);
                        if !richer_core::synthetic::pure_sell_bundle_block_qualifies(&per_w, buy) {
                            continue;
                        }
                        let age = (now_ms - ts) / 1000.0;
                        if age <= richer_core::synthetic::PURE_SELL_BUNDLE_BLOCK_WINDOW_MS / 1000.0 {
                            psb_count30 += 1.0;
                        }
                        if psb_sec_since.map_or(true, |cur| age < cur) {
                            psb_sec_since = Some(age);
                        }
                    }
                }
                snap.pure_sell_bundle_block_count_30s = Some(psb_count30);
                snap.sec_since_pure_sell_bundle_block = psb_sec_since.map(|a| crate::util::round_fixed(a, 2));
            }
            snap.entry_rsi_life = s._entry_rsi_life;
            snap.entry_drawdown_from_highest = s._entry_drawdown_from_highest;
            // 自有画像新钱包尾窗计数：最近 12 笔 tick 买方 / 最近 4s 买入钱包中
            // 「钱包首次在系统出现 ≤1 天」的去重钱包数（0=无；as-of）。
            let now_new = s.last_tick_at.unwrap_or(0.0);
            if now_new > 0.0 {
                let fs_map = &shared_guard.wallet_first_seen_ms;
                let is_new = |w: &str| -> bool {
                    if w.is_empty() {
                        return false;
                    }
                    match fs_map.get(w) {
                        Some(fs) => {
                            let age = now_new - *fs;
                            age >= 0.0 && age <= 86_400_000.0
                        }
                        None => false,
                    }
                };
                let mut seen12: std::collections::HashSet<&str> =
                    std::collections::HashSet::new();
                let mut tot_buy12 = 0.0f64;
                let mut new_buy12 = 0.0f64;
                for (is_b, w, bnb) in &s._tail_tick_events {
                    if *is_b && !w.is_empty() {
                        seen12.insert(w.as_str());
                        if bnb.is_finite() && *bnb > 0.0 {
                            tot_buy12 += *bnb;
                            if is_new(w.as_str()) {
                                new_buy12 += *bnb;
                            }
                        }
                    }
                }
                let c12 = seen12.iter().filter(|w| is_new(w)).count() as f64;
                let mut seen4: std::collections::HashSet<&str> =
                    std::collections::HashSet::new();
                for (t, w) in &s._tail_buy_events {
                    if *t >= now_new - 4000.0 && !w.is_empty() {
                        seen4.insert(w.as_str());
                    }
                }
                let c4 = seen4.iter().filter(|w| is_new(w)).count() as f64;
                snap.tail12_new_wallet_1d = Some(c12);
                snap.tail4s_new_wallet_1d = Some(c4);
                snap.tail12_new_wallet_share_bnb_pct = if tot_buy12 > 0.0 {
                    Some(crate::util::round_fixed(new_buy12 / tot_buy12 * 100.0, 2))
                } else {
                    Some(0.0)
                };
            } else {
                snap.tail12_new_wallet_1d = Some(0.0);
                snap.tail4s_new_wallet_1d = Some(0.0);
                snap.tail12_new_wallet_share_bnb_pct = Some(0.0);
            }
            snap.famous_post_peak_buy_n = Some(s._famous_post_peak_buy_n);
            snap.famous_post_peak_buy_bnb =
                Some(crate::util::round_fixed(s._famous_post_peak_buy_bnb, 4));
            snap.smart_post_peak_buy_n = Some(s._smart_post_peak_buy_n);
            snap.smart_post_peak_buy_bnb =
                Some(crate::util::round_fixed(s._smart_post_peak_buy_bnb, 4));
            snap
        })
    }

    /// 当前代币的 RSI tracker 只读视图（图表回放/诊断）。
    pub fn rsi_tracker(&self, token: &str) -> Option<&richer_core::rsi::RsiTracker> {
        self.states.get(token).map(|s| &s.rsi)
    }

    /// JS `_perTokenLaunch(state)`.
    pub fn per_token_launch(&self, state: &TokenState) -> Option<f64> {
        if self.ignore_launch_price_bnb {
            return richer_core::launch_price::resolve_launch_price_bnb(
                state.platform.as_deref(),
                state.quote_token.as_deref(),
            );
        }
        if state.launch_price_bnb > 0.0 {
            return Some(state.launch_price_bnb);
        }
        richer_core::launch_price::resolve_launch_price_bnb(
            state.platform.as_deref(),
            state.quote_token.as_deref(),
        )
    }

    /// JS `_fitFlapP0(ticks)` (cache-backed).
    pub fn fit_flap_p0_ticks(&mut self, ticks: &[FlapFitTick]) -> Option<f64> {
        let FactorAggregator {
            flap_p0_cache_path,
            flap_p0_cache,
            logger,
            ..
        } = self;
        fit_flap_p0_with_cache(
            ticks,
            flap_p0_cache_path.as_deref(),
            flap_p0_cache,
            logger.as_deref(),
        )
    }

    /// JS `setLaunchPriceBnb(tokenAddress, p0Bnb)`.
    pub fn set_launch_price_bnb(&mut self, token_address: &str, p0_bnb: f64) {
        if token_address.is_empty() || !(p0_bnb > 0.0) {
            return;
        }
        if let Some(state) = self.states.get_mut(token_address) {
            if !(state.launch_price_bnb > 0.0) {
                state.launch_price_bnb = p0_bnb;
            }
        }
    }

    /// JS `noteGraduation({token, fundsBnb, quoteToken})`.
    pub fn note_graduation(
        &mut self,
        token: Option<&str>,
        funds_bnb: Option<f64>,
        quote_token: Option<&str>,
    ) {
        let token = match token {
            Some(t) if !t.is_empty() => t,
            _ => return,
        };
        let is_flap = match self.states.get_mut(token) {
            Some(state) => {
                state.graduated = true;
                state.platform.as_deref() == Some("flap")
            }
            None => return,
        };
        if !is_flap {
            return;
        }
        let funds = funds_bnb.unwrap_or(0.0);
        if !(funds > 0.0) {
            return;
        }
        let key = quote_token.and_then(|s| {
            if s.is_empty() {
                None
            } else {
                Some(s.to_lowercase())
            }
        });
        if !self.grad_funds_thresholds.contains_key(&key) {
            self.grad_funds_thresholds.insert(key, funds);
        }
    }

    /// JS `_graduationFundsThreshold(state)`.
    pub fn graduation_funds_threshold(&self, state: &TokenState) -> f64 {
        if state.platform.as_deref() == Some("gang") {
            return state.graduation_threshold_bnb.unwrap_or(15.0);
        }
        match self.grad_funds_thresholds.get(&state.quote_token) {
            Some(v) if *v > 0.0 => *v,
            _ => self.fp.graduation_funds_bnb,
        }
    }

    /// JS `_graduationFundsProgress(state)`.
    pub fn graduation_funds_progress(&self, state: &TokenState) -> Option<f64> {
        let threshold = self.graduation_funds_threshold(state);
        if threshold > 0.0 {
            Some(state.pool_inflow_bnb / threshold)
        } else {
            None
        }
    }

    /// JS `pruneStaleTokens(maxAgeMs, heldTokens, nowMs)`.
    pub fn prune_stale_tokens(
        &mut self,
        max_age_ms: f64,
        held_tokens: &IndexSet<String>,
        now_ms: TimeMs,
    ) -> i64 {
        let now = now_ms;
        let mut pruned = 0i64;

        // Stage 1: order-preserving single-pass retain. Equivalent to the
        // previous `shift_remove` loop (same predicate, same remaining order),
        // but O(n) instead of O(n²) element moves on a large TokenState map.
        let before = self.states.len();
        self.states.retain(|addr, state| {
            if state.position_count() > 0 || held_tokens.contains(addr) {
                return true;
            }
            let last_tick = truthy_or_zero_f64(state.last_tick_at.unwrap_or(0.0));
            let created = truthy_or_zero_f64(state.created_at_ms);
            let last_alive = js_max2(last_tick, created);
            !(now - last_alive > max_age_ms)
        });
        pruned += (before - self.states.len()) as i64;

        if (self.states.len() as f64) > self.max_tracked_tokens {
            let mut candidates: Vec<(String, f64)> = Vec::new();
            for (addr, state) in self.states.iter() {
                if state.position_count() > 0 || held_tokens.contains(addr) {
                    continue;
                }
                let last_tick = truthy_or_zero_f64(state.last_tick_at.unwrap_or(0.0));
                let created = truthy_or_zero_f64(state.created_at_ms);
                let last_alive = js_max2(last_tick, created);
                candidates.push((addr.clone(), last_alive));
            }
            candidates.sort_by(|a, b| match a.1.partial_cmp(&b.1) {
                Some(o) => o,
                None => std::cmp::Ordering::Equal,
            });
            let excess = self.states.len() as f64 - self.max_tracked_tokens;
            let limit = if excess < candidates.len() as f64 {
                excess
            } else {
                candidates.len() as f64
            };
            let mut drop_set = std::collections::HashSet::with_capacity(candidates.len());
            let mut i = 0usize;
            while (i as f64) < limit {
                drop_set.insert(candidates[i].0.as_str());
                i += 1;
            }
            let before = self.states.len();
            self.states.retain(|addr, _| !drop_set.contains(addr.as_str()));
            pruned += (before - self.states.len()) as i64;
        }

        self.stats.pruned_tokens += pruned;
        pruned
    }

    pub fn set_pre_filter(&mut self, ranges: Option<Vec<AgeRange>>) {
        self.pre_filter = ranges.filter(|r| !r.is_empty());
    }

    pub fn get_pre_filter(&self) -> Option<&[AgeRange]> {
        self.pre_filter.as_deref()
    }

    pub fn get_pre_filter_skipped(&self) -> u64 {
        self.pre_filter_skipped
    }

    pub fn should_skip_tick_build(&mut self, token: &str, now_ms: TimeMs) -> bool {
        let ranges = match &self.pre_filter {
            Some(r) => r,
            None => return false,
        };
        let (age, positions) = match self.states.get(token) {
            None => return false,
            Some(state) => {
                let age = crate::util::state_age_minutes(state.created_at_ms, now_ms);
                (age, state.position_count())
            }
        };
        if positions > 0 {
            return false;
        }
        if !in_any_range(age, ranges) {
            self.pre_filter_skipped += 1;
            return true;
        }
        false
    }

    pub fn build_factor_map(&mut self, token: &str, now_ms: TimeMs) -> Option<FactorMap> {
        self.build_factor_map_with_needed(token, now_ms, None)
    }

    /// Full-path build with an explicit `opts.neededKeys` gate set (JS
    /// `_buildFactorMap(state, now, {neededKeys})`). `None` = full path.
    pub fn build_factor_map_with_needed(
        &mut self,
        token: &str,
        now_ms: TimeMs,
        needed_keys: Option<&IndexSet<String>>,
    ) -> Option<FactorMap> {
        let FactorAggregator {
            states,
            fp,
            pre_filter,
            pre_filter_skipped,
            shared,
            lifetime_volumes,
            grad_funds_thresholds,
            ignore_launch_price_bnb,
            trend_detector,
            holder_trend_detector,
            ..
        } = self;
        let state = states.get_mut(token)?;
        let mut shared_guard = crate::lock_shared(shared);
        build_factor_map_inner(
            state,
            now_ms,
            fp,
            pre_filter,
            pre_filter_skipped,
            &mut *shared_guard,
            lifetime_volumes,
            grad_funds_thresholds,
            *ignore_launch_price_bnb,
            trend_detector,
            holder_trend_detector,
            needed_keys,
        )
    }

    pub fn build_trigger_factor_map(
        &mut self,
        token: &str,
        now_ms: TimeMs,
        needed_keys: Option<&[String]>,
    ) -> Result<Option<FactorMap>, FaError> {
        // JS checks state existence before touching neededKeys.
        if !self.states.contains_key(token) {
            return Ok(None);
        }
        match needed_keys {
            None => Ok(self.build_factor_map(token, now_ms)),
            Some(keys) => {
                let mut key_set_borrowed: crate::keys::FastKeySet =
                    crate::keys::FastKeySet::with_capacity(keys.len());
                let mut can_subset = true;
                for k in keys {
                    if !key_set_borrowed.insert_if_fast(k.as_str()) {
                        can_subset = false;
                    }
                }
                let no_positions = self
                    .states
                    .get(token)
                    .map(|s| s.position_count() == 0)
                    .unwrap_or(false);
                if no_positions && can_subset {
                    if self.should_skip_tick_build(token, now_ms) {
                        return Ok(None);
                    }
                    let FactorAggregator {
                        states,
                        fp,
                        shared,
                        lifetime_volumes,
                        ignore_launch_price_bnb,
                        ..
                    } = self;
                    let state = match states.get_mut(token) {
                        Some(s) => s,
                        None => return Ok(None),
                    };
                    let mut shared_guard = crate::lock_shared(shared);
                    let map = crate::subset::build_subset_factor_map_inner(
                        state,
                        now_ms,
                        fp,
                        &mut *shared_guard,
                        lifetime_volumes,
                        *ignore_launch_price_bnb,
                        &key_set_borrowed,
                    );
                    return Ok(Some(map));
                }
                let key_set: IndexSet<String> = keys.iter().cloned().collect();
                Ok(self.build_factor_map_with_needed(token, now_ms, Some(&key_set)))
            }
        }
    }

    /// 复现一次「本会执行的 `build_trigger_factor_map`」对外部共享状态的全部
    /// 副作用，以便调用方跳过完整构建而不改变后续因子取值。当前已知副作用：
    /// - `market::get_market_snapshot` 的分钟桶 memo（首次调用写入）；
    /// - `cheat_gate_price_anchor` 的 min_vs_launch 更新（锚点存在时）。
    /// 返回 `true` 表示副作用已复现、可安全跳过；`false` 表示形状不满足快路径
    /// （有持仓 / 键非快键 / 存在 cheat 锚点），调用方必须执行真实构建。
    pub fn replicate_skipped_trigger_build(
        &mut self,
        token: &str,
        now_ms: TimeMs,
        needed_keys: &[String],
    ) -> bool {
        if !self.states.contains_key(token) {
            return true; // build_trigger_factor_map 对未知 state 直接返回 None
        }
        let mut key_set = crate::keys::FastKeySet::with_capacity(needed_keys.len());
        let mut can_subset = true;
        for k in needed_keys {
            if !key_set.insert_if_fast(k.as_str()) {
                can_subset = false;
            }
        }
        let no_positions = self
            .states
            .get(token)
            .map(|s| s.position_count() == 0)
            .unwrap_or(false);
        if !(no_positions && can_subset) {
            return false;
        }
        let token_addr = self
            .states
            .get(token)
            .map(|s| s.token_address.clone())
            .unwrap_or_default();
        let need_market = crate::market::MARKET_SNAPSHOT_FACTOR_KEYS
            .iter()
            .any(|k| key_set.contains_key(k));
        let shared_guard = crate::lock_shared(&self.shared);
        let has_cheat_anchor = shared_guard
            .cheat_gate_price_anchor
            .as_ref()
            .map_or(false, |m| m.contains_key(&token_addr));
        if has_cheat_anchor {
            // 锚点更新逻辑依赖 launch anchor 计算；交给调用方做真实构建。
            return false;
        }
        drop(shared_guard);
        if need_market {
            let mut shared_guard = crate::lock_shared(&self.shared);
            let _ = crate::market::get_market_snapshot(&mut shared_guard, now_ms, &self.fp);
        }
        true
    }

    /// 生命周期分类专用：只物化 `needed_keys` 引用的因子子集（当前块因子，无前视；
    /// 不走 preFilter 跳过计数、不影响 should_skip_tick_build 语义）。
    pub fn build_lifecycle_factor_map(
        &mut self,
        token: &str,
        now_ms: TimeMs,
        needed_keys: Option<&[String]>,
    ) -> Option<FactorMap> {
        if !self.states.contains_key(token) {
            return None;
        }
        match needed_keys {
            None => self.build_factor_map(token, now_ms),
            Some(keys) => {
                let mut key_set_borrowed: crate::keys::FastKeySet =
                    crate::keys::FastKeySet::with_capacity(keys.len());
                let mut can_subset = true;
                for k in keys {
                    if !key_set_borrowed.insert_if_fast(k.as_str()) {
                        can_subset = false;
                    }
                }
                let no_positions = self
                    .states
                    .get(token)
                    .map(|s| s.position_count() == 0)
                    .unwrap_or(false);
                if no_positions && can_subset {
                    let FactorAggregator {
                        states,
                        fp,
                        shared,
                        lifetime_volumes,
                        ignore_launch_price_bnb,
                        ..
                    } = self;
                    let state = states.get_mut(token)?;
                    let mut shared_guard = crate::lock_shared(shared);
                    return Some(crate::subset::build_subset_factor_map_inner(
                        state,
                        now_ms,
                        fp,
                        &mut *shared_guard,
                        lifetime_volumes,
                        *ignore_launch_price_bnb,
                        &key_set_borrowed,
                    ));
                }
                let key_set: IndexSet<String> = keys.iter().cloned().collect();
                self.build_factor_map_with_needed(token, now_ms, Some(&key_set))
            }
        }
    }

    /// JS `getFactorKeys()`: probe empty state through full build (including
    /// preFilter skip side effect), then merge the explicit 23 gradual keys.
    pub fn get_factor_keys(&mut self, now_ms: TimeMs) -> IndexSet<String> {
        let FactorAggregator {
            fp,
            pre_filter,
            pre_filter_skipped,
            shared,
            lifetime_volumes,
            grad_funds_thresholds,
            ignore_launch_price_bnb,
            trend_detector,
            holder_trend_detector,
            ..
        } = self;
        let mut probe = TokenState::new("__FACTOR_KEY_PROBE__".to_string(), now_ms);
        let mut shared_guard = crate::lock_shared(shared);
        let factors = build_factor_map_inner(
            &mut probe,
            now_ms,
            fp,
            pre_filter,
            pre_filter_skipped,
            &mut *shared_guard,
            lifetime_volumes,
            grad_funds_thresholds,
            *ignore_launch_price_bnb,
            trend_detector,
            holder_trend_detector,
            None,
        );
        merge_gradual_keys(factors.as_ref())
    }

    pub fn get_stats_json(&self) -> Value {
        self.stats.to_json(self.states.len())
    }

    /// Harness `getInstanceState` snapshot structure (encoded JSON).
    pub fn instance_snapshot_encoded(&self) -> Value {
        let mut out = Map::new();
        out.insert("stats".to_string(), self.get_stats_json());
        out.insert(
            "trackedTokens".to_string(),
            Value::Array(
                self.states
                    .keys()
                    .map(|k| Value::String(k.clone()))
                    .collect(),
            ),
        );
        out.insert(
            "preFilter".to_string(),
            match &self.pre_filter {
                None => Value::Null,
                Some(ranges) => Value::Array(
                    ranges
                        .iter()
                        .map(|r| {
                            let mut m = Map::new();
                            m.insert(
                                "minAgeMinutes".to_string(),
                                jsnum::encode_number(r.min_age_minutes),
                            );
                            m.insert(
                                "maxAgeMinutes".to_string(),
                                jsnum::encode_number(r.max_age_minutes),
                            );
                            Value::Object(m)
                        })
                        .collect(),
                ),
            },
        );
        out.insert(
            "preFilterSkipped".to_string(),
            Value::Number(self.pre_filter_skipped.into()),
        );
        let mut lv_map = Vec::new();
        for (k, v) in &self.lifetime_volumes {
            let mut obj = Map::new();
            obj.insert("buy".to_string(), jsnum::encode_number(v.buy));
            obj.insert("sell".to_string(), jsnum::encode_number(v.sell));
            lv_map.push(Value::Array(vec![
                Value::String(k.clone()),
                Value::Object(obj),
            ]));
        }
        out.insert(
            "lifetimeVolumes".to_string(),
            wrap_js_map(lv_map),
        );
        let mut chains = Vec::new();
        for (k, arr) in &self.traded_block_chains_by_token {
            chains.push(Value::Array(vec![
                Value::String(k.clone()),
                encode_traded_blocks(arr),
            ]));
        }
        out.insert(
            "tradedBlockChainsByToken".to_string(),
            wrap_js_map(chains),
        );
        let mut counts = Vec::new();
        for (k, v) in &self.traded_block_counts_by_token {
            counts.push(Value::Array(vec![
                Value::String(k.clone()),
                Value::Number((*v).into()),
            ]));
        }
        out.insert("tradedBlockCountsByToken".to_string(), wrap_js_map(counts));
        let mut gft = Vec::new();
        for (k, v) in &self.grad_funds_thresholds {
            let key = match k {
                Some(s) => Value::String(s.clone()),
                None => Value::Null,
            };
            gft.push(Value::Array(vec![key, jsnum::encode_number(*v)]));
        }
        out.insert("gradFundsThresholds".to_string(), Value::Array(gft));
        out.insert(
            "flapP0Cache".to_string(),
            match &self.flap_p0_cache {
                None => Value::Null,
                Some(map) => {
                    let entries = map
                        .iter()
                        .map(|(k, v)| {
                            Value::Array(vec![
                                Value::String(k.clone()),
                                jsnum::encode_number(*v),
                            ])
                        })
                        .collect();
                    wrap_js_map(entries)
                }
            },
        );
        out.insert(
            "bcRingEnabled".to_string(),
            Value::Bool(self.bc_ring_enabled),
        );
        out.insert(
            "substantialTickBnb".to_string(),
            match self.substantial_tick_bnb {
                Some(v) => jsnum::encode_number(v),
                None => Value::Null,
            },
        );
        out.insert(
            "maxTrackedTokens".to_string(),
            jsnum::encode_number(self.max_tracked_tokens),
        );
        Value::Object(out)
    }

    /// Harness `getTokenState` snapshot (encoded JSON object). Fields must be
    /// validated by the caller against the whitelist.
    pub fn snapshot_state_encoded(
        &self,
        token: &str,
        fields: Option<&[String]>,
    ) -> Option<Value> {
        let state = self.states.get(token)?;
        let field_names: Vec<String> = match fields {
            Some(fs) => fs.to_vec(),
            None => crate::encode::DEFAULT_STATE_FIELDS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        };
        let mut out = Map::new();
        for f in field_names {
            if let Some(v) = encode_state_field(state, &f) {
                out.insert(f, v);
            } else if is_allowed_state_field(&f) {
                // Known whitelist field with no encoder: should not happen;
                // surface as null rather than silently missing.
                out.insert(f, Value::Null);
            }
        }
        Some(Value::Object(out))
    }

    /// Harness `patchTokenState` (whitelist-checked, JS `state[k] = v`).
    pub fn patch_state_encoded(
        &mut self,
        token: &str,
        fields: &[(String, Value)],
    ) -> Result<bool, String> {
        let state = match self.states.get_mut(token) {
            Some(s) => s,
            None => return Ok(false),
        };
        for (k, v) in fields {
            crate::encode::patch_state_field(state, k, v)?;
        }
        Ok(true)
    }

    pub fn prune_recent_ticks(&mut self, token: &str, now_ms: TimeMs) {
        if let Some(state) = self.states.get_mut(token) {
            state.prune_recent_ticks_at(now_ms);
        }
    }

    pub fn prune_rel_price_trend(&mut self, token: &str, now_ms: TimeMs) {
        if let Some(state) = self.states.get_mut(token) {
            crate::momentum::prune_rel_price_trend_at(state, now_ms);
        }
    }

    pub fn prune_activity_events(&mut self, token: &str, now_ms: TimeMs) {
        let fp = self.fp.clone();
        if let Some(state) = self.states.get_mut(token) {
            state.prune_activity_events_at(now_ms, &fp);
        }
    }

    pub fn prune_bundle_events(&mut self, token: &str, now_ms: TimeMs) {
        let fp = self.fp.clone();
        if let Some(state) = self.states.get_mut(token) {
            state.prune_bundle_events_at(now_ms, &fp);
        }
    }

    // ── T4c harness-facing helpers (direct JS method equivalents) ──

    fn factor_map_to_json(map: &indexmap::IndexMap<String, crate::types::FactorValue>) -> Value {
        let mut out = Map::new();
        for (k, v) in map {
            out.insert(k.clone(), crate::trend_cognition::factor_value_to_json(v));
        }
        Value::Object(out)
    }

    /// `getDetectors` op: both detector instances' raw JS config values.
    pub fn get_detectors_encoded(&self) -> Value {
        let mut out = Map::new();
        out.insert(
            "_trendDetector".to_string(),
            jsnum::encode_value(&self.trend_detector.to_js_value()),
        );
        out.insert(
            "_holderTrendDetector".to_string(),
            jsnum::encode_value(&self.holder_trend_detector.to_js_value()),
        );
        Value::Object(out)
    }

    /// `_flexFallLegFactors(state, now)` direct op.
    pub fn call_flex_fall_leg_factors_encoded(
        &self,
        token: &str,
        now_ms: TimeMs,
    ) -> Option<Value> {
        let state = self.states.get(token)?;
        let res = crate::trend_cognition::flex_fall_leg_factors(state, now_ms, &self.fp);
        Some(res.to_json())
    }

    /// `_trendCognitionFactors(state, now, neededKeys)` direct op.
    pub fn call_trend_cognition_factors_encoded(
        &self,
        token: &str,
        now_ms: TimeMs,
        needed: Option<&IndexSet<String>>,
    ) -> Option<Value> {
        let state = self.states.get(token)?;
        let res = crate::trend_cognition::trend_cognition_factors(state, now_ms, needed);
        Some(res.to_json())
    }

    /// `_holderHistoryFactors(state)` direct op (may rebuild deferred snapshots).
    pub fn call_holder_history_factors_encoded(
        &mut self,
        token: &str,
        needed: Option<&IndexSet<String>>,
    ) -> Option<Value> {
        let state = self.states.get_mut(token)?;
        let res = crate::holder_history::holder_history_factors(state, needed);
        Some(Self::factor_map_to_json(&res))
    }

    /// `_blockRiseLegFactors(state)` direct op.
    pub fn call_block_rise_leg_factors_encoded(&self, token: &str) -> Option<Value> {
        let state = self.states.get(token)?;
        Some(crate::trend_cognition::block_rise_leg_factors(state).to_json())
    }

    /// `_tradedBlockChgFactors(state)` direct op.
    pub fn call_traded_block_chg_factors_encoded(&self, token: &str) -> Option<Value> {
        let state = self.states.get(token)?;
        Some(crate::trend_cognition::traded_block_chg_factors(state).to_json())
    }

    /// `_holderTrendDetector`/`_trendDetector` direct method invocation JSON
    /// helper is done by tests through the public detector objects; expose
    /// `_rsi` as a static pure function through this crate.
    pub fn call_rsi(closes: &[f64], period: f64) -> Option<f64> {
        crate::rsi::rsi(closes, period)
    }
}

fn wrap_js_map(entries: Vec<Value>) -> Value {
    let mut m = Map::new();
    m.insert("$jsMap".to_string(), Value::Array(entries));
    Value::Object(m)
}

fn encode_traded_blocks(arr: &[TradedBlockPrice]) -> Value {
    Value::Array(
        arr.iter()
            .map(|e| {
                let mut m = Map::new();
                m.insert(
                    "blockNumber".to_string(),
                    match e.block_number {
                        Some(x) => Value::Number(x.into()),
                        None => Value::Null,
                    },
                );
                m.insert("ts".to_string(), jsnum::encode_number(e.ts));
                m.insert("price".to_string(), jsnum::encode_number(e.price));
                Value::Object(m)
            })
            .collect(),
    )
}
