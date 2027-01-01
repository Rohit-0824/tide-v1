#![forbid(unsafe_code)]

use core_types::{average_price, simulated_fee_for_qty, Money, Price, Qty, Side};
use market_data::{MarkQuality, Normalizer, RiskMarkSnapshot, UsableMark, HARD_MAX_MARK_AGE_MS};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum LedgerError {
    #[error("arithmetic overflow")]
    Overflow,
    #[error("insufficient holdings for {symbol}: required {required}, available {available}")]
    InsufficientHoldings {
        symbol: String,
        required: Qty,
        available: Qty,
    },
    #[error("insufficient available funds: required {required}, available {available}")]
    InsufficientAvailableFunds { required: Money, available: Money },
}

pub type LedgerResult<T> = Result<T, LedgerError>;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeeSchedule {
    pub per_share: Money,
}

impl Default for FeeSchedule {
    fn default() -> Self {
        Self {
            per_share: core_types::SIMULATED_FEE_PER_SHARE,
        }
    }
}

impl FeeSchedule {
    pub fn fee_for(&self, qty: Qty) -> Option<Money> {
        self.per_share.checked_mul_i64(qty.0)
    }
}

pub fn fee_for_qty(qty: Qty) -> Option<Money> {
    simulated_fee_for_qty(qty)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lot {
    pub fill_id: u64,
    pub sequence: u64,
    pub quantity: Qty,
    pub unit_cost: Price,
    /// Remaining units assigned one extra paise of this fill's exact basis.
    /// These units are consumed first within the FIFO lot.
    #[serde(default)]
    pub extra_cost_qty: Qty,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PositionSnapshot {
    pub instrument_id: String,
    pub quantity: Qty,
    pub cost_basis: Money,
    pub avg_cost_price: Price,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FillEffects {
    pub side: Side,
    pub qty: Qty,
    pub price: Price,
    pub gross: Money,
    pub fee: Money,
    pub cash_delta: Money,
    pub realized_pnl_delta: Money,
    pub cost_basis_removed: Money,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkSnapshot {
    pub instrument_id: String,
    pub price: Price,
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FinancialSummary {
    pub starting_capital: Money,
    pub cash_balance: Money,
    pub reserved_funds: Money,
    pub available_funds: Money,
    pub realized_pnl: Money,
    pub cumulative_fees: Money,
    pub positions: Vec<PositionSnapshot>,
    pub equity: Option<Money>,
    pub unrealized_pnl: Option<Money>,
    pub net_pnl: Option<Money>,
    pub outstanding_exposure: Option<Money>,
}

/// Per-position valuation outcome on the `UsableMark`/`RiskMarkSnapshot`
/// path. `Fresh` is the only state that contributes to market totals;
/// every other state makes coverage incomplete and leaves the aggregate
/// equity/unrealized/net/exposure fields `None` (unknown, never zero).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum PositionValuationState {
    Fresh {
        price: Price,
        market_value: Money,
        unrealized_pnl: Money,
        source_time_ms: u64,
    },
    Stale {
        source_time_ms: u64,
    },
    FutureSourceTime {
        source_time_ms: u64,
    },
    Missing,
    DuplicateMarks,
    InvalidMark,
    Overflow,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PositionValuation {
    pub instrument_id: String,
    pub quantity: Qty,
    pub cost_basis: Money,
    pub state: PositionValuationState,
}

/// `FinancialSummary` computed from non-forgeable market-data marks,
/// plus the per-position evidence behind it. `complete` means every
/// held FIFO position had exactly one fresh valid mark; it is vacuously
/// true when flat. `complete` is about coverage only: each aggregate
/// field is independently `Option`, aggregate checked-paise overflow
/// can still leave `financial.equity` as `None`, and `net_pnl` is
/// present only when the equity-derived and component-derived values
/// agree. Consumers must gate on the aggregate fields themselves, not
/// on `complete` alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ValuedFinancialSummary {
    pub financial: FinancialSummary,
    pub position_valuations: Vec<PositionValuation>,
    pub complete: bool,
}

/// Read-only balance view shared by `LedgerAccount` and `LedgerOverlay` so
/// staged account snapshots report identical integer-paise fields.
pub(crate) trait LedgerBalanceView {
    fn cash_balance(&self) -> Money;
    fn realized_pnl(&self) -> Money;
    fn cumulative_fees(&self) -> Money;
}

impl LedgerBalanceView for LedgerAccount {
    fn cash_balance(&self) -> Money {
        self.cash_balance
    }

    fn realized_pnl(&self) -> Money {
        self.realized_pnl
    }

    fn cumulative_fees(&self) -> Money {
        self.cumulative_fees
    }
}

/// Copy-on-touch overlay over an immutable base `LedgerAccount`. Staged
/// charged fills mutate only this overlay (a symbol's lot queue is cloned from
/// the base on first touch) using the same shared arithmetic as
/// `LedgerAccount::apply_fill`. `commit_overlay` applies the staged delta to
/// the base ledger exactly once.
#[derive(Clone, Debug)]
pub(crate) struct LedgerOverlay {
    pub lots: HashMap<String, VecDeque<Lot>>,
    pub staged_fill_ids: HashSet<u64>,
    pub next_lot_sequence: u64,
    pub cash_balance: Money,
    pub realized_pnl: Money,
    pub cumulative_fees: Money,
    pub touched: HashSet<String>,
}

impl LedgerOverlay {
    pub fn new(account: &LedgerAccount) -> Self {
        Self {
            lots: HashMap::new(),
            staged_fill_ids: HashSet::new(),
            next_lot_sequence: account.next_lot_sequence,
            cash_balance: account.cash_balance,
            realized_pnl: account.realized_pnl,
            cumulative_fees: account.cumulative_fees,
            touched: HashSet::new(),
        }
    }

    fn touch(&mut self, account: &LedgerAccount, symbol: &str) {
        if self.touched.insert(symbol.to_string()) {
            let queue = account.lots.get(symbol).cloned().unwrap_or_default();
            self.lots.insert(symbol.to_string(), queue);
        }
    }

    /// Stage one charged fill with exactly the validation, fee, lot, cash,
    /// realized P&L and overflow semantics of
    /// `LedgerAccount::apply_charged_fill` for both buys and sells. The base
    /// account is never mutated.
    pub fn stage_charged_fill(
        &mut self,
        account: &LedgerAccount,
        fill_id: u64,
        symbol: &str,
        side: Side,
        qty: Qty,
        price: Price,
        fee: Money,
    ) -> LedgerResult<FillEffects> {
        if qty.0 <= 0
            || price.0 <= 0
            || fee.0 < 0
            || account.applied_fill_ids.contains(&fill_id)
            || self.staged_fill_ids.contains(&fill_id)
        {
            return Err(LedgerError::Overflow);
        }
        self.touch(account, symbol);
        let effects = match side {
            Side::Buy => apply_buy_state(
                &mut self.lots,
                &mut self.next_lot_sequence,
                &mut self.cash_balance,
                &mut self.cumulative_fees,
                fill_id,
                symbol,
                qty,
                price,
                fee,
            )?,
            Side::Sell => apply_sell_state(
                &mut self.lots,
                &mut self.cash_balance,
                &mut self.realized_pnl,
                &mut self.cumulative_fees,
                symbol,
                qty,
                price,
                fee,
            )?,
        };
        self.staged_fill_ids.insert(fill_id);
        Ok(effects)
    }

    pub fn lots_for(&self, account: &LedgerAccount, symbol: &str) -> Vec<Lot> {
        if self.touched.contains(symbol) {
            self.lots
                .get(symbol)
                .map(|queue| queue.iter().cloned().collect())
                .unwrap_or_default()
        } else {
            account.lots_for(symbol)
        }
    }

    pub fn position(&self, account: &LedgerAccount, symbol: &str) -> Option<PositionSnapshot> {
        if self.touched.contains(symbol) {
            position_in(symbol, self.lots.get(symbol))
        } else {
            account.position(symbol)
        }
    }

    pub fn positions(&self, account: &LedgerAccount) -> Vec<PositionSnapshot> {
        let mut symbols: Vec<&str> = account.lots.keys().map(String::as_str).collect();
        for symbol in &self.touched {
            if !account.lots.contains_key(symbol) {
                symbols.push(symbol.as_str());
            }
        }
        symbols.sort_unstable();
        symbols.dedup();
        symbols
            .into_iter()
            .filter_map(|symbol| self.position(account, symbol))
            .collect()
    }

    pub fn commit_overlay(self, account: &mut LedgerAccount) {
        for symbol in &self.touched {
            match self.lots.get(symbol) {
                Some(queue) if !queue.is_empty() => {
                    account.lots.insert(symbol.clone(), queue.clone());
                }
                _ => {
                    account.lots.remove(symbol);
                }
            }
        }
        account.next_lot_sequence = self.next_lot_sequence;
        account.cash_balance = self.cash_balance;
        account.realized_pnl = self.realized_pnl;
        account.cumulative_fees = self.cumulative_fees;
        for fill_id in self.staged_fill_ids {
            account.applied_fill_ids.insert(fill_id);
        }
    }
}

impl LedgerBalanceView for LedgerOverlay {
    fn cash_balance(&self) -> Money {
        self.cash_balance
    }

    fn realized_pnl(&self) -> Money {
        self.realized_pnl
    }

    fn cumulative_fees(&self) -> Money {
        self.cumulative_fees
    }
}

#[derive(Clone, Debug)]
pub struct LedgerAccount {
    pub account_id: u64,
    pub starting_capital: Money,
    pub cash_balance: Money,
    pub realized_pnl: Money,
    pub cumulative_fees: Money,
    lots: HashMap<String, VecDeque<Lot>>,
    next_lot_sequence: u64,
    applied_fill_ids: HashSet<u64>,
}

fn money_from_i128(v: i128) -> Option<Money> {
    if v > i64::MAX as i128 || v < i64::MIN as i128 {
        None
    } else {
        Some(Money(v as i64))
    }
}

fn held_quantity_in(queue: Option<&VecDeque<Lot>>) -> Option<i64> {
    queue.into_iter().flatten().try_fold(0i64, |held, lot| {
        if lot.quantity.0 <= 0 {
            return None;
        }
        held.checked_add(lot.quantity.0)
    })
}

fn cost_basis_in(queue: Option<&VecDeque<Lot>>) -> Option<Money> {
    let total: i128 = queue
        .map(|q| {
            q.iter()
                .map(|l| l.quantity.0 as i128 * l.unit_cost.0 as i128 + l.extra_cost_qty.0 as i128)
                .sum()
        })
        .unwrap_or(0);
    money_from_i128(total)
}

fn position_in(symbol: &str, queue: Option<&VecDeque<Lot>>) -> Option<PositionSnapshot> {
    let qty = Qty(held_quantity_in(queue)?);
    if qty.0 == 0 {
        return None;
    }
    let cost = cost_basis_in(queue)?;
    let avg = average_price(cost, qty)?;
    Some(PositionSnapshot {
        instrument_id: symbol.to_string(),
        quantity: qty,
        cost_basis: cost,
        avg_cost_price: avg,
    })
}

/// Shared buy mutation core used by `LedgerAccount::apply_buy` and
/// `LedgerOverlay::stage_charged_fill`. The fill id is recorded by the caller
/// only after this returns `Ok` (mirroring `apply_buy`'s zero-qty behaviour).
fn apply_buy_state(
    lots: &mut HashMap<String, VecDeque<Lot>>,
    next_lot_sequence: &mut u64,
    cash_balance: &mut Money,
    cumulative_fees: &mut Money,
    fill_id: u64,
    symbol: &str,
    qty: Qty,
    price: Price,
    fee: Money,
) -> LedgerResult<FillEffects> {
    let gross = money_from_i128(price.0 as i128 * qty.0 as i128).ok_or(LedgerError::Overflow)?;
    let total_cost = gross.checked_add(fee).ok_or(LedgerError::Overflow)?;
    if qty.0 == 0 {
        return Ok(FillEffects {
            side: Side::Buy,
            qty,
            price,
            gross,
            fee,
            cash_delta: Money::ZERO,
            realized_pnl_delta: Money::ZERO,
            cost_basis_removed: Money::ZERO,
        });
    }
    let unit_cost = Price(total_cost.0 / qty.0);
    let extra_cost_qty = Qty(total_cost.0 % qty.0);
    held_quantity_in(lots.get(symbol))
        .and_then(|held| held.checked_add(qty.0))
        .ok_or(LedgerError::Overflow)?;
    let seq = *next_lot_sequence;
    if seq == 0 || i64::try_from(seq).is_err() {
        return Err(LedgerError::Overflow);
    }
    let cash = cash_balance
        .checked_sub(total_cost)
        .ok_or(LedgerError::Overflow)?;
    let fees = cumulative_fees
        .checked_add(fee)
        .ok_or(LedgerError::Overflow)?;
    *cash_balance = cash;
    *cumulative_fees = fees;
    *next_lot_sequence = seq + 1;
    lots.entry(symbol.to_string()).or_default().push_back(Lot {
        fill_id,
        sequence: seq,
        quantity: qty,
        unit_cost,
        extra_cost_qty,
    });
    Ok(FillEffects {
        side: Side::Buy,
        qty,
        price,
        gross,
        fee,
        cash_delta: Money(-total_cost.0),
        realized_pnl_delta: Money::ZERO,
        cost_basis_removed: Money::ZERO,
    })
}

/// Shared sell mutation core used by `LedgerAccount::apply_sell` and
/// `LedgerOverlay::stage_charged_fill`. The fill id is recorded by the caller
/// only after this returns `Ok`.
fn apply_sell_state(
    lots: &mut HashMap<String, VecDeque<Lot>>,
    cash_balance: &mut Money,
    realized_pnl: &mut Money,
    cumulative_fees: &mut Money,
    symbol: &str,
    qty: Qty,
    price: Price,
    fee: Money,
) -> LedgerResult<FillEffects> {
    let held = Qty(held_quantity_in(lots.get(symbol)).ok_or(LedgerError::Overflow)?);
    if qty.0 > held.0 {
        return Err(LedgerError::InsufficientHoldings {
            symbol: symbol.to_string(),
            required: qty,
            available: held,
        });
    }
    let gross = money_from_i128(price.0 as i128 * qty.0 as i128).ok_or(LedgerError::Overflow)?;
    let cash_in = gross.checked_sub(fee).ok_or(LedgerError::Overflow)?;
    let mut remaining = qty.0;
    let mut cost_removed: i128 = 0;
    {
        let queue = lots
            .get_mut(symbol)
            .ok_or(LedgerError::InsufficientHoldings {
                symbol: symbol.to_string(),
                required: qty,
                available: held,
            })?;
        while remaining > 0 {
            let lot = queue.front_mut().ok_or(LedgerError::InsufficientHoldings {
                symbol: symbol.to_string(),
                required: qty,
                available: held,
            })?;
            let take = remaining.min(lot.quantity.0);
            let extra = take.min(lot.extra_cost_qty.0);
            cost_removed += take as i128 * lot.unit_cost.0 as i128 + extra as i128;
            lot.extra_cost_qty.0 -= extra;
            lot.quantity.0 -= take;
            remaining -= take;
            if lot.quantity.0 == 0 {
                queue.pop_front();
            }
        }
    }
    if lots.get(symbol).map(|q| q.is_empty()).unwrap_or(false) {
        lots.remove(symbol);
    }
    let cost_removed_money = money_from_i128(cost_removed).ok_or(LedgerError::Overflow)?;
    let realized = gross
        .checked_sub(fee)
        .and_then(|v| v.checked_sub(cost_removed_money))
        .ok_or(LedgerError::Overflow)?;
    *cash_balance = cash_balance
        .checked_add(cash_in)
        .ok_or(LedgerError::Overflow)?;
    *cumulative_fees = cumulative_fees
        .checked_add(fee)
        .ok_or(LedgerError::Overflow)?;
    *realized_pnl = realized_pnl
        .checked_add(realized)
        .ok_or(LedgerError::Overflow)?;
    Ok(FillEffects {
        side: Side::Sell,
        qty,
        price,
        gross,
        fee,
        cash_delta: cash_in,
        realized_pnl_delta: realized,
        cost_basis_removed: cost_removed_money,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MarkCandidate {
    Fresh { price: Price, source_time_ms: u64 },
    Stale { source_time_ms: u64 },
    FutureSourceTime { source_time_ms: u64 },
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CandidateMark {
    instrument_id: String,
    candidate: MarkCandidate,
}

fn usable_mark_candidate(mark: &UsableMark, risk_now_ms: u64) -> CandidateMark {
    let instrument_id = mark.instrument_id().as_str().to_owned();
    let source_time_ms = mark.source_time_ms();
    let candidate = if !mark.source_class().may_yield_values() || mark.price().0 <= 0 {
        MarkCandidate::Invalid
    } else {
        match mark.quality_at(risk_now_ms) {
            MarkQuality::Fresh => MarkCandidate::Fresh {
                price: mark.price(),
                source_time_ms,
            },
            MarkQuality::Stale => MarkCandidate::Stale { source_time_ms },
            MarkQuality::FutureSourceTime => MarkCandidate::FutureSourceTime { source_time_ms },
        }
    };
    CandidateMark {
        instrument_id,
        candidate,
    }
}

fn risk_mark_candidate(
    mark: &RiskMarkSnapshot,
    risk_now_ms: u64,
    caller_max_age_ms: u64,
) -> CandidateMark {
    let instrument_id = mark.instrument_id_str().to_owned();
    let source_time_ms = mark.source_time_ms();
    let issuer_max_age_ms = mark.max_mark_age_ms();
    if issuer_max_age_ms == 0 || issuer_max_age_ms > HARD_MAX_MARK_AGE_MS {
        return CandidateMark {
            instrument_id,
            candidate: MarkCandidate::Invalid,
        };
    }
    let effective_max_age_ms = caller_max_age_ms.min(issuer_max_age_ms);
    let candidate = if mark.quality() != MarkQuality::Fresh
        || !mark.source_class().may_yield_values()
        || mark.price().0 <= 0
        || effective_max_age_ms == 0
        || effective_max_age_ms > HARD_MAX_MARK_AGE_MS
    {
        MarkCandidate::Invalid
    } else {
        match risk_now_ms.checked_sub(source_time_ms) {
            None => MarkCandidate::FutureSourceTime { source_time_ms },
            Some(age) if age <= effective_max_age_ms => MarkCandidate::Fresh {
                price: mark.price(),
                source_time_ms,
            },
            Some(_) => MarkCandidate::Stale { source_time_ms },
        }
    };
    CandidateMark {
        instrument_id,
        candidate,
    }
}

impl LedgerAccount {
    pub fn new(account_id: u64, starting_capital: Money) -> Self {
        Self {
            account_id,
            starting_capital,
            cash_balance: starting_capital,
            realized_pnl: Money::ZERO,
            cumulative_fees: Money::ZERO,
            lots: HashMap::new(),
            next_lot_sequence: 1,
            applied_fill_ids: HashSet::new(),
        }
    }

    pub fn applied_fill_ids(&self) -> &HashSet<u64> {
        &self.applied_fill_ids
    }
    pub fn has_applied_fill(&self, fill_id: u64) -> bool {
        self.applied_fill_ids.contains(&fill_id)
    }

    pub fn lots_for(&self, symbol: &str) -> Vec<Lot> {
        self.lots
            .get(symbol)
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn held_quantity(&self, symbol: &str) -> Qty {
        Qty(self.checked_held_quantity(symbol).unwrap_or(0))
    }

    pub(crate) fn checked_held_quantity(&self, symbol: &str) -> Option<i64> {
        held_quantity_in(self.lots.get(symbol))
    }

    pub fn cost_basis(&self, symbol: &str) -> Option<Money> {
        cost_basis_in(self.lots.get(symbol))
    }

    pub fn position(&self, symbol: &str) -> Option<PositionSnapshot> {
        position_in(symbol, self.lots.get(symbol))
    }

    pub fn positions(&self) -> Vec<PositionSnapshot> {
        let mut symbols: Vec<&String> = self.lots.keys().collect();
        symbols.sort();
        symbols.iter().filter_map(|s| self.position(s)).collect()
    }

    fn apply_buy(
        &mut self,
        fill_id: u64,
        symbol: &str,
        qty: Qty,
        price: Price,
        fee: Money,
    ) -> LedgerResult<FillEffects> {
        let effects = apply_buy_state(
            &mut self.lots,
            &mut self.next_lot_sequence,
            &mut self.cash_balance,
            &mut self.cumulative_fees,
            fill_id,
            symbol,
            qty,
            price,
            fee,
        )?;
        if qty.0 != 0 {
            self.applied_fill_ids.insert(fill_id);
        }
        Ok(effects)
    }

    fn apply_sell(
        &mut self,
        fill_id: u64,
        symbol: &str,
        qty: Qty,
        price: Price,
        fee: Money,
    ) -> LedgerResult<FillEffects> {
        let effects = apply_sell_state(
            &mut self.lots,
            &mut self.cash_balance,
            &mut self.realized_pnl,
            &mut self.cumulative_fees,
            symbol,
            qty,
            price,
            fee,
        )?;
        self.applied_fill_ids.insert(fill_id);
        Ok(effects)
    }

    pub fn apply_fill(
        &mut self,
        fill_id: u64,
        symbol: &str,
        side: Side,
        qty: Qty,
        price: Price,
    ) -> LedgerResult<FillEffects> {
        let fee = fee_for_qty(qty).ok_or(LedgerError::Overflow)?;
        self.apply_charged_fill(fill_id, symbol, side, qty, price, fee)
    }

    pub fn apply_recorded_fill(
        &mut self,
        fill_id: u64,
        symbol: &str,
        side: Side,
        qty: Qty,
        price: Price,
        recorded_fee: Money,
    ) -> LedgerResult<FillEffects> {
        let expected = fee_for_qty(qty).ok_or(LedgerError::Overflow)?;
        if expected != recorded_fee {
            return Err(LedgerError::Overflow);
        }
        self.apply_charged_fill(fill_id, symbol, side, qty, price, recorded_fee)
    }

    pub(crate) fn apply_charged_fill(
        &mut self,
        fill_id: u64,
        symbol: &str,
        side: Side,
        qty: Qty,
        price: Price,
        fee: Money,
    ) -> LedgerResult<FillEffects> {
        if qty.0 <= 0 || price.0 <= 0 || fee.0 < 0 || self.applied_fill_ids.contains(&fill_id) {
            return Err(LedgerError::Overflow);
        }
        match side {
            Side::Buy => self.apply_buy(fill_id, symbol, qty, price, fee),
            Side::Sell => self.apply_sell(fill_id, symbol, qty, price, fee),
        }
    }

    pub fn register_applied_fill(&mut self, fill_id: u64) {
        self.applied_fill_ids.insert(fill_id);
    }

    pub fn next_lot_sequence(&self) -> u64 {
        self.next_lot_sequence
    }

    pub fn bump_lot_sequence_past(&mut self, sequence: u64) {
        if sequence >= self.next_lot_sequence {
            self.next_lot_sequence = sequence + 1;
        }
    }

    /// Legacy explicit-demo valuation over caller-supplied marks.
    /// Fail-closed: a held instrument with zero, duplicate, non-positive,
    /// future or stale marks — or checked-total overflow — leaves every
    /// MTM aggregate `None`. Caller `max_mark_age_ms` is capped at
    /// `HARD_MAX_MARK_AGE_MS` (and `0` is invalid), mirroring the valued
    /// risk path. `net_pnl` is `Some` only when the equity-derived and
    /// component-derived values agree. Production valuation must use the
    /// `summary_with_*` paths; this remains for explicit demo use.
    pub fn summary(
        &self,
        reserved_funds: Money,
        marks: &[MarkSnapshot],
        now_ms: u64,
        max_mark_age_ms: u64,
    ) -> FinancialSummary {
        let available = self
            .cash_balance
            .checked_sub(reserved_funds)
            .unwrap_or(Money::ZERO);
        let positions = self.positions();
        let effective_max_mark_age_ms = max_mark_age_ms.min(HARD_MAX_MARK_AGE_MS);
        let mut mark_counts: HashMap<&str, usize> = HashMap::new();
        let mut mark_map: HashMap<&str, &MarkSnapshot> = HashMap::new();
        for mark in marks {
            *mark_counts.entry(mark.instrument_id.as_str()).or_insert(0) += 1;
            mark_map.insert(mark.instrument_id.as_str(), mark);
        }
        let mut all_known = true;
        let mut market_total: i128 = 0;
        let mut unrealized_total: i128 = 0;
        for pos in &positions {
            let mark = if mark_counts.get(pos.instrument_id.as_str()) == Some(&1usize) {
                mark_map.get(pos.instrument_id.as_str()).copied()
            } else {
                None
            };
            let is_fresh = effective_max_mark_age_ms > 0
                && matches!(mark, Some(m) if m.price.0 > 0
                    && now_ms >= m.timestamp_ms
                    && now_ms - m.timestamp_ms <= effective_max_mark_age_ms);
            match (mark, is_fresh) {
                (Some(mark), true) => {
                    let mv = pos.quantity.0 as i128 * mark.price.0 as i128;
                    let un = mv - pos.cost_basis.0 as i128;
                    match (
                        market_total.checked_add(mv),
                        unrealized_total.checked_add(un),
                    ) {
                        (Some(m), Some(u)) => {
                            market_total = m;
                            unrealized_total = u;
                        }
                        _ => all_known = false,
                    }
                }
                _ => all_known = false,
            }
        }
        let (equity, unrealized, net, exposure) = if all_known {
            let eq = money_from_i128(self.cash_balance.0 as i128 + market_total);
            let un = money_from_i128(unrealized_total);
            let net = match (eq, un) {
                (Some(e), Some(u)) => {
                    let from_equity = e.checked_sub(self.starting_capital);
                    let from_components = self.realized_pnl.checked_add(u);
                    if from_equity.is_some() && from_equity == from_components {
                        from_equity
                    } else {
                        None
                    }
                }
                _ => None,
            };
            let exp = money_from_i128(market_total + reserved_funds.0 as i128);
            (eq, un, net, exp)
        } else {
            (None, None, None, None)
        };
        FinancialSummary {
            starting_capital: self.starting_capital,
            cash_balance: self.cash_balance,
            reserved_funds,
            available_funds: available,
            realized_pnl: self.realized_pnl,
            cumulative_fees: self.cumulative_fees,
            positions,
            equity,
            unrealized_pnl: unrealized,
            net_pnl: net,
            outstanding_exposure: exposure,
        }
    }

    /// Valuation over the same FIFO lots as `summary`, consuming only
    /// marks produced by market-data normalization. `UsableMark` has
    /// private fields, no public constructor and no `Deserialize`, so a
    /// caller outside `market-data` cannot forge one; freshness is
    /// re-checked here at `risk_now_ms` from the preserved source time
    /// (a mark fetched with `Normalizer::mark` at any freshness is not
    /// promoted). Matching is exact on `instrument_id`: no case folding,
    /// no alias table, and no single-mark fallback for other symbols.
    /// More than one mark for a held instrument is `DuplicateMarks`
    /// (unknown), never first-wins or last-wins. Aggregate MTM fields
    /// are `Some` only when every held position is exactly one fresh
    /// valid mark; otherwise they stay `None` while cash, realized PnL,
    /// fees and FIFO positions remain reported.
    pub fn summary_with_usable_marks(
        &self,
        reserved_funds: Money,
        marks: &[&UsableMark],
        risk_now_ms: u64,
    ) -> ValuedFinancialSummary {
        let candidates = marks
            .iter()
            .map(|mark| usable_mark_candidate(mark, risk_now_ms))
            .collect();
        self.valued_summary(reserved_funds, candidates)
    }

    /// Same valuation from the risk-boundary copy
    /// (`Normalizer::risk_snapshot_at`). That copy is also
    /// non-constructible outside `market-data` and is emitted only for
    /// fresh marks, but this path does not trust the embedded quality:
    /// it re-requires `Fresh`, a yielding source class, a positive
    /// paise price, and `risk_now_ms - source_time_ms <= max_mark_age_ms`
    /// where `max_mark_age_ms = min(caller_max, mark.max_mark_age_ms())`
    /// with `1 <= max_mark_age_ms <= HARD_MAX_MARK_AGE_MS`. Any failure
    /// is `InvalidMark`/`Stale`/`FutureSourceTime`, never a valuation.
    pub fn summary_with_risk_marks(
        &self,
        reserved_funds: Money,
        marks: &[&RiskMarkSnapshot],
        risk_now_ms: u64,
        caller_max_age_ms: u64,
    ) -> ValuedFinancialSummary {
        let candidates = marks
            .iter()
            .map(|mark| risk_mark_candidate(mark, risk_now_ms, caller_max_age_ms))
            .collect();
        self.valued_summary(reserved_funds, candidates)
    }

    /// Same valuation resolving marks through explicit
    /// `(stream_id, instrument_id)` bindings. Each held instrument must
    /// be bound to exactly one stream; zero bindings is `Missing`, two
    /// or more bindings is `DuplicateMarks`, and a binding naming a
    /// different instrument never covers this position. The stored mark
    /// is taken with `Normalizer::mark` and then freshness-checked by
    /// `usable_mark_candidate`, so stale/future marks stay unknown.
    pub fn summary_with_normalizer(
        &self,
        reserved_funds: Money,
        normalizer: &Normalizer,
        bindings: &[(String, String)],
        risk_now_ms: u64,
    ) -> ValuedFinancialSummary {
        let mut binding_counts: HashMap<&str, usize> = HashMap::new();
        for (_, instrument_id) in bindings {
            *binding_counts.entry(instrument_id.as_str()).or_insert(0) += 1;
        }
        let mut candidates: Vec<CandidateMark> = Vec::new();
        let mut poisoned: HashSet<&str> = HashSet::new();
        for (stream_id, instrument_id) in bindings {
            if binding_counts[instrument_id.as_str()] > 1 {
                if poisoned.insert(instrument_id.as_str()) {
                    candidates.push(CandidateMark {
                        instrument_id: instrument_id.clone(),
                        candidate: MarkCandidate::Invalid,
                    });
                    candidates.push(CandidateMark {
                        instrument_id: instrument_id.clone(),
                        candidate: MarkCandidate::Invalid,
                    });
                }
                continue;
            }
            if let Some(mark) = normalizer.mark(stream_id, instrument_id) {
                candidates.push(usable_mark_candidate(mark, risk_now_ms));
            }
        }
        self.valued_summary(reserved_funds, candidates)
    }

    fn valued_summary(
        &self,
        reserved_funds: Money,
        candidates: Vec<CandidateMark>,
    ) -> ValuedFinancialSummary {
        let available = self
            .cash_balance
            .checked_sub(reserved_funds)
            .unwrap_or(Money::ZERO);
        let positions = self.positions();
        let mut by_instrument: HashMap<&str, Vec<&MarkCandidate>> = HashMap::new();
        for candidate in &candidates {
            by_instrument
                .entry(candidate.instrument_id.as_str())
                .or_default()
                .push(&candidate.candidate);
        }
        let mut complete = true;
        let mut market_total: Option<i128> = Some(0);
        let mut unrealized_total: Option<i128> = Some(0);
        let mut position_valuations = Vec::with_capacity(positions.len());
        for pos in &positions {
            let state = match by_instrument
                .get(pos.instrument_id.as_str())
                .map(|v| v.as_slice())
            {
                None | Some([]) => {
                    complete = false;
                    PositionValuationState::Missing
                }
                Some([_, _, ..]) => {
                    complete = false;
                    PositionValuationState::DuplicateMarks
                }
                Some([candidate]) => match candidate {
                    MarkCandidate::Fresh {
                        price,
                        source_time_ms,
                    } => {
                        let market_value_128 =
                            (pos.quantity.0 as i128).checked_mul(price.0 as i128);
                        let unrealized_128 = market_value_128
                            .and_then(|mv| mv.checked_sub(pos.cost_basis.0 as i128));
                        match (
                            market_value_128.and_then(money_from_i128),
                            unrealized_128.and_then(money_from_i128),
                        ) {
                            (Some(market_value), Some(unrealized_pnl)) => {
                                market_total = market_total
                                    .and_then(|t| t.checked_add(market_value.0 as i128));
                                unrealized_total = unrealized_total
                                    .and_then(|t| t.checked_add(unrealized_pnl.0 as i128));
                                PositionValuationState::Fresh {
                                    price: *price,
                                    market_value,
                                    unrealized_pnl,
                                    source_time_ms: *source_time_ms,
                                }
                            }
                            _ => {
                                complete = false;
                                PositionValuationState::Overflow
                            }
                        }
                    }
                    MarkCandidate::Stale { source_time_ms } => {
                        complete = false;
                        PositionValuationState::Stale {
                            source_time_ms: *source_time_ms,
                        }
                    }
                    MarkCandidate::FutureSourceTime { source_time_ms } => {
                        complete = false;
                        PositionValuationState::FutureSourceTime {
                            source_time_ms: *source_time_ms,
                        }
                    }
                    MarkCandidate::Invalid => {
                        complete = false;
                        PositionValuationState::InvalidMark
                    }
                },
            };
            position_valuations.push(PositionValuation {
                instrument_id: pos.instrument_id.clone(),
                quantity: pos.quantity,
                cost_basis: pos.cost_basis,
                state,
            });
        }
        let (equity, unrealized, net, exposure) = if complete {
            let eq = market_total
                .and_then(|mt| (self.cash_balance.0 as i128).checked_add(mt))
                .and_then(money_from_i128);
            let un = unrealized_total.and_then(money_from_i128);
            let net = match (eq, un) {
                (Some(e), Some(u)) => {
                    let from_equity = e.checked_sub(self.starting_capital);
                    let from_components = self.realized_pnl.checked_add(u);
                    if from_equity.is_some() && from_equity == from_components {
                        from_equity
                    } else {
                        None
                    }
                }
                _ => None,
            };
            let exp = market_total
                .and_then(|mt| mt.checked_add(reserved_funds.0 as i128))
                .and_then(money_from_i128);
            (eq, un, net, exp)
        } else {
            (None, None, None, None)
        };
        ValuedFinancialSummary {
            financial: FinancialSummary {
                starting_capital: self.starting_capital,
                cash_balance: self.cash_balance,
                reserved_funds,
                available_funds: available,
                realized_pnl: self.realized_pnl,
                cumulative_fees: self.cumulative_fees,
                positions,
                equity,
                unrealized_pnl: unrealized,
                net_pnl: net,
                outstanding_exposure: exposure,
            },
            position_valuations,
            complete,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use market_data::{
        InstrumentId, MarketDataConfig, Normalizer, PriceLevelInput, RawSnapshot, SourceClass,
        SourceEvent, StreamId,
    };

    fn snapshot_event(
        stream: &str,
        instrument: &str,
        source_time_ms: u64,
        bid_paise: i64,
        ask_paise: i64,
    ) -> SourceEvent {
        SourceEvent::Snapshot(RawSnapshot {
            stream_id: StreamId::new(stream).unwrap(),
            instrument_id: InstrumentId::new(instrument).unwrap(),
            source_class: SourceClass::Synthetic,
            sequence: Some(1),
            source_time_ms,
            bids: vec![PriceLevelInput {
                price_paise: bid_paise,
                qty_shares: 10,
            }],
            asks: vec![PriceLevelInput {
                price_paise: ask_paise,
                qty_shares: 10,
            }],
            last_trade: None,
        })
    }

    fn normalizer_with(
        stream: &str,
        instrument: &str,
        source_time_ms: u64,
        bid_paise: i64,
        ask_paise: i64,
    ) -> Normalizer {
        let mut normalizer = Normalizer::new(MarketDataConfig::default());
        normalizer
            .normalize(
                snapshot_event(stream, instrument, source_time_ms, bid_paise, ask_paise),
                source_time_ms,
            )
            .unwrap();
        normalizer
    }

    fn ledger_with_reliance() -> LedgerAccount {
        let mut account = LedgerAccount::new(7, Money(100_000_000));
        account
            .apply_fill(1, "RELIANCE", Side::Buy, Qty(100), Price(2500_00))
            .unwrap();
        account
    }

    #[test]
    fn fresh_usable_mark_completes_fifo_valuation() {
        let account = ledger_with_reliance();
        let normalizer = normalizer_with("s1", "RELIANCE", 1_000, 2599_00, 2601_00);
        let mark = normalizer.mark("s1", "RELIANCE").unwrap();
        let valued = account.summary_with_usable_marks(Money(12_345), &[mark], 1_000);
        assert!(valued.complete);
        assert_eq!(
            valued.position_valuations[0].state,
            PositionValuationState::Fresh {
                price: Price(2600_00),
                market_value: Money(26_000_000),
                unrealized_pnl: Money(998_000),
                source_time_ms: 1_000,
            }
        );
        assert_eq!(valued.position_valuations[0].cost_basis, Money(25_002_000));
        assert_eq!(valued.financial.equity, Some(Money(100_998_000)));
        assert_eq!(valued.financial.unrealized_pnl, Some(Money(998_000)));
        assert_eq!(valued.financial.net_pnl, Some(Money(998_000)));
        assert_eq!(
            valued.financial.outstanding_exposure,
            Some(Money(26_012_345))
        );
        assert_eq!(valued.financial.available_funds, Money(74_998_000 - 12_345));
    }

    #[test]
    fn stale_usable_mark_is_unknown_not_zero() {
        let account = ledger_with_reliance();
        let normalizer = normalizer_with("s1", "RELIANCE", 1_000, 2599_00, 2601_00);
        let mark = normalizer.mark("s1", "RELIANCE").unwrap();
        let valued = account.summary_with_usable_marks(Money::ZERO, &[mark], 11_001);
        assert!(!valued.complete);
        assert_eq!(
            valued.position_valuations[0].state,
            PositionValuationState::Stale {
                source_time_ms: 1_000
            }
        );
        assert_eq!(valued.financial.equity, None);
        assert_eq!(valued.financial.unrealized_pnl, None);
        assert_eq!(valued.financial.net_pnl, None);
        assert_eq!(valued.financial.outstanding_exposure, None);
        assert_eq!(valued.financial.cash_balance, Money(74_998_000));
        assert_eq!(valued.financial.positions.len(), 1);
    }

    #[test]
    fn future_source_time_is_unknown() {
        let account = ledger_with_reliance();
        let normalizer = normalizer_with("s1", "RELIANCE", 1_000, 2599_00, 2601_00);
        let mark = normalizer.mark("s1", "RELIANCE").unwrap();
        let valued = account.summary_with_usable_marks(Money::ZERO, &[mark], 999);
        assert!(!valued.complete);
        assert_eq!(
            valued.position_valuations[0].state,
            PositionValuationState::FutureSourceTime {
                source_time_ms: 1_000
            }
        );
        assert_eq!(valued.financial.equity, None);
    }

    #[test]
    fn partial_coverage_is_unknown_no_singleton_alias() {
        let mut account = ledger_with_reliance();
        account
            .apply_fill(2, "TCS", Side::Buy, Qty(10), Price(1000_00))
            .unwrap();
        let normalizer = normalizer_with("s1", "RELIANCE", 1_000, 2599_00, 2601_00);
        let mark = normalizer.mark("s1", "RELIANCE").unwrap();
        let valued = account.summary_with_usable_marks(Money::ZERO, &[mark], 1_000);
        assert!(!valued.complete);
        assert_eq!(valued.financial.equity, None);
        assert_eq!(valued.financial.unrealized_pnl, None);
        let reliance = valued
            .position_valuations
            .iter()
            .find(|p| p.instrument_id == "RELIANCE")
            .unwrap();
        let tcs = valued
            .position_valuations
            .iter()
            .find(|p| p.instrument_id == "TCS")
            .unwrap();
        assert!(matches!(
            reliance.state,
            PositionValuationState::Fresh { .. }
        ));
        assert_eq!(tcs.state, PositionValuationState::Missing);
    }

    #[test]
    fn duplicate_marks_same_instrument_are_unknown() {
        let account = ledger_with_reliance();
        let first = normalizer_with("s1", "RELIANCE", 1_000, 2599_00, 2601_00);
        let second = normalizer_with("s2", "RELIANCE", 1_000, 2799_00, 2801_00);
        let valued = account.summary_with_usable_marks(
            Money::ZERO,
            &[
                first.mark("s1", "RELIANCE").unwrap(),
                second.mark("s2", "RELIANCE").unwrap(),
            ],
            1_000,
        );
        assert!(!valued.complete);
        assert_eq!(
            valued.position_valuations[0].state,
            PositionValuationState::DuplicateMarks
        );
        assert_eq!(valued.financial.equity, None);
    }

    #[test]
    fn usable_and_legacy_summaries_agree_on_fresh_mark() {
        let account = ledger_with_reliance();
        let normalizer = normalizer_with("s1", "RELIANCE", 1_000, 2599_00, 2601_00);
        let mark = normalizer.mark("s1", "RELIANCE").unwrap();
        let valued = account.summary_with_usable_marks(Money::ZERO, &[mark], 1_000);
        let legacy = account.summary(
            Money::ZERO,
            &[MarkSnapshot {
                instrument_id: "RELIANCE".to_string(),
                price: Price(2600_00),
                timestamp_ms: 1_000,
            }],
            1_000,
            10_000,
        );
        assert_eq!(valued.financial.equity, legacy.equity);
        assert_eq!(valued.financial.unrealized_pnl, legacy.unrealized_pnl);
        assert_eq!(valued.financial.net_pnl, legacy.net_pnl);
        assert_eq!(
            valued.financial.outstanding_exposure,
            legacy.outstanding_exposure
        );
        assert_eq!(valued.financial.available_funds, legacy.available_funds);
        assert_eq!(valued.financial.positions, legacy.positions);
    }

    #[test]
    fn risk_snapshot_path_rechecks_age_and_max_age() {
        let account = ledger_with_reliance();
        let normalizer = normalizer_with("s1", "RELIANCE", 1_000, 2599_00, 2601_00);
        let risk = normalizer
            .risk_snapshot_at("s1", "RELIANCE", 1_000)
            .unwrap();
        // Issuer max age is DEFAULT_MAX_MARK_AGE_MS = 10_000
        let fresh = account.summary_with_risk_marks(Money::ZERO, &[&risk], 1_000, 10_000);
        assert!(fresh.complete);
        assert_eq!(fresh.financial.equity, Some(Money(100_998_000)));
        let stale = account.summary_with_risk_marks(Money::ZERO, &[&risk], 11_001, 10_000);
        assert!(!stale.complete);
        assert_eq!(
            stale.position_valuations[0].state,
            PositionValuationState::Stale {
                source_time_ms: 1_000
            }
        );
        assert_eq!(stale.financial.equity, None);
        // Caller max 0 → effective 0 → InvalidMark
        let bad_max = account.summary_with_risk_marks(Money::ZERO, &[&risk], 1_000, 0);
        assert_eq!(
            bad_max.position_valuations[0].state,
            PositionValuationState::InvalidMark
        );
        // Caller max > issuer max (10_000) → effective = issuer max (10_000) → still fresh at age 0
        let caller_wider = account.summary_with_risk_marks(Money::ZERO, &[&risk], 1_000, 60_001);
        assert!(caller_wider.complete);
        assert_eq!(caller_wider.financial.equity, Some(Money(100_998_000)));
        // Caller max narrower than issuer (5_000 < 10_000) → effective = 5_000 → stale at age 6_000
        let caller_narrower = account.summary_with_risk_marks(Money::ZERO, &[&risk], 7_000, 5_000);
        assert!(!caller_narrower.complete);
        assert_eq!(
            caller_narrower.position_valuations[0].state,
            PositionValuationState::Stale {
                source_time_ms: 1_000
            }
        );
        assert_eq!(caller_narrower.financial.equity, None);
    }

    #[test]
    fn normalizer_bindings_require_exact_single_binding() {
        let account = ledger_with_reliance();
        let mut normalizer = normalizer_with("s1", "RELIANCE", 1_000, 2599_00, 2601_00);
        normalizer
            .normalize(
                snapshot_event("s2", "RELIANCE", 1_000, 2799_00, 2801_00),
                1_000,
            )
            .unwrap();
        let exact = account.summary_with_normalizer(
            Money::ZERO,
            &normalizer,
            &[("s1".to_string(), "RELIANCE".to_string())],
            1_000,
        );
        assert!(exact.complete);
        assert_eq!(exact.financial.equity, Some(Money(100_998_000)));
        let duplicate = account.summary_with_normalizer(
            Money::ZERO,
            &normalizer,
            &[
                ("s1".to_string(), "RELIANCE".to_string()),
                ("s2".to_string(), "RELIANCE".to_string()),
            ],
            1_000,
        );
        assert_eq!(
            duplicate.position_valuations[0].state,
            PositionValuationState::DuplicateMarks
        );
        assert_eq!(duplicate.financial.equity, None);
        let wrong_case = account.summary_with_normalizer(
            Money::ZERO,
            &normalizer,
            &[("s1".to_string(), "reliance".to_string())],
            1_000,
        );
        assert_eq!(
            wrong_case.position_valuations[0].state,
            PositionValuationState::Missing
        );
        let wrong_instrument = account.summary_with_normalizer(
            Money::ZERO,
            &normalizer,
            &[("s1".to_string(), "TCS".to_string())],
            1_000,
        );
        assert_eq!(
            wrong_instrument.position_valuations[0].state,
            PositionValuationState::Missing
        );
    }

    #[test]
    fn flat_account_is_complete_without_marks() {
        let account = LedgerAccount::new(7, Money(5_000_000));
        let valued = account.summary_with_usable_marks(Money::ZERO, &[], 123);
        assert!(valued.complete);
        assert!(valued.position_valuations.is_empty());
        assert_eq!(valued.financial.equity, Some(Money(5_000_000)));
        assert_eq!(valued.financial.unrealized_pnl, Some(Money::ZERO));
        assert_eq!(valued.financial.net_pnl, Some(Money::ZERO));
    }

    #[test]
    fn overflowing_market_value_is_unknown() {
        let account = ledger_with_reliance();
        let normalizer = normalizer_with("s1", "RELIANCE", 1_000, i64::MAX - 1, i64::MAX);
        let mark = normalizer.mark("s1", "RELIANCE").unwrap();
        let valued = account.summary_with_usable_marks(Money::ZERO, &[mark], 1_000);
        assert!(!valued.complete);
        assert_eq!(
            valued.position_valuations[0].state,
            PositionValuationState::Overflow
        );
        assert_eq!(valued.financial.equity, None);
        assert_eq!(valued.financial.unrealized_pnl, None);
    }

    #[test]
    fn net_pnl_mismatch_is_unknown_valued_and_legacy() {
        let mut account = ledger_with_reliance();
        // Break the equity-vs-components identity: equity derivation now
        // differs from realized + unrealized. Net must stay unknown
        // (None), never silently fall back to the component value.
        account.starting_capital = Money(50_000_000);
        let normalizer = normalizer_with("s1", "RELIANCE", 1_000, 2599_00, 2601_00);
        let mark = normalizer.mark("s1", "RELIANCE").unwrap();
        let valued = account.summary_with_usable_marks(Money::ZERO, &[mark], 1_000);
        assert!(valued.complete);
        assert_eq!(valued.financial.equity, Some(Money(100_998_000)));
        assert_eq!(valued.financial.unrealized_pnl, Some(Money(998_000)));
        assert_eq!(valued.financial.net_pnl, None);
        assert_eq!(
            valued.financial.outstanding_exposure,
            Some(Money(26_000_000))
        );
        let legacy = account.summary(
            Money::ZERO,
            &[MarkSnapshot {
                instrument_id: "RELIANCE".to_string(),
                price: Price(2600_00),
                timestamp_ms: 1_000,
            }],
            1_000,
            10_000,
        );
        assert_eq!(legacy.equity, Some(Money(100_998_000)));
        assert_eq!(legacy.unrealized_pnl, Some(Money(998_000)));
        assert_eq!(legacy.net_pnl, None);
        assert_eq!(legacy.outstanding_exposure, Some(Money(26_000_000)));
    }

    #[test]
    fn legacy_duplicate_marks_are_unknown() {
        let account = ledger_with_reliance();
        let legacy = account.summary(
            Money::ZERO,
            &[
                MarkSnapshot {
                    instrument_id: "RELIANCE".to_string(),
                    price: Price(2600_00),
                    timestamp_ms: 1_000,
                },
                MarkSnapshot {
                    instrument_id: "RELIANCE".to_string(),
                    price: Price(2700_00),
                    timestamp_ms: 1_000,
                },
            ],
            1_000,
            10_000,
        );
        assert_eq!(legacy.equity, None);
        assert_eq!(legacy.unrealized_pnl, None);
        assert_eq!(legacy.net_pnl, None);
        assert_eq!(legacy.outstanding_exposure, None);
        assert_eq!(legacy.cash_balance, Money(74_998_000));
        assert_eq!(legacy.positions.len(), 1);
    }

    #[test]
    fn legacy_mark_age_is_capped_at_hard_max() {
        let account = ledger_with_reliance();
        let mark = [MarkSnapshot {
            instrument_id: "RELIANCE".to_string(),
            price: Price(2600_00),
            timestamp_ms: 1_000,
        }];
        // Caller max u64::MAX is capped at HARD_MAX_MARK_AGE_MS (60_000):
        // age exactly 60_000 is fresh, 60_001 is unknown.
        let at_cap = account.summary(Money::ZERO, &mark, 61_000, u64::MAX);
        assert_eq!(at_cap.equity, Some(Money(100_998_000)));
        let past_cap = account.summary(Money::ZERO, &mark, 61_001, u64::MAX);
        assert_eq!(past_cap.equity, None);
        assert_eq!(past_cap.unrealized_pnl, None);
        assert_eq!(past_cap.net_pnl, None);
        assert_eq!(past_cap.outstanding_exposure, None);
        // Caller max 0 is invalid, mirroring the valued risk path.
        let zero_max = account.summary(Money::ZERO, &mark, 1_000, 0);
        assert_eq!(zero_max.equity, None);
    }

    #[test]
    fn complete_coverage_aggregate_overflow_still_unknown_equity() {
        // Typed-contract pin for risk consumers: `complete == true` with a
        // Fresh per-position state does NOT imply `equity.is_some()`. The
        // per-position market value fits `Money`, but cash + market
        // overflows it, so equity (and therefore net) stay unknown while
        // unrealized/exposure remain present. Gate on `equity` itself.
        let mut account = LedgerAccount::new(7, Money(1_000_000));
        account
            .apply_fill(1, "RELIANCE", Side::Buy, Qty(1), Price(100))
            .unwrap();
        let normalizer = normalizer_with("s1", "RELIANCE", 1_000, i64::MAX - 1, i64::MAX);
        let mark = normalizer.mark("s1", "RELIANCE").unwrap();
        let valued = account.summary_with_usable_marks(Money::ZERO, &[mark], 1_000);
        assert!(valued.complete);
        assert_eq!(
            valued.position_valuations[0].state,
            PositionValuationState::Fresh {
                price: Price(i64::MAX - 1),
                market_value: Money(i64::MAX - 1),
                unrealized_pnl: Money(i64::MAX - 1 - 120),
                source_time_ms: 1_000,
            }
        );
        assert_eq!(valued.financial.equity, None);
        assert_eq!(
            valued.financial.unrealized_pnl,
            Some(Money(i64::MAX - 1 - 120))
        );
        assert_eq!(valued.financial.net_pnl, None);
        assert_eq!(
            valued.financial.outstanding_exposure,
            Some(Money(i64::MAX - 1))
        );
        assert_eq!(valued.financial.cash_balance, Money(999_880));
    }

    // M04F2-R: an invalid available-funds projection is documented, never
    // trusted. Overflowing cash-reserved is coerced to zero by the legacy
    // projections, while admission paths reject via checked arithmetic.
    #[test]
    fn available_funds_projection_overflow_is_documented_not_trusted() {
        let account = LedgerAccount::new(1, Money(i64::MIN));
        let summary = account.summary(Money(1), &[], 0, 10_000);
        assert_eq!(summary.available_funds, Money(0));
        let valued = account.summary_with_usable_marks(Money(1), &[], 0);
        assert_eq!(valued.financial.available_funds, Money(0));
    }

    // M04F1-R: end-to-end reconciliation of the documented discrepancy.
    // Buy 10 @ 100.00 then sell 10 @ 101.00, fee 20 paise/share each side:
    // gross gain 1_000, fees 400, net realized 600, final cash 5_000_600.
    #[test]
    fn reconciliation_buy_100_sell_101_nets_plus_600() {
        let mut account = LedgerAccount::new(1, Money(5_000_000));
        let buy = account
            .apply_fill(1, "X", Side::Buy, Qty(10), Price(10_000))
            .unwrap();
        assert_eq!(buy.gross, Money(100_000));
        assert_eq!(buy.fee, Money(200));
        assert_eq!(buy.cash_delta, Money(-100_200));
        let sell = account
            .apply_fill(2, "X", Side::Sell, Qty(10), Price(10_100))
            .unwrap();
        assert_eq!(sell.gross, Money(101_000));
        assert_eq!(sell.fee, Money(200));
        assert_eq!(sell.cost_basis_removed, Money(100_200));
        assert_eq!(sell.realized_pnl_delta, Money(600));
        assert_eq!(account.realized_pnl, Money(600));
        assert_eq!(account.cash_balance, Money(5_000_600));
        assert_eq!(account.cumulative_fees, Money(400));
        assert!(account.position("X").is_none());
        // Cash conservation while flat: cash = starting + realized.
        assert_eq!(account.cash_balance.0, 5_000_000 + account.realized_pnl.0);
    }

    #[test]
    fn fifo_preserves_buy_fee_remainder_across_fragmented_sales() {
        let mut account = LedgerAccount::new(1, Money(10_000));
        account.apply_charged_fill(1, "X", Side::Buy, Qty(4), Price(100), Money(6)).unwrap();
        let lot = &account.lots_for("X")[0];
        assert_eq!((lot.unit_cost, lot.extra_cost_qty), (Price(101), Qty(2)));
        assert_eq!(account.cost_basis("X"), Some(Money(406)));

        let mut single = account.clone();
        single.apply_charged_fill(2, "X", Side::Sell, Qty(4), Price(110), Money(0)).unwrap();
        for (id, qty, removed, remaining) in [(2, 1, 102, 304), (3, 2, 203, 101), (4, 1, 101, 0)] {
            let sale = account.apply_charged_fill(id, "X", Side::Sell, Qty(qty), Price(110), Money(0)).unwrap();
            assert_eq!(sale.cost_basis_removed, Money(removed));
            assert_eq!(account.cost_basis("X"), Some(Money(remaining)));
        }
        assert_eq!(account.cash_balance, single.cash_balance);
        assert_eq!(account.realized_pnl, Money(34));
        assert_eq!(account.realized_pnl, single.realized_pnl);
    }
}
