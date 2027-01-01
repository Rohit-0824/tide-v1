#![forbid(unsafe_code)]

//! QH-04B fill-path staged ledger overlay equivalence suite.
//!
//! Covers the public OMS simulation fill path (`process_simulation_events` ->
//! `process_fill`), where the fill-path whole-ledger clone and preview were
//! replaced by `LedgerOverlay` staging plus `commit_overlay`, against:
//! - an independent integer-paise FIFO oracle (`Oracle` / `RefLedger`),
//! - the direct `LedgerAccount::apply_fill` reference path for the legacy
//!   20-paise-per-share policy (the same charge semantics consumed by
//!   `LedgerOverlay::stage_charged_fill` / `apply_charged_fill`),
//! - the authoritative `FeePolicyVersion` preview for the NSE intraday
//!   estimate policy (non-zero `extra_cost_qty` lot remainders and
//!   per-order cumulative `FeeProgress`),
//! - order, reservation, risk-mirror, and journal state at every fill,
//!   including restart/recovery and duplicate replay idempotency.
//!
//! Journal failure injection (`process_fill_with_failure_injection` ->
//! `process_fill_internal`) is `#[cfg(test)]` inside the crate and is not
//! reachable from an integration test; that rollback path is covered by the
//! crate unit test `transaction_failure_no_partial_persist_and_retry_safe`.
//! This suite exercises every error path reachable through the public fill
//! API and proves the staged overlay is dropped without committing.

use core_types::fees::{FeeBreakdown, FeePolicyVersion, FeeProgress};
use core_types::{average_price, Money, Price, Qty, Side, SIMULATED_FEE_PER_SHARE};
use event_journal::{FillRecord, LedgerEntry, OrderRecord, RiskStateRecord};
use market_data::{
    InstrumentId, MarketDataConfig, Normalizer, PriceLevelInput, RawSnapshot, SourceClass,
    SourceEvent, StreamId,
};
use oms::ledger::{LedgerAccount, LedgerError};
use oms::{OmsError, Order, OrderManager, OrderState};
use risk_engine::{RiskConfig, SessionStatus};
use simulator::{EventClassification, ExecutionEvent};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn tmp_db(tag: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "tide-qh04b-fill-{tag}-{}-{nanos}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("journal.sqlite")
}

fn cleanup_db(path: &PathBuf) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

fn risk_config(capital: Money, session_id: u64) -> RiskConfig {
    RiskConfig {
        max_capital: capital,
        max_order_size: capital,
        max_position_exposure: capital,
        max_daily_loss: capital,
        max_drawdown: capital,
        max_mtm_drawdown: capital,
        max_mark_age_ms: 60_000,
        stale_data_threshold_ms: 60_000,
        max_order_rate_per_sec: 10_000,
        live_trading_enabled: false,
        session_id: u128::from(session_id),
    }
}

fn make_normalizer(quotes: &[(&str, i64, i64)], ts_ms: u64) -> (Normalizer, Vec<(String, String)>) {
    let mut normalizer = Normalizer::new(MarketDataConfig::default());
    let mut bindings = Vec::new();
    for (idx, (symbol, bid, ask)) in quotes.iter().enumerate() {
        let stream = format!("stream-{idx}");
        let event = SourceEvent::Snapshot(RawSnapshot {
            stream_id: StreamId::new(&stream).unwrap(),
            instrument_id: InstrumentId::new(*symbol).unwrap(),
            source_class: SourceClass::Synthetic,
            sequence: Some(1),
            source_time_ms: ts_ms,
            bids: vec![PriceLevelInput {
                price_paise: *bid,
                qty_shares: 100_000,
            }],
            asks: vec![PriceLevelInput {
                price_paise: *ask,
                qty_shares: 100_000,
            }],
            last_trade: None,
        });
        normalizer.normalize(event, ts_ms).unwrap();
        bindings.push((stream, (*symbol).to_string()));
    }
    (normalizer, bindings)
}

fn norm(symbol: &str, bid: i64, ask: i64, ts_ms: u64) -> (Normalizer, Vec<(String, String)>) {
    make_normalizer(&[(symbol, bid, ask)], ts_ms)
}

/// Deterministic SplitMix64 PRNG (zero external dependencies).
#[derive(Clone)]
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

fn fill_event(
    order_id: u64,
    symbol: &str,
    side: Side,
    price: i64,
    qty: i64,
    cumulative_qty: i64,
    timestamp_ns: u64,
) -> ExecutionEvent {
    ExecutionEvent::Fill {
        classification: EventClassification::SIMULATION_ONLY,
        order_id,
        symbol: symbol.to_string(),
        side,
        price: Price(price),
        qty: Qty(qty),
        cumulative_qty: Qty(cumulative_qty),
        timestamp_ns,
    }
}

fn submit_order(
    oms: &mut OrderManager,
    normalizer: &Normalizer,
    bindings: &[(String, String)],
    symbol: &str,
    key: &str,
    side: Side,
    price: i64,
    qty: i64,
    now_ns: u64,
) -> u64 {
    oms.submit_order_validated(
        key,
        symbol.to_string(),
        side,
        Price(price),
        Qty(qty),
        now_ns,
        normalizer,
        bindings,
        1_000,
    )
    .unwrap_or_else(|e| panic!("submit {key} must be accepted: {e}"))
}

#[derive(Clone, Debug)]
struct LastFill {
    order_id: u64,
    symbol: String,
    side: Side,
    price: i64,
    qty: i64,
    cumulative_qty: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RefLot {
    fill_id: u64,
    sequence: u64,
    quantity: i64,
    unit_cost: i64,
    extra_cost_qty: i64,
}

/// Independent integer-paise reference ledger for explicit charged fees.
struct RefLedger {
    starting_capital: i64,
    cash_balance: i64,
    realized_pnl: i64,
    cumulative_fees: i64,
    lots: HashMap<String, VecDeque<RefLot>>,
    next_lot_sequence: u64,
    applied_fill_ids: HashSet<u64>,
}

impl RefLedger {
    fn new(start: Money) -> Self {
        Self {
            starting_capital: start.0,
            cash_balance: start.0,
            realized_pnl: 0,
            cumulative_fees: 0,
            lots: HashMap::new(),
            next_lot_sequence: 1,
            applied_fill_ids: HashSet::new(),
        }
    }

    /// Applies one charged fill and returns `(gross, cash_delta, realized_pnl_delta)`.
    fn apply(
        &mut self,
        fill_id: u64,
        symbol: &str,
        side: Side,
        qty: Qty,
        price: Price,
        fee: Money,
    ) -> (i64, i64, i64) {
        let gross = i128::from(price.0) * i128::from(qty.0);
        let gross_i64 = i64::try_from(gross).expect("gross fits i64");
        match side {
            Side::Buy => {
                let total_cost = gross + i128::from(fee.0);
                let unit_cost =
                    i64::try_from(total_cost / i128::from(qty.0)).expect("unit cost fits i64");
                let extra =
                    i64::try_from(total_cost % i128::from(qty.0)).expect("extra cost fits i64");
                let sequence = self.next_lot_sequence;
                self.next_lot_sequence += 1;
                self.cash_balance = i64::try_from(i128::from(self.cash_balance) - total_cost)
                    .expect("cash fits i64");
                self.cumulative_fees += fee.0;
                self.lots
                    .entry(symbol.to_string())
                    .or_default()
                    .push_back(RefLot {
                        fill_id,
                        sequence,
                        quantity: qty.0,
                        unit_cost,
                        extra_cost_qty: extra,
                    });
                self.applied_fill_ids.insert(fill_id);
                (
                    gross_i64,
                    i64::try_from(-total_cost).expect("cash delta fits i64"),
                    0,
                )
            }
            Side::Sell => {
                let cash_in = gross - i128::from(fee.0);
                let mut remaining = qty.0;
                let mut cost_removed: i128 = 0;
                {
                    let queue = self
                        .lots
                        .get_mut(symbol)
                        .expect("reference lots must exist for sell");
                    while remaining > 0 {
                        let lot = queue.front_mut().expect("reference lot liquidity");
                        let take = remaining.min(lot.quantity);
                        let extra = take.min(lot.extra_cost_qty);
                        cost_removed +=
                            i128::from(take) * i128::from(lot.unit_cost) + i128::from(extra);
                        lot.extra_cost_qty -= extra;
                        lot.quantity -= take;
                        remaining -= take;
                        if lot.quantity == 0 {
                            queue.pop_front();
                        }
                    }
                }
                if self.lots.get(symbol).map(|q| q.is_empty()).unwrap_or(false) {
                    self.lots.remove(symbol);
                }
                let realized = cash_in - cost_removed;
                self.cash_balance =
                    i64::try_from(i128::from(self.cash_balance) + cash_in).expect("cash fits i64");
                self.cumulative_fees += fee.0;
                self.realized_pnl =
                    i64::try_from(i128::from(self.realized_pnl) + realized).expect("pnl fits i64");
                self.applied_fill_ids.insert(fill_id);
                (
                    gross_i64,
                    i64::try_from(cash_in).expect("cash delta fits i64"),
                    i64::try_from(realized).expect("realized fits i64"),
                )
            }
        }
    }

    fn held_qty(&self, symbol: &str) -> i64 {
        self.lots
            .get(symbol)
            .map(|q| {
                let total: i64 = q.iter().map(|l| l.quantity).sum();
                total
            })
            .unwrap_or(0)
    }

    fn cost_basis(&self, symbol: &str) -> Option<i64> {
        // Mirrors production `cost_basis_in`: an absent or flat symbol sums to 0
        // and yields `Some(0)`, not `None`.
        let total: i128 = self
            .lots
            .get(symbol)
            .map(|q| {
                let sum: i128 = q
                    .iter()
                    .map(|l| {
                        i128::from(l.quantity) * i128::from(l.unit_cost)
                            + i128::from(l.extra_cost_qty)
                    })
                    .sum();
                sum
            })
            .unwrap_or(0);
        i64::try_from(total).ok()
    }

    fn lots_for(&self, symbol: &str) -> Vec<RefLot> {
        self.lots
            .get(symbol)
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }
}

fn assert_ref_ledger_matches(oms: &OrderManager, reference: &RefLedger, symbols: &[&str]) {
    assert_eq!(oms.ledger().cash_balance, Money(reference.cash_balance));
    assert_eq!(oms.ledger().realized_pnl, Money(reference.realized_pnl));
    assert_eq!(
        oms.ledger().cumulative_fees,
        Money(reference.cumulative_fees)
    );
    assert_eq!(oms.ledger().applied_fill_ids(), &reference.applied_fill_ids);
    assert_eq!(
        oms.ledger().next_lot_sequence(),
        reference.next_lot_sequence,
        "next lot sequence must match the independent oracle"
    );
    for &symbol in symbols {
        assert_eq!(
            oms.ledger().held_quantity(symbol).0,
            reference.held_qty(symbol)
        );
        assert_eq!(
            oms.ledger().cost_basis(symbol).map(|m| m.0),
            reference.cost_basis(symbol)
        );
        let oms_lots: Vec<RefLot> = oms
            .ledger()
            .lots_for(symbol)
            .into_iter()
            .map(|l| RefLot {
                fill_id: l.fill_id,
                sequence: l.sequence,
                quantity: l.quantity.0,
                unit_cost: l.unit_cost.0,
                extra_cost_qty: l.extra_cost_qty.0,
            })
            .collect();
        assert_eq!(
            oms_lots,
            reference.lots_for(symbol),
            "lot mismatch for {symbol}"
        );
        match oms.ledger().position(symbol) {
            Some(position) => {
                assert_eq!(position.quantity.0, reference.held_qty(symbol));
                let cost = reference.cost_basis(symbol).expect("cost basis fits i64");
                assert_eq!(position.cost_basis.0, cost);
                assert_eq!(
                    position.avg_cost_price,
                    average_price(Money(cost), Qty(position.quantity.0)).expect("avg price")
                );
            }
            None => assert_eq!(reference.held_qty(symbol), 0),
        }
    }
    let total_basis: i128 = reference
        .lots
        .keys()
        .map(|symbol| {
            i128::from(
                reference
                    .cost_basis(symbol.as_str())
                    .expect("cost basis fits i64"),
            )
        })
        .sum();
    assert_eq!(
        i128::from(oms.ledger().cash_balance.0) + total_basis
            - i128::from(oms.ledger().realized_pnl.0),
        i128::from(reference.starting_capital),
        "cash + cost basis - realized P&L must conserve starting capital"
    );
}

/// `LedgerAccount::apply_fill` charges the legacy 20-paise-per-share fee,
/// which is exactly what `LedgerOverlay::stage_charged_fill` stages for legacy
/// orders, so summary/lots/applied-id equality is expected at every step.
fn assert_reference_matches(oms: &OrderManager, reference: &LedgerAccount, symbols: &[&str]) {
    let reserved = oms.total_reserved();
    assert_eq!(
        oms.ledger().summary(reserved, &[], 0, 0),
        reference.summary(reserved, &[], 0, 0),
        "account summary must match direct apply_fill reference"
    );
    assert_eq!(
        oms.ledger().applied_fill_ids(),
        reference.applied_fill_ids(),
        "applied fill id set must match"
    );
    assert_eq!(
        oms.ledger().next_lot_sequence(),
        reference.next_lot_sequence(),
        "next lot sequence must match direct apply_fill reference"
    );
    for &symbol in symbols {
        assert_eq!(
            oms.ledger().lots_for(symbol),
            reference.lots_for(symbol),
            "lot mismatch for {symbol}"
        );
        assert_eq!(
            oms.ledger().position(symbol),
            reference.position(symbol),
            "position mismatch for {symbol}"
        );
        assert_eq!(
            oms.ledger().held_quantity(symbol),
            reference.held_quantity(symbol)
        );
        assert_eq!(
            oms.ledger().cost_basis(symbol),
            reference.cost_basis(symbol)
        );
    }
}

#[derive(Clone, Debug)]
struct OracleOrder {
    symbol: String,
    side: Side,
    limit_price: i64,
    qty: i64,
    filled_qty: i64,
    reserved_capital: i64,
    state: OrderState,
}

/// Independent legacy-policy (`20` paise/share) order + ledger oracle.
struct Oracle {
    ledger: RefLedger,
    orders: HashMap<u64, OracleOrder>,
    active: Vec<u64>,
    total_reserved: i64,
    peak_cost_equity: i64,
}

impl Oracle {
    fn new(start: Money) -> Self {
        Self {
            ledger: RefLedger::new(start),
            orders: HashMap::new(),
            active: Vec::new(),
            total_reserved: 0,
            peak_cost_equity: start.0,
        }
    }

    fn submit(&mut self, order_id: u64, symbol: &str, side: Side, limit_price: i64, qty: i64) {
        let reserved = match side {
            Side::Buy => {
                let unit = i128::from(limit_price) + i128::from(SIMULATED_FEE_PER_SHARE.0);
                i64::try_from(unit * i128::from(qty)).expect("legacy buy reservation fits i64")
            }
            Side::Sell => 0,
        };
        self.total_reserved = self
            .total_reserved
            .checked_add(reserved)
            .expect("legacy total reservation fits i64");
        self.orders.insert(
            order_id,
            OracleOrder {
                symbol: symbol.to_string(),
                side,
                limit_price,
                qty,
                filled_qty: 0,
                reserved_capital: reserved,
                state: OrderState::Accepted,
            },
        );
        self.active.push(order_id);
    }

    /// Applies one legacy fill. Returns `(fee, gross, cash_delta, realized_pnl_delta)`.
    fn apply_fill(
        &mut self,
        fill_id: u64,
        order_id: u64,
        price: i64,
        cumulative: i64,
    ) -> (i64, i64, i64, i64) {
        let (symbol, side, take) = {
            let ord = self
                .orders
                .get(&order_id)
                .unwrap_or_else(|| panic!("oracle order {order_id} must exist"));
            assert!(
                ord.state.is_active(),
                "oracle order {order_id} must be active"
            );
            assert!(
                cumulative > ord.filled_qty && cumulative <= ord.qty,
                "cumulative {cumulative} must advance within order qty for order {order_id}"
            );
            (ord.symbol.clone(), ord.side, cumulative - ord.filled_qty)
        };
        let fee = take
            .checked_mul(SIMULATED_FEE_PER_SHARE.0)
            .expect("legacy fee fits i64");
        let (release, now_filled) = {
            let ord = self
                .orders
                .get_mut(&order_id)
                .unwrap_or_else(|| panic!("oracle order {order_id} must exist"));
            let release = match ord.side {
                Side::Buy => {
                    let unit = i128::from(ord.limit_price) + i128::from(SIMULATED_FEE_PER_SHARE.0);
                    let raw = i64::try_from(unit * i128::from(take)).expect("release fits i64");
                    let release = raw.min(ord.reserved_capital);
                    ord.reserved_capital -= release;
                    release
                }
                Side::Sell => 0,
            };
            ord.filled_qty = cumulative;
            let now_filled = cumulative >= ord.qty;
            ord.state = if now_filled {
                OrderState::Filled
            } else {
                OrderState::PartiallyFilled
            };
            (release, now_filled)
        };
        if now_filled {
            self.active.retain(|id| *id != order_id);
        }
        self.total_reserved = self
            .total_reserved
            .checked_sub(release)
            .expect("oracle total reservation stays non-negative");
        let (gross, cash_delta, realized) =
            self.ledger
                .apply(fill_id, &symbol, side, Qty(take), Price(price), Money(fee));
        let equity = self
            .ledger
            .starting_capital
            .checked_add(self.ledger.realized_pnl)
            .expect("cost-basis equity fits i64");
        self.peak_cost_equity = self.peak_cost_equity.max(equity);
        (fee, gross, cash_delta, realized)
    }

    fn sellable_qty(&self, symbol: &str) -> i64 {
        let reserved: i64 = self
            .active
            .iter()
            .filter_map(|id| self.orders.get(id))
            .filter(|ord| ord.symbol == symbol && ord.side == Side::Sell)
            .map(|ord| ord.qty - ord.filled_qty)
            .sum();
        self.ledger.held_qty(symbol) - reserved
    }
}

fn assert_order_matches(oms: &OrderManager, order_id: u64, expected: &OracleOrder) {
    let order = oms
        .get_order(order_id)
        .unwrap_or_else(|| panic!("order {order_id} must exist"));
    assert_eq!(order.order_id, order_id);
    assert_eq!(order.symbol, expected.symbol);
    assert_eq!(order.side, expected.side);
    assert_eq!(order.price, Price(expected.limit_price));
    assert_eq!(order.qty, Qty(expected.qty));
    assert_eq!(
        order.filled_qty,
        Qty(expected.filled_qty),
        "filled_qty mismatch for order {order_id}"
    );
    assert_eq!(
        order.reserved_capital,
        Money(expected.reserved_capital),
        "reserved_capital mismatch for order {order_id}"
    );
    assert_eq!(
        order.state, expected.state,
        "state mismatch for order {order_id}"
    );
    assert_eq!(order.fee_policy, FeePolicyVersion::LegacyShare20V1);
}

fn assert_journal_orders_match_oracle(oms: &OrderManager, oracle: &Oracle) {
    let recs: Vec<OrderRecord> = oms
        .journal()
        .expect("journal")
        .load_orders()
        .expect("order records");
    assert_eq!(recs.len(), oracle.orders.len());
    for rec in recs {
        let expected = oracle
            .orders
            .get(&rec.id)
            .unwrap_or_else(|| panic!("unexpected persisted order {}", rec.id));
        assert_eq!(rec.symbol, expected.symbol);
        assert_eq!(
            rec.side.as_deref(),
            Some(if expected.side == Side::Buy {
                "Buy"
            } else {
                "Sell"
            })
        );
        assert_eq!(rec.qty, expected.qty);
        assert_eq!(rec.price, expected.limit_price);
        assert_eq!(rec.filled_qty, expected.filled_qty);
        assert_eq!(rec.reserved_amount, expected.reserved_capital);
        assert_eq!(rec.status, expected.state.as_str());
        assert_eq!(rec.fee_policy, FeePolicyVersion::LegacyShare20V1);
    }
}

fn assert_account_record(oms: &OrderManager) {
    let acct = oms
        .journal()
        .expect("journal")
        .load_account()
        .expect("account record")
        .expect("persisted account");
    assert_eq!(acct.cash_balance, oms.ledger().cash_balance.0);
    assert_eq!(acct.realized_pnl, oms.ledger().realized_pnl.0);
    assert_eq!(acct.cumulative_fees, oms.ledger().cumulative_fees.0);
    assert_eq!(acct.reserved_funds, oms.total_reserved().0);
}

fn assert_risk_mirror(oms: &OrderManager, oracle: &Oracle, symbols: &[&str]) {
    let st = oms.risk_engine().get_session_state();
    let ledger = oms.ledger();
    assert_eq!(st.cash_balance, ledger.cash_balance);
    assert_eq!(st.realized_pnl, ledger.realized_pnl);
    assert_eq!(st.daily_pnl, ledger.realized_pnl);
    assert_eq!(st.cumulative_fees, ledger.cumulative_fees);
    assert_eq!(st.reserved_capital, Money(oracle.total_reserved));
    assert_eq!(
        st.max_cost_basis_equity,
        Money(oracle.peak_cost_equity),
        "risk cost-basis peak must match the oracle"
    );
    let expected_positions = symbols
        .iter()
        .filter(|symbol| ledger.position(symbol).is_some())
        .count();
    assert_eq!(st.positions.len(), expected_positions);
    for &symbol in symbols {
        match ledger.position(symbol) {
            Some(position) => {
                let mirrored = st
                    .positions
                    .get(symbol)
                    .unwrap_or_else(|| panic!("risk mirror missing position {symbol}"));
                assert_eq!(mirrored.instrument_id, position.instrument_id);
                assert_eq!(mirrored.quantity, position.quantity);
                assert_eq!(mirrored.cost_basis, position.cost_basis);
                assert_eq!(mirrored.avg_price, position.avg_cost_price);
            }
            None => assert!(
                !st.positions.contains_key(symbol),
                "unexpected risk mirror position {symbol}"
            ),
        }
    }
}

fn assert_full_state(
    oms: &OrderManager,
    oracle: &Oracle,
    reference: &LedgerAccount,
    symbols: &[&str],
) {
    assert_eq!(oms.total_reserved(), Money(oracle.total_reserved));
    assert_ref_ledger_matches(oms, &oracle.ledger, symbols);
    assert_reference_matches(oms, reference, symbols);
    for (order_id, expected) in &oracle.orders {
        assert_order_matches(oms, *order_id, expected);
    }
    assert_risk_mirror(oms, oracle, symbols);
    let journal = oms.journal().expect("journal");
    let fills = journal.load_fills().expect("fills");
    let entries = journal.load_ledger().expect("entries");
    assert_eq!(
        fills.len(),
        oracle.ledger.applied_fill_ids.len(),
        "one journal fill per applied fill"
    );
    assert_eq!(
        entries.len(),
        oracle.ledger.applied_fill_ids.len(),
        "one journal ledger entry per applied fill"
    );
    for fill in &fills {
        assert!(
            oms.ledger().has_applied_fill(fill.id.0),
            "journal fill {} must be applied",
            fill.id.0
        );
    }
    assert_journal_orders_match_oracle(oms, oracle);
    assert_account_record(oms);
}

/// Executes one legacy fill through the public simulation event path,
/// verifies the journal fill/ledger entry against the independent oracle and
/// the direct `LedgerAccount::apply_fill` reference, and updates both.
fn run_fill(
    oms: &mut OrderManager,
    oracle: &mut Oracle,
    reference: &mut LedgerAccount,
    last_fill: &mut Option<LastFill>,
    order_id: u64,
    price: i64,
    take: i64,
    cumulative: i64,
    now_ns: u64,
) {
    let ord = oracle
        .orders
        .get(&order_id)
        .unwrap_or_else(|| panic!("oracle order {order_id} must exist"))
        .clone();
    assert!(take > 0 && take == cumulative - ord.filled_qty);
    let fills_before = oms
        .journal()
        .expect("journal")
        .load_fills()
        .expect("fills")
        .len();
    let entries_before = oms
        .journal()
        .expect("journal")
        .load_ledger()
        .expect("entries")
        .len();
    let ev = fill_event(
        order_id,
        &ord.symbol,
        ord.side,
        price,
        take,
        cumulative,
        now_ns,
    );
    oms.process_simulation_events(&[ev], now_ns)
        .unwrap_or_else(|e| panic!("expected fill to commit for order {order_id}: {e}"));
    let fills = oms.journal().expect("journal").load_fills().expect("fills");
    assert_eq!(
        fills.len(),
        fills_before + 1,
        "fill must append one journal fill"
    );
    let fill: FillRecord = fills.last().expect("fill appended").clone();
    let entries = oms
        .journal()
        .expect("journal")
        .load_ledger()
        .expect("entries");
    assert_eq!(
        entries.len(),
        entries_before + 1,
        "fill must append one ledger entry"
    );
    let entry: LedgerEntry = entries.last().expect("entry appended").clone();
    let (fee, gross, cash_delta, realized) =
        oracle.apply_fill(fill.id.0, order_id, price, cumulative);
    assert_eq!(fill.order_id, order_id);
    assert_eq!(fill.qty, take);
    assert_eq!(fill.price, price);
    assert_eq!(fill.cumulative_qty, Some(cumulative));
    assert_eq!(fill.classification, "SIMULATION_ONLY");
    assert_eq!(
        fill.side.as_deref(),
        Some(if ord.side == Side::Buy { "Buy" } else { "Sell" })
    );
    assert_eq!(fill.fee_amount, Some(fee));
    assert_eq!(
        fill.fee_components,
        Some(FeeBreakdown {
            compatibility: Money(fee),
            ..Default::default()
        })
    );
    assert_eq!(entry.id, fill.id.0);
    assert_eq!(entry.fill_id, fill.id.0);
    assert_eq!(entry.amount, gross);
    assert_eq!(entry.classification, "SIMULATION_ONLY");
    assert_eq!(entry.fee_amount, Some(fee));
    assert_eq!(entry.cash_delta, Some(cash_delta));
    assert_eq!(entry.realized_pnl_delta, Some(realized));
    assert_eq!(
        entry.entry_kind,
        if ord.side == Side::Buy {
            "BuyFill"
        } else {
            "SellFill"
        }
    );
    let effects = reference
        .apply_fill(fill.id.0, &ord.symbol, ord.side, Qty(take), Price(price))
        .expect("reference apply_fill must succeed");
    assert_eq!(effects.fee, Money(fee));
    assert_eq!(effects.gross.0, gross);
    assert_eq!(effects.cash_delta.0, cash_delta);
    assert_eq!(effects.realized_pnl_delta.0, realized);
    assert!(oms.ledger().has_applied_fill(fill.id.0));
    *last_fill = Some(LastFill {
        order_id,
        symbol: ord.symbol,
        side: ord.side,
        price,
        qty: take,
        cumulative_qty: cumulative,
    });
}

fn replay_duplicate(
    oms: &mut OrderManager,
    oracle: &Oracle,
    reference: &LedgerAccount,
    last_fill: &LastFill,
    symbols: &[&str],
    now_ns: u64,
) {
    let fills_before = oms
        .journal()
        .expect("journal")
        .load_fills()
        .expect("fills")
        .len();
    let entries_before = oms
        .journal()
        .expect("journal")
        .load_ledger()
        .expect("entries")
        .len();
    let ev = fill_event(
        last_fill.order_id,
        &last_fill.symbol,
        last_fill.side,
        last_fill.price,
        last_fill.qty,
        last_fill.cumulative_qty,
        now_ns,
    );
    oms.process_simulation_events(&[ev], now_ns)
        .expect("duplicate fill must be an idempotent no-op");
    assert_eq!(
        oms.journal()
            .expect("journal")
            .load_fills()
            .expect("fills")
            .len(),
        fills_before
    );
    assert_eq!(
        oms.journal()
            .expect("journal")
            .load_ledger()
            .expect("entries")
            .len(),
        entries_before
    );
    assert_full_state(oms, oracle, reference, symbols);
}

fn rebuild_reference_from_journal(
    oms: &OrderManager,
    account_id: u64,
    start: Money,
    fills: &[FillRecord],
    entries: &[LedgerEntry],
) -> LedgerAccount {
    let mut reference = LedgerAccount::new(account_id, start);
    for (fill, entry) in fills.iter().zip(entries.iter()) {
        let order = oms
            .get_order(fill.order_id)
            .unwrap_or_else(|| panic!("order {} missing for fill {}", fill.order_id, fill.id.0));
        let side = match fill.side.as_deref() {
            Some("Buy") => Side::Buy,
            Some("Sell") => Side::Sell,
            other => panic!("unexpected fill side {other:?}"),
        };
        assert_eq!(side, order.side);
        assert_eq!(entry.id, fill.id.0);
        assert_eq!(entry.fill_id, fill.id.0);
        let effects = reference
            .apply_fill(
                fill.id.0,
                &order.symbol,
                side,
                Qty(fill.qty),
                Price(fill.price),
            )
            .expect("reference apply_fill must succeed");
        assert_eq!(
            effects.fee,
            Money(fill.fee_amount.expect("fee_amount present"))
        );
        assert_eq!(effects.gross.0, entry.amount);
        assert_eq!(
            effects.cash_delta.0,
            entry.cash_delta.expect("cash_delta present")
        );
        assert_eq!(
            effects.realized_pnl_delta.0,
            entry
                .realized_pnl_delta
                .expect("realized_pnl_delta present")
        );
        assert_eq!(
            entry.entry_kind,
            if side == Side::Buy {
                "BuyFill"
            } else {
                "SellFill"
            }
        );
    }
    reference
}

fn run_seeded_differential(seed: u64) {
    let symbols = ["RELIANCE", "TCS", "INFY"];
    let base_bid = [250_000_i64, 350_000, 150_000];
    let base_ask = [250_100_i64, 350_100, 150_100];
    let start = Money(50_000_000);
    let session_id = 8_801;
    let account_id = 9_801;
    let db = tmp_db(&format!("seeded-{seed}"));
    let cfg = risk_config(start, session_id);
    let mut oms = OrderManager::new_with_account(
        cfg.clone(),
        Some(db.clone()),
        session_id,
        account_id,
        start,
        1_000_000,
    )
    .expect("oms creation must succeed");
    oms.set_session_status(SessionStatus::Open);
    let mut oracle = Oracle::new(start);
    let mut reference = LedgerAccount::new(account_id, start);
    let mut rng = Rng(seed ^ 0x5EED_0004_B001);
    let mut key_seq = 0_u64;
    let mut last_fill: Option<LastFill> = None;
    let (normalizer, bindings) = make_normalizer(
        &[
            (symbols[0], base_bid[0], base_ask[0]),
            (symbols[1], base_bid[1], base_ask[1]),
            (symbols[2], base_bid[2], base_ask[2]),
        ],
        1_000,
    );
    let fill_offsets = [0_i64, 10, 25];

    for step in 0..120_u64 {
        let now_ns = 1_000_000_000 + step * 1_000_000 + seed * 10_000_000;
        let submit_roll = rng.range(100);
        let should_submit =
            oracle.active.len() < 2 || (submit_roll < 45 && oracle.active.len() < 6);
        if should_submit {
            let idx = rng.range(symbols.len());
            let symbol = symbols[idx];
            let sellable = oracle.sellable_qty(symbol);
            let side = if sellable > 0 && rng.range(100) < 40 {
                Side::Sell
            } else {
                Side::Buy
            };
            let (qty, limit) = match side {
                Side::Buy => (1 + rng.range(6) as i64, base_ask[idx]),
                Side::Sell => {
                    let cap = sellable.min(5).max(1);
                    (1 + rng.range(cap as usize) as i64, base_bid[idx])
                }
            };
            key_seq += 1;
            let key = format!("t1-{seed}-{key_seq}");
            let order_id = submit_order(
                &mut oms,
                &normalizer,
                &bindings,
                symbol,
                &key,
                side,
                limit,
                qty,
                now_ns,
            );
            oracle.submit(order_id, symbol, side, limit, qty);
            assert_order_matches(
                &oms,
                order_id,
                oracle
                    .orders
                    .get(&order_id)
                    .expect("oracle order must exist"),
            );
            assert_full_state(&oms, &oracle, &reference, &symbols);
        } else {
            let pick = rng.range(oracle.active.len());
            let order_id = oracle.active[pick];
            let ord = oracle
                .orders
                .get(&order_id)
                .expect("oracle order must exist")
                .clone();
            let remaining = ord.qty - ord.filled_qty;
            let take = if remaining > 1 && rng.range(3) != 0 {
                1 + rng.range((remaining - 1) as usize) as i64
            } else {
                remaining
            };
            let offset = fill_offsets[rng.range(fill_offsets.len())];
            let price = match ord.side {
                Side::Buy => ord.limit_price - offset,
                Side::Sell => ord.limit_price + offset,
            };
            let cumulative = ord.filled_qty + take;
            run_fill(
                &mut oms,
                &mut oracle,
                &mut reference,
                &mut last_fill,
                order_id,
                price,
                take,
                cumulative,
                now_ns,
            );
            assert_full_state(&oms, &oracle, &reference, &symbols);
        }
        if step % 9 == 8 {
            if let Some(lf) = &last_fill {
                replay_duplicate(
                    &mut oms,
                    &oracle,
                    &reference,
                    lf,
                    &symbols,
                    now_ns + 500_000,
                );
            }
        }
    }

    assert!(
        oracle.ledger.applied_fill_ids.len() > 20,
        "seed {seed} must produce a meaningful number of fills"
    );

    // Deterministic drain: fully fill every remaining active order at its
    // limit price so the trailing persisted risk snapshot and recomputed
    // active-buy reservations are mutually consistent for `recover`.
    let mut drain_ns = 1_000_000_000 + 500 * 1_000_000 + seed * 10_000_000;
    while let Some(order_id) = oracle.active.first().copied() {
        let ord = oracle
            .orders
            .get(&order_id)
            .expect("oracle order must exist")
            .clone();
        let remaining = ord.qty - ord.filled_qty;
        assert!(remaining > 0);
        drain_ns += 1_000_000;
        run_fill(
            &mut oms,
            &mut oracle,
            &mut reference,
            &mut last_fill,
            order_id,
            ord.limit_price,
            remaining,
            ord.qty,
            drain_ns,
        );
        assert_full_state(&oms, &oracle, &reference, &symbols);
    }
    assert!(oracle.active.is_empty());
    assert_eq!(oms.total_reserved(), Money::ZERO);

    let pre_summary = oms.ledger().summary(oms.total_reserved(), &[], 0, 0);
    let pre_orders: Vec<(u64, Order)> = {
        let mut ids: Vec<u64> = oracle.orders.keys().copied().collect();
        ids.sort_unstable();
        ids.into_iter()
            .map(|id| (id, oms.get_order(id).expect("order must exist").clone()))
            .collect()
    };
    let pre_risk = oms.risk_engine().get_session_state();
    let pre_fill_count = oms
        .journal()
        .expect("journal")
        .load_fills()
        .expect("fills")
        .len();
    let pre_entry_count = oms
        .journal()
        .expect("journal")
        .load_ledger()
        .expect("entries")
        .len();
    assert_eq!(pre_fill_count, oracle.ledger.applied_fill_ids.len());
    assert_eq!(pre_fill_count, pre_entry_count);
    drop(oms);

    let mut recovered =
        OrderManager::recover(cfg, db.clone(), session_id, account_id, 2_000_000_000)
            .expect("restart recovery must succeed");
    assert!(
        !recovered.is_recovery_blocked(),
        "recovery must not be blocked: {:?}",
        recovered.recovery_error()
    );
    assert_eq!(
        recovered
            .ledger()
            .summary(recovered.total_reserved(), &[], 0, 0),
        pre_summary,
        "summary must survive restart unchanged"
    );
    assert_eq!(
        recovered.ledger().applied_fill_ids(),
        &oracle.ledger.applied_fill_ids,
        "applied fill ids must survive restart unchanged"
    );
    assert_full_state(&recovered, &oracle, &reference, &symbols);
    for (order_id, pre_order) in &pre_orders {
        let post_order = recovered
            .get_order(*order_id)
            .unwrap_or_else(|| panic!("recovered order {order_id} missing"));
        assert_eq!(
            post_order, pre_order,
            "order {order_id} must survive restart unchanged"
        );
    }
    let post_risk = recovered.risk_engine().get_session_state();
    assert_eq!(post_risk.cash_balance, pre_risk.cash_balance);
    assert_eq!(post_risk.reserved_capital, pre_risk.reserved_capital);
    assert_eq!(post_risk.realized_pnl, pre_risk.realized_pnl);
    assert_eq!(post_risk.daily_pnl, pre_risk.daily_pnl);
    assert_eq!(post_risk.cumulative_fees, pre_risk.cumulative_fees);
    assert_eq!(
        post_risk.max_cost_basis_equity,
        pre_risk.max_cost_basis_equity
    );
    assert_eq!(post_risk.max_peak_equity, pre_risk.max_peak_equity);
    assert_eq!(post_risk.positions.len(), pre_risk.positions.len());
    for (symbol, pre_position) in &pre_risk.positions {
        let post_position = post_risk
            .positions
            .get(symbol)
            .unwrap_or_else(|| panic!("recovered risk position {symbol} missing"));
        assert_eq!(post_position.instrument_id, pre_position.instrument_id);
        assert_eq!(post_position.quantity, pre_position.quantity);
        assert_eq!(post_position.cost_basis, pre_position.cost_basis);
        assert_eq!(post_position.avg_price, pre_position.avg_price);
    }
    assert_eq!(
        recovered
            .journal()
            .expect("journal")
            .load_fills()
            .expect("fills")
            .len(),
        pre_fill_count
    );
    assert_eq!(
        recovered
            .journal()
            .expect("journal")
            .load_ledger()
            .expect("entries")
            .len(),
        pre_entry_count
    );
    assert_eq!(recovered.order_count(), pre_orders.len());

    drop(recovered);
    cleanup_db(&db);
}

#[test]
fn seeded_simulation_fills_match_integer_oracle_and_direct_ledger_reference() {
    for seed in [0x04B0_0001_u64, 0x04B0_0002, 0x04B0_0003] {
        run_seeded_differential(seed);
    }
}

#[test]
fn sell_side_fifo_multi_lot_extra_cost_and_partial_fill_conservation() {
    // Part A: exact integer-paise legacy fixture through the public fill path.
    let start = Money(10_000_000);
    let session_id = 8_802;
    let account_id = 9_802;
    let db = tmp_db("legacy-fifo");
    let mut oms = OrderManager::new_with_account(
        risk_config(start, session_id),
        Some(db.clone()),
        session_id,
        account_id,
        start,
        1_000_000,
    )
    .expect("oms creation must succeed");
    oms.set_session_status(SessionStatus::Open);
    let (normalizer, bindings) = norm("RELIANCE", 9_999, 10_001, 1_000);
    let mut oracle = Oracle::new(start);
    let mut reference = LedgerAccount::new(account_id, start);
    let mut last_fill: Option<LastFill> = None;
    let symbols = ["RELIANCE"];

    // Buy 10 @ 10,000 (fills 4 + 6).
    let buy1 = submit_order(
        &mut oms,
        &normalizer,
        &bindings,
        "RELIANCE",
        "t2-buy-1",
        Side::Buy,
        10_000,
        10,
        1_000_000,
    );
    assert_eq!(buy1, 1);
    oracle.submit(buy1, "RELIANCE", Side::Buy, 10_000, 10);
    assert_full_state(&oms, &oracle, &reference, &symbols);
    run_fill(
        &mut oms,
        &mut oracle,
        &mut reference,
        &mut last_fill,
        buy1,
        10_000,
        4,
        4,
        2_000_000,
    );
    assert_full_state(&oms, &oracle, &reference, &symbols);
    assert_eq!(oms.ledger().cumulative_fees, Money(80));
    assert_eq!(oms.ledger().lots_for("RELIANCE").len(), 1);
    assert_eq!(oms.ledger().lots_for("RELIANCE")[0].sequence, 1);
    assert_eq!(oms.ledger().lots_for("RELIANCE")[0].quantity, Qty(4));
    assert_eq!(
        oms.get_order(buy1).expect("order").state,
        OrderState::PartiallyFilled
    );
    assert_eq!(
        oms.get_order(buy1).expect("order").reserved_capital,
        Money(60_120)
    );
    run_fill(
        &mut oms,
        &mut oracle,
        &mut reference,
        &mut last_fill,
        buy1,
        10_000,
        6,
        10,
        3_000_000,
    );
    assert_full_state(&oms, &oracle, &reference, &symbols);
    assert_eq!(oms.ledger().cumulative_fees, Money(200));
    assert_eq!(
        oms.get_order(buy1).expect("order").state,
        OrderState::Filled
    );
    assert_eq!(
        oms.get_order(buy1).expect("order").reserved_capital,
        Money::ZERO
    );
    assert_eq!(oms.ledger().lots_for("RELIANCE").len(), 2);

    // Buy 5 @ 10,100 (single lot, distinct unit cost 10,120).
    let buy2 = submit_order(
        &mut oms,
        &normalizer,
        &bindings,
        "RELIANCE",
        "t2-buy-2",
        Side::Buy,
        10_100,
        5,
        4_000_000,
    );
    assert_eq!(buy2, 2);
    oracle.submit(buy2, "RELIANCE", Side::Buy, 10_100, 5);
    assert_full_state(&oms, &oracle, &reference, &symbols);
    run_fill(
        &mut oms,
        &mut oracle,
        &mut reference,
        &mut last_fill,
        buy2,
        10_100,
        5,
        5,
        5_000_000,
    );
    assert_full_state(&oms, &oracle, &reference, &symbols);
    assert_eq!(oms.ledger().cumulative_fees, Money(300));
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty(15));
    assert_eq!(oms.ledger().lots_for("RELIANCE").len(), 3);
    assert_eq!(oms.total_reserved(), Money::ZERO);

    // Sell 12 @ 10,200 (fills 3 + 9); consumes lots FIFO across three lots.
    let sell = submit_order(
        &mut oms,
        &normalizer,
        &bindings,
        "RELIANCE",
        "t2-sell",
        Side::Sell,
        10_200,
        12,
        6_000_000,
    );
    assert_eq!(sell, 3);
    oracle.submit(sell, "RELIANCE", Side::Sell, 10_200, 12);
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(3));
    assert_full_state(&oms, &oracle, &reference, &symbols);

    run_fill(
        &mut oms,
        &mut oracle,
        &mut reference,
        &mut last_fill,
        sell,
        10_200,
        3,
        3,
        7_000_000,
    );
    assert_full_state(&oms, &oracle, &reference, &symbols);
    assert_eq!(oms.ledger().realized_pnl, Money(480));
    assert_eq!(oms.ledger().cumulative_fees, Money(360));
    assert_eq!(oms.ledger().cash_balance, Money(9_879_740));
    let lots = oms.ledger().lots_for("RELIANCE");
    assert_eq!(lots.len(), 3);
    assert_eq!(lots[0].quantity, Qty(1));
    assert_eq!(lots[0].unit_cost, Price(10_020));
    assert_eq!(lots[1].quantity, Qty(6));
    assert_eq!(lots[2].quantity, Qty(5));
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty(12));
    assert_eq!(
        oms.get_order(sell).expect("order").state,
        OrderState::PartiallyFilled
    );
    assert_eq!(oms.get_order(sell).expect("order").filled_qty, Qty(3));
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(3));

    run_fill(
        &mut oms,
        &mut oracle,
        &mut reference,
        &mut last_fill,
        sell,
        10_200,
        9,
        12,
        8_000_000,
    );
    assert_full_state(&oms, &oracle, &reference, &symbols);

    // Exact final legacy accounting: cash 9,971,360; fees 540; net real +1,720;
    // remaining lot seq 3 qty 3 at unit 10,120; basis 30,360.
    assert_eq!(oms.ledger().cash_balance, Money(9_971_360));
    assert_eq!(oms.ledger().cumulative_fees, Money(540));
    assert_eq!(oms.ledger().realized_pnl, Money(1_720));
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty(3));
    assert_eq!(oms.ledger().cost_basis("RELIANCE"), Some(Money(30_360)));
    let position = oms
        .ledger()
        .position("RELIANCE")
        .expect("remaining position");
    assert_eq!(position.quantity, Qty(3));
    assert_eq!(position.cost_basis, Money(30_360));
    assert_eq!(position.avg_cost_price, Price(10_120));
    let lots = oms.ledger().lots_for("RELIANCE");
    assert_eq!(lots.len(), 1);
    assert_eq!(lots[0].sequence, 3);
    assert_eq!(lots[0].quantity, Qty(3));
    assert_eq!(lots[0].unit_cost, Price(10_120));
    assert_eq!(lots[0].extra_cost_qty, Qty(0));
    assert_eq!(oms.ledger().next_lot_sequence(), 4);
    assert_eq!(oms.total_reserved(), Money::ZERO);
    for order_id in [buy1, buy2, sell] {
        let order = oms.get_order(order_id).expect("order must exist");
        assert_eq!(order.state, OrderState::Filled);
        assert_eq!(order.reserved_capital, Money::ZERO);
        assert_eq!(order.filled_qty, order.qty);
    }
    let st = oms.risk_engine().get_session_state();
    assert_eq!(st.cash_balance, Money(9_971_360));
    assert_eq!(st.realized_pnl, Money(1_720));
    assert_eq!(st.daily_pnl, Money(1_720));
    assert_eq!(st.cumulative_fees, Money(540));
    assert_eq!(st.reserved_capital, Money::ZERO);
    assert_eq!(st.max_cost_basis_equity, Money(10_001_720));
    let risk_position = st.positions.get("RELIANCE").expect("risk position");
    assert_eq!(risk_position.quantity, Qty(3));
    assert_eq!(risk_position.cost_basis, Money(30_360));
    assert_eq!(risk_position.avg_price, Price(10_120));

    // Partial-fill conservation: per-order fill quantities and fees sum to the
    // order totals; journal fill count equals ledger entry count.
    let fills = oms.journal().expect("journal").load_fills().expect("fills");
    let entries = oms
        .journal()
        .expect("journal")
        .load_ledger()
        .expect("entries");
    assert_eq!(fills.len(), 5);
    assert_eq!(entries.len(), 5);
    let mut per_order: HashMap<u64, (i64, i64)> = HashMap::new();
    for fill in &fills {
        let slot = per_order.entry(fill.order_id).or_insert((0, 0));
        slot.0 += fill.qty;
        slot.1 += fill.fee_amount.expect("fee_amount");
    }
    assert_eq!(per_order.get(&buy1), Some(&(10, 200)));
    assert_eq!(per_order.get(&buy2), Some(&(5, 100)));
    assert_eq!(per_order.get(&sell), Some(&(12, 240)));

    drop(oms);
    cleanup_db(&db);

    // Part B: NSE intraday estimate policy exercises non-zero extra_cost_qty
    // lot remainders and per-order cumulative FeeProgress.
    let policy = FeePolicyVersion::NseCashIntradayEstimate2026V1;
    let start = Money(10_000_000);
    let session_id = 8_806;
    let account_id = 9_806;
    let db = tmp_db("nse-extra-cost");
    let mut oms = OrderManager::new_with_account(
        risk_config(start, session_id),
        Some(db.clone()),
        session_id,
        account_id,
        start,
        1_000_000,
    )
    .expect("oms creation must succeed");
    oms.set_session_status(SessionStatus::Open);
    oms.set_validated_fee_policy(policy);
    let (normalizer, bindings) = norm("RELIANCE", 9_999, 10_001, 1_000);
    let mut reference = RefLedger::new(start);
    let mut progress: HashMap<u64, FeeProgress> = HashMap::new();
    let candidate_prices = [10_001_i64, 10_000, 9_998, 9_999];
    let candidate_qtys = [3_i64, 4, 5, 6, 7, 2];
    let (p1, q1, unit1, extra1) =
        pick_nse_buy_candidate(policy, &candidate_prices, &candidate_qtys, None);
    let (p2, q2, unit2, extra2) =
        pick_nse_buy_candidate(policy, &candidate_prices, &candidate_qtys, Some(unit1));
    assert!(extra1 > 0 && extra2 > 0);
    assert_ne!(unit1, unit2);
    assert!(q1 >= 2 && q2 >= 2);

    let buy1 = submit_order(
        &mut oms,
        &normalizer,
        &bindings,
        "RELIANCE",
        "nse-buy-1",
        Side::Buy,
        10_001,
        q1,
        10_000_000,
    );
    assert_eq!(buy1, 1);
    execute_nse_fill(
        &mut oms,
        &mut reference,
        &mut progress,
        buy1,
        "RELIANCE",
        Side::Buy,
        p1,
        q1,
        q1,
        11_000_000,
    );
    let lots = oms.ledger().lots_for("RELIANCE");
    assert_eq!(lots.len(), 1);
    assert_eq!(lots[0].sequence, 1);
    assert_eq!(lots[0].quantity, Qty(q1));
    assert_eq!(lots[0].unit_cost, Price(unit1));
    assert_eq!(lots[0].extra_cost_qty, Qty(extra1));
    assert!(lots[0].extra_cost_qty.0 > 0);
    assert_ref_ledger_matches(&oms, &reference, &["RELIANCE"]);

    let buy2 = submit_order(
        &mut oms,
        &normalizer,
        &bindings,
        "RELIANCE",
        "nse-buy-2",
        Side::Buy,
        10_001,
        q2,
        12_000_000,
    );
    assert_eq!(buy2, 2);
    execute_nse_fill(
        &mut oms,
        &mut reference,
        &mut progress,
        buy2,
        "RELIANCE",
        Side::Buy,
        p2,
        q2,
        q2,
        13_000_000,
    );
    let lots = oms.ledger().lots_for("RELIANCE");
    assert_eq!(lots.len(), 2);
    assert_eq!(lots[1].sequence, 2);
    assert_eq!(lots[1].quantity, Qty(q2));
    assert_eq!(lots[1].unit_cost, Price(unit2));
    assert_eq!(lots[1].extra_cost_qty, Qty(extra2));
    assert!(lots[1].extra_cost_qty.0 > 0);
    let expected_basis = q1
        .checked_mul(unit1)
        .and_then(|v| v.checked_add(extra1))
        .and_then(|v| v.checked_add(q2.checked_mul(unit2)?))
        .and_then(|v| v.checked_add(extra2))
        .expect("expected basis fits i64");
    assert_eq!(
        oms.ledger().cost_basis("RELIANCE"),
        Some(Money(expected_basis))
    );
    assert_ref_ledger_matches(&oms, &reference, &["RELIANCE"]);

    let holdings = q1 + q2;
    let sell_qty = q1 + 1;
    assert!(
        sell_qty < holdings,
        "sell must remain a partial exit of lot 2"
    );
    let sell = submit_order(
        &mut oms,
        &normalizer,
        &bindings,
        "RELIANCE",
        "nse-sell",
        Side::Sell,
        9_999,
        sell_qty,
        14_000_000,
    );
    assert_eq!(sell, 3);
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(q2 - 1));

    // Partial sell of 1 unit consumes one extra paise from lot 1 first.
    // (`extra1 > 0` is asserted above; `min(1, extra1) == 1`.)
    execute_nse_fill(
        &mut oms,
        &mut reference,
        &mut progress,
        sell,
        "RELIANCE",
        Side::Sell,
        10_000,
        1,
        1,
        15_000_000,
    );
    let lots = oms.ledger().lots_for("RELIANCE");
    assert_eq!(lots.len(), 2);
    assert_eq!(lots[0].quantity, Qty(q1 - 1));
    assert_eq!(lots[0].unit_cost, Price(unit1));
    assert_eq!(lots[0].extra_cost_qty, Qty(extra1 - extra1.min(1)));
    assert_eq!(lots[1].quantity, Qty(q2));
    assert_eq!(lots[1].extra_cost_qty, Qty(extra2));
    assert_eq!(
        oms.get_order(sell).expect("order").state,
        OrderState::PartiallyFilled
    );
    assert_eq!(oms.get_order(sell).expect("order").filled_qty, Qty(1));
    assert_ref_ledger_matches(&oms, &reference, &["RELIANCE"]);

    // Remaining sell quantity of q1 drains lot 1 (q1-1 units) and consumes
    // one extra paise from lot 2 (`extra2 > 0`, so `min(1, extra2) == 1`).
    execute_nse_fill(
        &mut oms,
        &mut reference,
        &mut progress,
        sell,
        "RELIANCE",
        Side::Sell,
        10_000,
        sell_qty - 1,
        sell_qty,
        16_000_000,
    );
    let lots = oms.ledger().lots_for("RELIANCE");
    assert_eq!(lots.len(), 1);
    assert_eq!(lots[0].sequence, 2);
    assert_eq!(lots[0].quantity, Qty(q2 - 1));
    assert_eq!(lots[0].unit_cost, Price(unit2));
    assert_eq!(lots[0].extra_cost_qty, Qty(extra2 - extra2.min(1)));
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty(q2 - 1));
    assert_eq!(oms.ledger().next_lot_sequence(), 3);
    assert_eq!(oms.total_reserved(), Money::ZERO);
    for order_id in [buy1, buy2, sell] {
        let order = oms.get_order(order_id).expect("order must exist");
        assert_eq!(order.state, OrderState::Filled);
        assert_eq!(order.reserved_capital, Money::ZERO);
        assert_eq!(order.filled_qty, order.qty);
    }
    assert_ref_ledger_matches(&oms, &reference, &["RELIANCE"]);
    let st = oms.risk_engine().get_session_state();
    assert_eq!(st.cash_balance, oms.ledger().cash_balance);
    assert_eq!(st.realized_pnl, oms.ledger().realized_pnl);
    assert_eq!(st.daily_pnl, oms.ledger().realized_pnl);
    assert_eq!(st.cumulative_fees, oms.ledger().cumulative_fees);
    assert_eq!(st.reserved_capital, Money::ZERO);
    let risk_position = st.positions.get("RELIANCE").expect("risk position");
    assert_eq!(risk_position.quantity, Qty(q2 - 1));
    assert_eq!(
        risk_position.cost_basis,
        oms.ledger()
            .cost_basis("RELIANCE")
            .expect("remaining basis")
    );
    assert_eq!(
        oms.journal()
            .expect("journal")
            .load_fills()
            .expect("fills")
            .len(),
        4
    );
    assert_eq!(
        oms.journal()
            .expect("journal")
            .load_ledger()
            .expect("entries")
            .len(),
        4
    );

    drop(oms);
    cleanup_db(&db);
}

fn nse_preview(
    policy: FeePolicyVersion,
    side: Side,
    prior: FeeProgress,
    price: i64,
    qty: i64,
) -> (FeeProgress, FeeBreakdown, i64) {
    let (next, breakdown) = policy
        .preview_fill(side, prior, Price(price), Qty(qty))
        .unwrap_or_else(|| {
            panic!("NSE preview must succeed for side {side:?} price {price} qty {qty}")
        });
    let total = breakdown.total().expect("NSE fee breakdown total").0;
    (next, breakdown, total)
}

fn pick_nse_buy_candidate(
    policy: FeePolicyVersion,
    prices: &[i64],
    qtys: &[i64],
    exclude_unit: Option<i64>,
) -> (i64, i64, i64, i64) {
    for &price in prices {
        for &qty in qtys {
            let (_, _, fee) = nse_preview(policy, Side::Buy, FeeProgress::default(), price, qty);
            let total = price
                .checked_mul(qty)
                .and_then(|gross| gross.checked_add(fee))
                .expect("buy total fits i64");
            let unit = total / qty;
            let extra = total % qty;
            if extra > 0 && Some(unit) != exclude_unit {
                return (price, qty, unit, extra);
            }
        }
    }
    panic!("no NSE buy candidate produced a non-zero extra_cost_qty remainder");
}

#[allow(clippy::too_many_arguments)]
fn execute_nse_fill(
    oms: &mut OrderManager,
    reference: &mut RefLedger,
    progress: &mut HashMap<u64, FeeProgress>,
    order_id: u64,
    symbol: &str,
    side: Side,
    price: i64,
    take: i64,
    cumulative: i64,
    now_ns: u64,
) -> (i64, i64) {
    let policy = FeePolicyVersion::NseCashIntradayEstimate2026V1;
    let prior = progress.get(&order_id).copied().unwrap_or_default();
    let (next, breakdown, fee) = nse_preview(policy, side, prior, price, take);
    assert_eq!(next.executed_qty, Qty(cumulative));
    let fills_before = oms
        .journal()
        .expect("journal")
        .load_fills()
        .expect("fills")
        .len();
    let entries_before = oms
        .journal()
        .expect("journal")
        .load_ledger()
        .expect("entries")
        .len();
    let ev = fill_event(order_id, symbol, side, price, take, cumulative, now_ns);
    oms.process_simulation_events(&[ev], now_ns)
        .unwrap_or_else(|e| panic!("NSE fill for order {order_id} must commit: {e}"));
    let fills = oms.journal().expect("journal").load_fills().expect("fills");
    assert_eq!(fills.len(), fills_before + 1);
    let fill: FillRecord = fills.last().expect("fill appended").clone();
    let entries = oms
        .journal()
        .expect("journal")
        .load_ledger()
        .expect("entries");
    assert_eq!(entries.len(), entries_before + 1);
    let entry: LedgerEntry = entries.last().expect("entry appended").clone();
    assert_eq!(fill.order_id, order_id);
    assert_eq!(fill.qty, take);
    assert_eq!(fill.price, price);
    assert_eq!(fill.cumulative_qty, Some(cumulative));
    assert_eq!(fill.classification, "SIMULATION_ONLY");
    assert_eq!(
        fill.side.as_deref(),
        Some(if side == Side::Buy { "Buy" } else { "Sell" })
    );
    assert_eq!(fill.fee_amount, Some(fee));
    assert_eq!(fill.fee_components, Some(breakdown));
    let (gross, cash_delta, realized) =
        reference.apply(fill.id.0, symbol, side, Qty(take), Price(price), Money(fee));
    assert_eq!(entry.id, fill.id.0);
    assert_eq!(entry.fill_id, fill.id.0);
    assert_eq!(entry.amount, gross);
    assert_eq!(entry.classification, "SIMULATION_ONLY");
    assert_eq!(entry.fee_amount, Some(fee));
    assert_eq!(entry.cash_delta, Some(cash_delta));
    assert_eq!(entry.realized_pnl_delta, Some(realized));
    assert_eq!(
        entry.entry_kind,
        if side == Side::Buy {
            "BuyFill"
        } else {
            "SellFill"
        }
    );
    progress.insert(order_id, next);
    (fee, realized)
}

struct Baseline {
    order: Order,
    ledger_cash: Money,
    ledger_fees: Money,
    ledger_realized: Money,
    ledger_applied: usize,
    ledger_lots: usize,
    ledger_next_seq: u64,
    total_reserved: Money,
    risk_cash: Money,
    risk_reserved: Money,
    risk_fees: Money,
    risk_realized: Money,
    risk_daily: Money,
    risk_positions: usize,
    risk_cost_peak: Money,
    risk_mtm_peak: Money,
    risk_rec: RiskStateRecord,
    journal_fills: usize,
    journal_entries: usize,
    journal_lots: usize,
}

fn capture_baseline(oms: &OrderManager, session_id: u64, order_id: u64) -> Baseline {
    let journal = oms.journal().expect("journal");
    let st = oms.risk_engine().get_session_state();
    Baseline {
        order: oms
            .get_order(order_id)
            .unwrap_or_else(|| panic!("order {order_id} must exist"))
            .clone(),
        ledger_cash: oms.ledger().cash_balance,
        ledger_fees: oms.ledger().cumulative_fees,
        ledger_realized: oms.ledger().realized_pnl,
        ledger_applied: oms.ledger().applied_fill_ids().len(),
        ledger_lots: oms.ledger().lots_for("RELIANCE").len() + oms.ledger().lots_for("TCS").len(),
        ledger_next_seq: oms.ledger().next_lot_sequence(),
        total_reserved: oms.total_reserved(),
        risk_cash: st.cash_balance,
        risk_reserved: st.reserved_capital,
        risk_fees: st.cumulative_fees,
        risk_realized: st.realized_pnl,
        risk_daily: st.daily_pnl,
        risk_positions: st.positions.len(),
        risk_cost_peak: st.max_cost_basis_equity,
        risk_mtm_peak: st.max_peak_equity,
        risk_rec: journal
            .load_risk_state(session_id)
            .expect("risk state load")
            .expect("persisted risk state must exist"),
        journal_fills: journal.load_fills().expect("fills").len(),
        journal_entries: journal.load_ledger().expect("entries").len(),
        journal_lots: journal.load_lots().expect("lots").len(),
    }
}

fn assert_baseline_unchanged(
    oms: &OrderManager,
    session_id: u64,
    order_id: u64,
    baseline: &Baseline,
) {
    let current = capture_baseline(oms, session_id, order_id);
    assert_eq!(
        current.order, baseline.order,
        "order must be unchanged after rejected fill"
    );
    assert_eq!(current.ledger_cash, baseline.ledger_cash);
    assert_eq!(current.ledger_fees, baseline.ledger_fees);
    assert_eq!(current.ledger_realized, baseline.ledger_realized);
    assert_eq!(current.ledger_applied, baseline.ledger_applied);
    assert_eq!(current.ledger_lots, baseline.ledger_lots);
    assert_eq!(current.ledger_next_seq, baseline.ledger_next_seq);
    assert_eq!(current.total_reserved, baseline.total_reserved);
    assert_eq!(current.risk_cash, baseline.risk_cash);
    assert_eq!(current.risk_reserved, baseline.risk_reserved);
    assert_eq!(current.risk_fees, baseline.risk_fees);
    assert_eq!(current.risk_realized, baseline.risk_realized);
    assert_eq!(current.risk_daily, baseline.risk_daily);
    assert_eq!(current.risk_positions, baseline.risk_positions);
    assert_eq!(current.risk_cost_peak, baseline.risk_cost_peak);
    assert_eq!(current.risk_mtm_peak, baseline.risk_mtm_peak);
    assert_eq!(current.risk_rec.session_id, baseline.risk_rec.session_id);
    assert_eq!(
        current.risk_rec.emergency_locked,
        baseline.risk_rec.emergency_locked
    );
    assert_eq!(
        current.risk_rec.daily_realized_pnl,
        baseline.risk_rec.daily_realized_pnl
    );
    assert_eq!(
        current.risk_rec.realized_pnl,
        baseline.risk_rec.realized_pnl
    );
    assert_eq!(
        current.risk_rec.max_peak_equity,
        baseline.risk_rec.max_peak_equity
    );
    assert_eq!(
        current.risk_rec.max_cost_basis_equity,
        baseline.risk_rec.max_cost_basis_equity
    );
    assert_eq!(
        current.risk_rec.cash_balance,
        baseline.risk_rec.cash_balance
    );
    assert_eq!(
        current.risk_rec.reserved_funds,
        baseline.risk_rec.reserved_funds
    );
    assert_eq!(
        current.risk_rec.cumulative_fees,
        baseline.risk_rec.cumulative_fees
    );
    assert_eq!(current.journal_fills, baseline.journal_fills);
    assert_eq!(current.journal_entries, baseline.journal_entries);
    assert_eq!(current.journal_lots, baseline.journal_lots);
}

#[test]
fn failed_fill_leaves_ledger_orders_reservations_journal_and_risk_unchanged() {
    let start = Money(1_000_000);
    let session_id = 8_803;
    let account_id = 9_803;
    let db = tmp_db("rollback");
    let mut oms = OrderManager::new_with_account(
        risk_config(start, session_id),
        Some(db.clone()),
        session_id,
        account_id,
        start,
        1_000_000,
    )
    .expect("oms creation must succeed");
    oms.set_session_status(SessionStatus::Open);
    let (normalizer, bindings) = norm("RELIANCE", 9_999, 10_001, 1_000);

    // Reserve 99 * (10,000 + 20) = 991,980 of the 1,000,000 starting cash.
    let order_id = submit_order(
        &mut oms,
        &normalizer,
        &bindings,
        "RELIANCE",
        "t3-buy",
        Side::Buy,
        10_000,
        99,
        1_000_000,
    );
    assert_eq!(order_id, 1);
    assert_eq!(oms.total_reserved(), Money(991_980));
    let order = oms.get_order(order_id).expect("order must exist");
    assert_eq!(order.state, OrderState::Accepted);
    assert_eq!(order.filled_qty, Qty(0));
    assert_eq!(order.reserved_capital, Money(991_980));
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(0));
    let baseline = capture_baseline(&oms, session_id, order_id);

    // Reachable rollback path 1: the staged fill succeeds inside the overlay,
    // then the post-fill reservation check fails. Cash after the fill would be
    // 1,000,000 - 50 * (10,200 + 20) = 489,000, below the remaining
    // reservation 49 * (10,000 + 20) = 490,980. The overlay must be dropped
    // before commit, leaving ledger, orders, reservations, journal, and risk
    // untouched.
    let failed = fill_event(order_id, "RELIANCE", Side::Buy, 10_200, 50, 50, 2_000_000);
    let err = oms
        .process_simulation_events(&[failed], 2_000_000)
        .expect_err("fill above limit with insufficient slack must be rejected");
    match err {
        OmsError::InsufficientAvailableFunds(id, required, available) => {
            assert_eq!(id, order_id);
            assert_eq!(required, Money(490_980));
            assert_eq!(available, Money(489_000));
        }
        other => panic!("unexpected InsufficientAvailableFunds shape: {other:?}"),
    }
    assert!(!oms.is_recovery_blocked());
    assert_baseline_unchanged(&oms, session_id, order_id, &baseline);

    // Reachable error path 2: cumulative quantity beyond the order quantity is
    // rejected before staging.
    let err = oms
        .process_simulation_events(
            &[fill_event(
                order_id,
                "RELIANCE",
                Side::Buy,
                10_000,
                100,
                100,
                3_000_000,
            )],
            3_000_000,
        )
        .expect_err("cumulative quantity above order qty must be rejected");
    match err {
        OmsError::IllegalStateTransition(id, state, detail) => {
            assert_eq!(id, order_id);
            assert_eq!(state, OrderState::Accepted);
            assert_eq!(detail, "fill cumulative 100 exceeds order qty 99");
        }
        other => panic!("unexpected cumulative-qty error: {other:?}"),
    }
    assert_baseline_unchanged(&oms, session_id, order_id, &baseline);

    // Reachable error path 3: fill symbol mismatch is rejected before staging.
    let err = oms
        .process_simulation_events(
            &[fill_event(
                order_id,
                "TCS",
                Side::Buy,
                10_000,
                1,
                1,
                4_000_000,
            )],
            4_000_000,
        )
        .expect_err("fill symbol mismatch must be rejected");
    match err {
        OmsError::IllegalStateTransition(id, state, detail) => {
            assert_eq!(id, order_id);
            assert_eq!(state, OrderState::Accepted);
            assert_eq!(detail, "fill symbol/side mismatch");
        }
        other => panic!("unexpected symbol-mismatch error: {other:?}"),
    }
    assert_baseline_unchanged(&oms, session_id, order_id, &baseline);

    // Reachable error path 4: fill side mismatch is rejected before staging.
    let err = oms
        .process_simulation_events(
            &[fill_event(
                order_id,
                "RELIANCE",
                Side::Sell,
                10_000,
                1,
                1,
                5_000_000,
            )],
            5_000_000,
        )
        .expect_err("fill side mismatch must be rejected");
    match err {
        OmsError::IllegalStateTransition(id, state, detail) => {
            assert_eq!(id, order_id);
            assert_eq!(state, OrderState::Accepted);
            assert_eq!(detail, "fill symbol/side mismatch");
        }
        other => panic!("unexpected side-mismatch error: {other:?}"),
    }
    assert_baseline_unchanged(&oms, session_id, order_id, &baseline);

    // Reachable error path 5: legacy fee preview accepts any price, then the
    // staged overlay rejects a non-positive price with LedgerError::Overflow;
    // the error mapping must surface `OmsError::Ledger(LedgerError::Overflow)`
    // and the failed stage must not leak into the base ledger.
    let err = oms
        .process_simulation_events(
            &[fill_event(
                order_id,
                "RELIANCE",
                Side::Buy,
                0,
                1,
                1,
                6_000_000,
            )],
            6_000_000,
        )
        .expect_err("non-positive fill price must be rejected by the staged ledger");
    match err {
        OmsError::Ledger(LedgerError::Overflow) => {}
        other => panic!("unexpected staged-ledger error: {other:?}"),
    }
    assert_baseline_unchanged(&oms, session_id, order_id, &baseline);

    // A legitimate retry at the order's limit price succeeds through the same
    // overlay commit point: 50 * (10,000 + 20) = 501,000 paid, remaining
    // reservation 49 * 10,020 = 490,980, lot unit cost 10,020.
    let ok = fill_event(order_id, "RELIANCE", Side::Buy, 10_000, 50, 50, 10_000_000);
    oms.process_simulation_events(&[ok], 10_000_000)
        .expect("legitimate retry must succeed");
    assert_eq!(oms.ledger().cash_balance, Money(499_000));
    assert_eq!(oms.ledger().cumulative_fees, Money(1_000));
    assert_eq!(oms.ledger().realized_pnl, Money(0));
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty(50));
    assert_eq!(oms.ledger().cost_basis("RELIANCE"), Some(Money(501_000)));
    let lots = oms.ledger().lots_for("RELIANCE");
    assert_eq!(lots.len(), 1);
    assert_eq!(lots[0].sequence, 1);
    assert_eq!(lots[0].quantity, Qty(50));
    assert_eq!(lots[0].unit_cost, Price(10_020));
    assert_eq!(lots[0].extra_cost_qty, Qty(0));
    assert_eq!(oms.total_reserved(), Money(490_980));
    let order = oms.get_order(order_id).expect("order must exist");
    assert_eq!(order.state, OrderState::PartiallyFilled);
    assert_eq!(order.filled_qty, Qty(50));
    assert_eq!(order.reserved_capital, Money(490_980));
    let st = oms.risk_engine().get_session_state();
    assert_eq!(st.cash_balance, Money(499_000));
    assert_eq!(st.reserved_capital, Money(490_980));
    assert_eq!(st.cumulative_fees, Money(1_000));
    assert_eq!(st.realized_pnl, Money(0));
    assert_eq!(st.daily_pnl, Money(0));
    assert_eq!(st.max_cost_basis_equity, Money(1_000_000));
    let risk_position = st.positions.get("RELIANCE").expect("risk position");
    assert_eq!(risk_position.quantity, Qty(50));
    assert_eq!(risk_position.cost_basis, Money(501_000));
    assert_eq!(risk_position.avg_price, Price(10_020));
    assert_account_record(&oms);
    assert_eq!(
        oms.journal()
            .expect("journal")
            .load_fills()
            .expect("fills")
            .len(),
        1
    );

    // Cancel the remainder and verify terminal / stale / duplicate rejects
    // still leave state untouched.
    oms.cancel_order(order_id, 11_000_000)
        .expect("cancel must succeed");
    assert_eq!(oms.total_reserved(), Money::ZERO);
    let order = oms.get_order(order_id).expect("order must exist");
    assert_eq!(order.state, OrderState::Canceled);
    assert_eq!(order.filled_qty, Qty(50));
    assert_eq!(order.reserved_capital, Money::ZERO);
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(50));
    assert_eq!(
        oms.risk_engine().get_session_state().reserved_capital,
        Money::ZERO
    );
    let canceled_baseline = capture_baseline(&oms, session_id, order_id);

    let err = oms
        .process_simulation_events(
            &[fill_event(
                order_id,
                "RELIANCE",
                Side::Buy,
                10_000,
                49,
                99,
                12_000_000,
            )],
            12_000_000,
        )
        .expect_err("advancing fill on a canceled order must be terminal");
    assert_eq!(err, OmsError::TerminalOrder(order_id));
    assert_baseline_unchanged(&oms, session_id, order_id, &canceled_baseline);

    // Non-advancing duplicate replay is an idempotent `Ok(())` no-op even on a
    // terminal order (the cumulative guard precedes the terminal guard).
    let dup = fill_event(order_id, "RELIANCE", Side::Buy, 10_000, 50, 50, 13_000_000);
    oms.process_simulation_events(&[dup], 13_000_000)
        .expect("non-advancing duplicate fill must be a no-op");
    assert_baseline_unchanged(&oms, session_id, order_id, &canceled_baseline);

    // Journal write failure injection (`process_fill_with_failure_injection`
    // and `process_fill_internal(..., use_fail_journal)` with the injected
    // journal hook) is `#[cfg(test)]`-only inside the crate and therefore not
    // reachable from this integration test; the unit test
    // `transaction_failure_no_partial_persist_and_retry_safe` covers that
    // rollback path. Every error reachable through the public fill API is
    // exercised above and leaves the staged overlay uncommitted.

    drop(oms);
    cleanup_db(&db);
}

#[test]
fn restart_recovery_and_duplicate_event_batch_remain_idempotent() {
    let start = Money(5_000_000);
    let session_id = 8_804;
    let account_id = 9_804;
    let db = tmp_db("restart");
    let cfg = risk_config(start, session_id);
    let mut oms = OrderManager::new_with_account(
        cfg.clone(),
        Some(db.clone()),
        session_id,
        account_id,
        start,
        1_000_000,
    )
    .expect("oms creation must succeed");
    oms.set_session_status(SessionStatus::Open);
    let (normalizer, bindings) = norm("RELIANCE", 9_999, 10_001, 1_000);
    let mut oracle = Oracle::new(start);
    let mut reference = LedgerAccount::new(account_id, start);
    let mut last_fill: Option<LastFill> = None;
    let symbols = ["RELIANCE"];

    let buy = submit_order(
        &mut oms,
        &normalizer,
        &bindings,
        "RELIANCE",
        "t4-buy",
        Side::Buy,
        10_000,
        100,
        1_000_000,
    );
    assert_eq!(buy, 1);
    oracle.submit(buy, "RELIANCE", Side::Buy, 10_000, 100);
    assert_full_state(&oms, &oracle, &reference, &symbols);
    assert_eq!(oms.total_reserved(), Money(1_002_000));

    run_fill(
        &mut oms,
        &mut oracle,
        &mut reference,
        &mut last_fill,
        buy,
        10_000,
        40,
        40,
        2_000_000,
    );
    assert_full_state(&oms, &oracle, &reference, &symbols);
    assert_eq!(
        oms.get_order(buy).expect("order").state,
        OrderState::PartiallyFilled
    );
    assert_eq!(
        oms.get_order(buy).expect("order").reserved_capital,
        Money(601_200)
    );
    run_fill(
        &mut oms,
        &mut oracle,
        &mut reference,
        &mut last_fill,
        buy,
        10_000,
        60,
        100,
        3_000_000,
    );
    assert_full_state(&oms, &oracle, &reference, &symbols);
    assert_eq!(oms.ledger().cash_balance, Money(3_998_000));
    assert_eq!(oms.ledger().cumulative_fees, Money(2_000));
    assert_eq!(oms.ledger().lots_for("RELIANCE").len(), 2);
    assert_eq!(oms.get_order(buy).expect("order").state, OrderState::Filled);
    assert_eq!(oms.total_reserved(), Money::ZERO);

    let sell = submit_order(
        &mut oms,
        &normalizer,
        &bindings,
        "RELIANCE",
        "t4-sell",
        Side::Sell,
        11_000,
        30,
        4_000_000,
    );
    assert_eq!(sell, 2);
    oracle.submit(sell, "RELIANCE", Side::Sell, 11_000, 30);
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(70));
    assert_full_state(&oms, &oracle, &reference, &symbols);

    run_fill(
        &mut oms,
        &mut oracle,
        &mut reference,
        &mut last_fill,
        sell,
        11_000,
        10,
        10,
        5_000_000,
    );
    assert_full_state(&oms, &oracle, &reference, &symbols);
    assert_eq!(oms.ledger().realized_pnl, Money(9_600));
    assert_eq!(oms.ledger().cash_balance, Money(4_107_800));
    assert_eq!(oms.ledger().cumulative_fees, Money(2_200));
    assert_eq!(oms.ledger().lots_for("RELIANCE")[0].quantity, Qty(30));
    assert_eq!(oms.ledger().lots_for("RELIANCE")[1].quantity, Qty(60));

    run_fill(
        &mut oms,
        &mut oracle,
        &mut reference,
        &mut last_fill,
        sell,
        11_000,
        20,
        30,
        6_000_000,
    );
    assert_full_state(&oms, &oracle, &reference, &symbols);

    // Exact pre-restart state: cash 4,327,400; fees 2,600; realized +28,800;
    // held 70; basis 701,400; lots (seq 1 qty 10, seq 2 qty 60) @ 10,020.
    assert_eq!(oms.ledger().cash_balance, Money(4_327_400));
    assert_eq!(oms.ledger().cumulative_fees, Money(2_600));
    assert_eq!(oms.ledger().realized_pnl, Money(28_800));
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty(70));
    assert_eq!(oms.ledger().cost_basis("RELIANCE"), Some(Money(701_400)));
    let lots = oms.ledger().lots_for("RELIANCE");
    assert_eq!(lots.len(), 2);
    assert_eq!(lots[0].sequence, 1);
    assert_eq!(lots[0].quantity, Qty(10));
    assert_eq!(lots[0].unit_cost, Price(10_020));
    assert_eq!(lots[0].extra_cost_qty, Qty(0));
    assert_eq!(lots[1].sequence, 2);
    assert_eq!(lots[1].quantity, Qty(60));
    assert_eq!(lots[1].unit_cost, Price(10_020));
    assert_eq!(lots[1].extra_cost_qty, Qty(0));
    assert_eq!(oms.ledger().next_lot_sequence(), 3);
    assert_eq!(oms.total_reserved(), Money::ZERO);
    assert_eq!(oms.get_order(buy).expect("order").state, OrderState::Filled);
    assert_eq!(
        oms.get_order(sell).expect("order").state,
        OrderState::Filled
    );
    let st = oms.risk_engine().get_session_state();
    assert_eq!(st.cash_balance, Money(4_327_400));
    assert_eq!(st.cumulative_fees, Money(2_600));
    assert_eq!(st.realized_pnl, Money(28_800));
    assert_eq!(st.daily_pnl, Money(28_800));
    assert_eq!(st.reserved_capital, Money::ZERO);
    assert_eq!(st.max_cost_basis_equity, Money(5_028_800));
    assert_eq!(st.max_peak_equity, Money(5_000_000));
    let risk_position = st.positions.get("RELIANCE").expect("risk position");
    assert_eq!(risk_position.quantity, Qty(70));
    assert_eq!(risk_position.cost_basis, Money(701_400));
    assert_eq!(risk_position.avg_price, Price(10_020));

    let pre_order_buy = oms.get_order(buy).expect("buy order").clone();
    let pre_order_sell = oms.get_order(sell).expect("sell order").clone();
    let pre_summary = oms.ledger().summary(oms.total_reserved(), &[], 0, 0);
    let pre_risk = oms.risk_engine().get_session_state();
    assert_eq!(
        oms.journal()
            .expect("journal")
            .load_fills()
            .expect("fills")
            .len(),
        4
    );
    assert_eq!(
        oms.journal()
            .expect("journal")
            .load_ledger()
            .expect("entries")
            .len(),
        4
    );
    drop(oms);

    let mut recovered =
        OrderManager::recover(cfg, db.clone(), session_id, account_id, 7_000_000_000)
            .expect("restart recovery must succeed");
    assert!(
        !recovered.is_recovery_blocked(),
        "recovery must not be blocked: {:?}",
        recovered.recovery_error()
    );
    assert_eq!(
        recovered
            .ledger()
            .summary(recovered.total_reserved(), &[], 0, 0),
        pre_summary,
        "recovered summary must equal pre-restart summary"
    );
    assert_full_state(&recovered, &oracle, &reference, &symbols);
    assert_eq!(recovered.get_order(buy), Some(&pre_order_buy));
    assert_eq!(recovered.get_order(sell), Some(&pre_order_sell));
    assert_eq!(recovered.order_count(), 2);
    let post_risk = recovered.risk_engine().get_session_state();
    assert_eq!(post_risk.cash_balance, pre_risk.cash_balance);
    assert_eq!(post_risk.reserved_capital, pre_risk.reserved_capital);
    assert_eq!(post_risk.realized_pnl, pre_risk.realized_pnl);
    assert_eq!(post_risk.daily_pnl, pre_risk.daily_pnl);
    assert_eq!(post_risk.cumulative_fees, pre_risk.cumulative_fees);
    assert_eq!(
        post_risk.max_cost_basis_equity,
        pre_risk.max_cost_basis_equity
    );
    assert_eq!(post_risk.max_peak_equity, pre_risk.max_peak_equity);
    assert_eq!(post_risk.positions.len(), pre_risk.positions.len());
    for (symbol, pre_position) in &pre_risk.positions {
        let post_position = post_risk
            .positions
            .get(symbol)
            .unwrap_or_else(|| panic!("recovered risk position {symbol} missing"));
        assert_eq!(post_position.instrument_id, pre_position.instrument_id);
        assert_eq!(post_position.quantity, pre_position.quantity);
        assert_eq!(post_position.cost_basis, pre_position.cost_basis);
        assert_eq!(post_position.avg_price, pre_position.avg_price);
    }
    assert_eq!(
        recovered
            .journal()
            .expect("journal")
            .load_fills()
            .expect("fills")
            .len(),
        4
    );
    assert_eq!(
        recovered
            .journal()
            .expect("journal")
            .load_ledger()
            .expect("entries")
            .len(),
        4
    );

    // Replaying the whole pre-restart event batch must be idempotent.
    let batch = [
        fill_event(buy, "RELIANCE", Side::Buy, 10_000, 40, 40, 8_000_000),
        fill_event(buy, "RELIANCE", Side::Buy, 10_000, 60, 100, 8_000_001),
        fill_event(sell, "RELIANCE", Side::Sell, 11_000, 10, 10, 8_000_002),
        fill_event(sell, "RELIANCE", Side::Sell, 11_000, 20, 30, 8_000_003),
    ];
    recovered
        .process_simulation_events(&batch, 8_000_004)
        .expect("duplicate event batch after restart must be idempotent");
    assert_full_state(&recovered, &oracle, &reference, &symbols);
    assert_eq!(recovered.get_order(buy), Some(&pre_order_buy));
    assert_eq!(recovered.get_order(sell), Some(&pre_order_sell));
    assert_eq!(
        recovered
            .journal()
            .expect("journal")
            .load_fills()
            .expect("fills")
            .len(),
        4
    );

    // Post-restart continuation: recovery resets the session gate and fee
    // policy to defaults, so re-open the session and continue order ids/lots.
    recovered.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    recovered.set_session_status(SessionStatus::Open);
    let (normalizer, bindings) = norm("RELIANCE", 9_999, 10_001, 1_000);
    let new_order = submit_order(
        &mut recovered,
        &normalizer,
        &bindings,
        "RELIANCE",
        "t4-post-restart-buy",
        Side::Buy,
        10_000,
        5,
        9_000_000,
    );
    assert_eq!(
        new_order, 3,
        "order id sequence must continue after restart"
    );
    oracle.submit(new_order, "RELIANCE", Side::Buy, 10_000, 5);
    assert_eq!(recovered.total_reserved(), Money(50_100));
    assert_full_state(&recovered, &oracle, &reference, &symbols);

    run_fill(
        &mut recovered,
        &mut oracle,
        &mut reference,
        &mut last_fill,
        new_order,
        10_000,
        5,
        5,
        10_000_000,
    );
    assert_full_state(&recovered, &oracle, &reference, &symbols);

    // New lot appends with sequence 3: cash 4,277,300; fees 2,700; held 75;
    // basis 751,500; cost peak unchanged at 5,028,800.
    assert_eq!(recovered.ledger().cash_balance, Money(4_277_300));
    assert_eq!(recovered.ledger().cumulative_fees, Money(2_700));
    assert_eq!(recovered.ledger().realized_pnl, Money(28_800));
    assert_eq!(recovered.ledger().held_quantity("RELIANCE"), Qty(75));
    assert_eq!(
        recovered.ledger().cost_basis("RELIANCE"),
        Some(Money(751_500))
    );
    let lots = recovered.ledger().lots_for("RELIANCE");
    assert_eq!(lots.len(), 3);
    assert_eq!(
        lots.iter().map(|l| l.sequence).collect::<Vec<u64>>(),
        vec![1, 2, 3]
    );
    assert_eq!(lots[2].quantity, Qty(5));
    assert_eq!(lots[2].unit_cost, Price(10_020));
    assert_eq!(lots[2].extra_cost_qty, Qty(0));
    assert_eq!(recovered.ledger().next_lot_sequence(), 4);
    assert_eq!(recovered.total_reserved(), Money::ZERO);
    assert_eq!(
        recovered.get_order(new_order).expect("order").state,
        OrderState::Filled
    );
    assert_eq!(recovered.get_order(buy), Some(&pre_order_buy));
    assert_eq!(recovered.get_order(sell), Some(&pre_order_sell));
    let st = recovered.risk_engine().get_session_state();
    assert_eq!(st.cash_balance, Money(4_277_300));
    assert_eq!(st.cumulative_fees, Money(2_700));
    assert_eq!(st.realized_pnl, Money(28_800));
    assert_eq!(st.daily_pnl, Money(28_800));
    assert_eq!(st.reserved_capital, Money::ZERO);
    assert_eq!(st.max_cost_basis_equity, Money(5_028_800));
    let risk_position = st.positions.get("RELIANCE").expect("risk position");
    assert_eq!(risk_position.quantity, Qty(75));
    assert_eq!(risk_position.cost_basis, Money(751_500));
    assert_eq!(risk_position.avg_price, Price(10_020));
    assert_eq!(
        recovered
            .journal()
            .expect("journal")
            .load_fills()
            .expect("fills")
            .len(),
        5
    );
    assert_eq!(
        recovered
            .journal()
            .expect("journal")
            .load_ledger()
            .expect("entries")
            .len(),
        5
    );

    drop(recovered);
    cleanup_db(&db);
}

#[test]
fn legacy_desktop_oracle_through_fill_overlay_path() {
    let start = Money(5_000_000);
    let session_id = 8_805;
    let account_id = 9_805;
    let db = tmp_db("legacy-oracle");
    let mut oms = OrderManager::new_with_account(
        risk_config(start, session_id),
        Some(db.clone()),
        session_id,
        account_id,
        start,
        1_000_000,
    )
    .expect("oms creation must succeed");
    oms.set_session_status(SessionStatus::Open);
    let (normalizer, bindings) = norm("RELIANCE", 9_999, 10_001, 1_000);
    let mut oracle = Oracle::new(start);
    let mut reference = LedgerAccount::new(account_id, start);
    let mut last_fill: Option<LastFill> = None;
    let symbols = ["RELIANCE"];

    let buy = submit_order(
        &mut oms,
        &normalizer,
        &bindings,
        "RELIANCE",
        "legacy-buy",
        Side::Buy,
        10_000,
        10,
        1_000_000,
    );
    assert_eq!(buy, 1);
    oracle.submit(buy, "RELIANCE", Side::Buy, 10_000, 10);
    run_fill(
        &mut oms,
        &mut oracle,
        &mut reference,
        &mut last_fill,
        buy,
        10_000,
        4,
        4,
        2_000_000,
    );
    assert_full_state(&oms, &oracle, &reference, &symbols);
    run_fill(
        &mut oms,
        &mut oracle,
        &mut reference,
        &mut last_fill,
        buy,
        10_000,
        6,
        10,
        3_000_000,
    );
    assert_full_state(&oms, &oracle, &reference, &symbols);

    let sell = submit_order(
        &mut oms,
        &normalizer,
        &bindings,
        "RELIANCE",
        "legacy-sell",
        Side::Sell,
        10_100,
        10,
        4_000_000,
    );
    assert_eq!(sell, 2);
    oracle.submit(sell, "RELIANCE", Side::Sell, 10_100, 10);
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(0));
    assert_full_state(&oms, &oracle, &reference, &symbols);
    run_fill(
        &mut oms,
        &mut oracle,
        &mut reference,
        &mut last_fill,
        sell,
        10_100,
        2,
        2,
        5_000_000,
    );
    assert_full_state(&oms, &oracle, &reference, &symbols);
    assert_eq!(oms.ledger().realized_pnl, Money(120));
    assert_eq!(oms.ledger().cumulative_fees, Money(240));
    run_fill(
        &mut oms,
        &mut oracle,
        &mut reference,
        &mut last_fill,
        sell,
        10_100,
        8,
        10,
        6_000_000,
    );
    assert_full_state(&oms, &oracle, &reference, &symbols);

    // Legacy desktop oracle: cash 5,000,600; fees 400; net real +600;
    // position flat; next lot sequence already advanced to 3.
    assert_eq!(oms.ledger().cash_balance, Money(5_000_600));
    assert_eq!(oms.ledger().cumulative_fees, Money(400));
    assert_eq!(oms.ledger().realized_pnl, Money(600));
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty(0));
    // Production `cost_basis` returns `Some(Money(0))` for a flat symbol.
    assert_eq!(oms.ledger().cost_basis("RELIANCE"), Some(Money(0)));
    assert!(oms.ledger().position("RELIANCE").is_none());
    assert!(oms.ledger().lots_for("RELIANCE").is_empty());
    assert_eq!(oms.ledger().next_lot_sequence(), 3);
    assert_eq!(oms.total_reserved(), Money::ZERO);
    for order_id in [buy, sell] {
        let order = oms.get_order(order_id).expect("order must exist");
        assert_eq!(order.state, OrderState::Filled);
        assert_eq!(order.reserved_capital, Money::ZERO);
        assert_eq!(order.filled_qty, order.qty);
    }
    let st = oms.risk_engine().get_session_state();
    assert_eq!(st.cash_balance, Money(5_000_600));
    assert_eq!(st.cumulative_fees, Money(400));
    assert_eq!(st.realized_pnl, Money(600));
    assert_eq!(st.daily_pnl, Money(600));
    assert_eq!(st.reserved_capital, Money::ZERO);
    assert_eq!(st.max_cost_basis_equity, Money(5_000_600));
    assert!(st.positions.is_empty());
    assert_eq!(oracle.ledger.cash_balance, 5_000_600);
    assert_eq!(oracle.ledger.cumulative_fees, 400);
    assert_eq!(oracle.ledger.realized_pnl, 600);

    let fills = oms.journal().expect("journal").load_fills().expect("fills");
    let entries = oms
        .journal()
        .expect("journal")
        .load_ledger()
        .expect("entries");
    assert_eq!(fills.len(), 4);
    assert_eq!(entries.len(), 4);
    let rebuilt = rebuild_reference_from_journal(&oms, account_id, start, &fills, &entries);
    assert_eq!(
        rebuilt.summary(oms.total_reserved(), &[], 0, 0),
        oms.ledger().summary(oms.total_reserved(), &[], 0, 0),
        "journal-rebuilt reference summary must match the fill-path ledger"
    );
    assert_eq!(
        rebuilt.lots_for("RELIANCE"),
        oms.ledger().lots_for("RELIANCE")
    );
    assert_eq!(rebuilt.applied_fill_ids(), oms.ledger().applied_fill_ids());
    assert_eq!(
        rebuilt.next_lot_sequence(),
        oms.ledger().next_lot_sequence()
    );

    // Duplicate replays (newest fill and a stale-cumulative earlier fill)
    // remain strict no-ops on the committed ledger.
    if let Some(lf) = &last_fill {
        replay_duplicate(&mut oms, &oracle, &reference, lf, &symbols, 7_000_000);
    }
    let buy_dup = fill_event(buy, "RELIANCE", Side::Buy, 10_000, 4, 4, 7_000_001);
    oms.process_simulation_events(&[buy_dup], 7_000_001)
        .expect("stale-cumulative replay must be a no-op");
    assert_full_state(&oms, &oracle, &reference, &symbols);

    drop(oms);
    cleanup_db(&db);
}
