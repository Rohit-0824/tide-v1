//! V6-06 Independent test-only differential & property-based verification
//! against the authoritative `OrderManager` / `LedgerAccount` accounting path.
//!
//! This `NaiveReferenceLedger` exists strictly inside `tests/` — it is NEVER
//! compiled into production binaries and never owns live financial state.

use core_types::fees::{FeePolicyVersion, FeeProgress};
use core_types::{Money, Price, Qty, Side};
use market_data::{
    InstrumentId, MarketDataConfig, Normalizer, PriceLevelInput, RawSnapshot, SourceClass,
    SourceEvent, StreamId,
};
use oms::{OrderManager, OrderState};
use risk_engine::{RiskConfig, SessionStatus};
use simulator::{EventClassification, ExecutionEvent};
use std::collections::{HashMap, VecDeque};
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
        "tide-v6-06-{tag}-{}-{nanos}-{seq}",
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

fn permissive_risk_config(starting_capital: Money) -> RiskConfig {
    RiskConfig {
        max_capital: starting_capital,
        max_order_size: starting_capital,
        max_position_exposure: starting_capital,
        max_daily_loss: starting_capital,
        max_drawdown: starting_capital,
        max_mtm_drawdown: starting_capital,
        max_mark_age_ms: 10_000,
        stale_data_threshold_ms: 5_000,
        max_order_rate_per_sec: 1_000,
        live_trading_enabled: false,
        session_id: 42,
    }
}

fn make_normalizer(quotes: &[(&str, i64, i64)], ts_ms: u64) -> (Normalizer, Vec<(String, String)>) {
    let mut normalizer = Normalizer::new(MarketDataConfig::default());
    let mut bindings = Vec::new();
    for (idx, (sym, bid, ask)) in quotes.iter().enumerate() {
        let stream = format!("stream-{idx}");
        let ev = SourceEvent::Snapshot(RawSnapshot {
            stream_id: StreamId::new(&stream).unwrap(),
            instrument_id: InstrumentId::new(sym).unwrap(),
            source_class: SourceClass::Synthetic,
            sequence: Some(1),
            source_time_ms: ts_ms,
            bids: vec![PriceLevelInput {
                price_paise: *bid,
                qty_shares: 10_000,
            }],
            asks: vec![PriceLevelInput {
                price_paise: *ask,
                qty_shares: 10_000,
            }],
            last_trade: None,
        });
        normalizer.normalize(ev, ts_ms).unwrap();
        bindings.push((stream, (*sym).to_string()));
    }
    (normalizer, bindings)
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

#[derive(Clone, Debug)]
struct RefLot {
    qty: i64,
    unit_cost: i128,
    extra_cost_qty: i64,
}

#[derive(Clone, Debug)]
struct RefOrder {
    symbol: String,
    side: Side,
    price: Price,
    qty: i64,
    filled_qty: i64,
    fee_policy: FeePolicyVersion,
    fee_progress: FeeProgress,
    terminal: bool,
}

/// Independent test-only `i128` FIFO reference ledger oracle.
struct NaiveReferenceLedger {
    starting_capital: i128,
    cash: i128,
    realized_pnl: i128,
    cumulative_fees: i128,
    lots: HashMap<String, VecDeque<RefLot>>,
    orders: HashMap<u64, RefOrder>,
}

impl NaiveReferenceLedger {
    fn new(starting_capital: Money) -> Self {
        Self {
            starting_capital: i128::from(starting_capital.0),
            cash: i128::from(starting_capital.0),
            realized_pnl: 0,
            cumulative_fees: 0,
            lots: HashMap::new(),
            orders: HashMap::new(),
        }
    }

    fn record_order(&mut self, id: u64, symbol: String, side: Side, price: Price, qty: Qty, policy: FeePolicyVersion) {
        self.orders.insert(
            id,
            RefOrder {
                symbol,
                side,
                price,
                qty: qty.0,
                filled_qty: 0,
                fee_policy: policy,
                fee_progress: FeeProgress::default(),
                terminal: false,
            },
        );
    }

    fn apply_fill(&mut self, order_id: u64, price: Price, new_cumulative_qty: Qty) {
        let ord = self.orders.get_mut(&order_id).expect("reference order missing");
        if new_cumulative_qty.0 <= ord.filled_qty {
            return; // duplicate / non-advancing fill: strictly idempotent
        }
        let delta = new_cumulative_qty.0 - ord.filled_qty;
        let (next_prog, inc_fee) = ord
            .fee_policy
            .preview_fill(ord.side, ord.fee_progress, price, Qty(delta))
            .expect("reference fee calculation");
        let fee = i128::from(inc_fee.total().unwrap().0);
        let gross = i128::from(price.0) * i128::from(delta);
        ord.fee_progress = next_prog;
        ord.filled_qty = new_cumulative_qty.0;
        if ord.filled_qty >= ord.qty {
            ord.terminal = true;
        }
        let symbol = ord.symbol.clone();
        match ord.side {
            Side::Buy => {
                let total_cost = gross + fee;
                let unit_cost = total_cost / i128::from(delta);
                let extra_cost_qty = (total_cost % i128::from(delta)) as i64;
                self.cash -= total_cost;
                self.cumulative_fees += fee;
                self.lots.entry(symbol).or_default().push_back(RefLot {
                    qty: delta,
                    unit_cost,
                    extra_cost_qty,
                });
            }
            Side::Sell => {
                let mut remain = delta;
                let mut basis_removed = 0i128;
                let q = self.lots.entry(symbol).or_default();
                while remain > 0 {
                    let front = q.front_mut().expect("sell exceeds reference lots");
                    let take = remain.min(front.qty);
                    let extra_take = take.min(front.extra_cost_qty);
                    basis_removed += i128::from(take) * front.unit_cost + i128::from(extra_take);
                    front.qty -= take;
                    front.extra_cost_qty -= extra_take;
                    remain -= take;
                    if front.qty == 0 {
                        q.pop_front();
                    }
                }
                let net_proceeds = gross - fee;
                self.cash += net_proceeds;
                self.cumulative_fees += fee;
                self.realized_pnl += net_proceeds - basis_removed;
            }
        }
    }

    fn cancel(&mut self, order_id: u64) {
        if let Some(o) = self.orders.get_mut(&order_id) {
            o.terminal = true;
        }
    }

    fn held_qty(&self, symbol: &str) -> i64 {
        self.lots
            .get(symbol)
            .map(|q| q.iter().map(|l| l.qty).sum())
            .unwrap_or(0)
    }

    fn cost_basis(&self, symbol: &str) -> i128 {
        self.lots
            .get(symbol)
            .map(|q| {
                q.iter()
                    .map(|l| i128::from(l.qty) * l.unit_cost + i128::from(l.extra_cost_qty))
                    .sum()
            })
            .unwrap_or(0)
    }

    fn total_cost_basis(&self) -> i128 {
        self.lots.keys().map(|s| self.cost_basis(s)).sum()
    }
}

fn assert_all_invariants(oms: &OrderManager, ref_l: &NaiveReferenceLedger, symbols: &[&str]) {
    // 1. Exact differential match against NaiveReferenceLedger (0 paise tolerance).
    assert_eq!(i128::from(oms.ledger().cash_balance.0), ref_l.cash, "cash mismatch");
    assert_eq!(i128::from(oms.ledger().realized_pnl.0), ref_l.realized_pnl, "realized pnl mismatch");
    assert_eq!(
        i128::from(oms.ledger().cumulative_fees.0),
        ref_l.cumulative_fees,
        "cumulative fees mismatch"
    );

    // 2. Global 0-paise cash conservation identity.
    assert_eq!(
        ref_l.cash + ref_l.total_cost_basis() - ref_l.realized_pnl,
        ref_l.starting_capital,
        "fundamental accounting identity violated"
    );

    // 3. Per-symbol inventory & lot cost basis + sell reservation invariant.
    let all_orders = oms.orders_sorted();
    for sym in symbols {
        assert_eq!(oms.ledger().held_quantity(sym).0, ref_l.held_qty(sym), "held qty mismatch {sym}");
        let oms_basis = oms.ledger().cost_basis(sym).map(|m| i128::from(m.0)).unwrap_or(0);
        assert_eq!(oms_basis, ref_l.cost_basis(sym), "cost basis mismatch {sym}");
        let active_sell_rem: i64 = all_orders
            .iter()
            .filter(|o| o.symbol == *sym && o.side == Side::Sell && o.state.is_active())
            .map(|o| o.remaining_qty().0)
            .sum();
        assert_eq!(
            oms.sellable_quantity(sym).0 + active_sell_rem,
            oms.ledger().held_quantity(sym).0,
            "sell reservation invariant violated {sym}"
        );
    }

    // 4. Buy reservation invariant.
    let expected_buy_reserve: i64 = all_orders
        .iter()
        .filter(|o| o.side == Side::Buy && o.state.is_active())
        .map(|o| o.reserved_capital.0)
        .sum();
    assert_eq!(oms.total_reserved().0, expected_buy_reserve, "total_reserved mismatch");
    assert!(oms.total_reserved().0 >= 0 && oms.total_reserved().0 <= oms.ledger().cash_balance.0);
}

fn run_differential_sequence(policy: FeePolicyVersion, seed: u64, ops: usize) -> (Money, Money, Money) {
    let symbols = ["RELIANCE", "TCS", "INFY"];
    let start = Money(50_000_000); // ₹5,00,000.00
    let db = tmp_db("diff");
    let cfg = permissive_risk_config(start);
    let mut oms = OrderManager::new_with_account(cfg.clone(), Some(db.clone()), 101, 5050, start, 1_000_000).unwrap();
    oms.set_validated_fee_policy(policy);
    oms.set_session_status(SessionStatus::Open);

    let mut ref_l = NaiveReferenceLedger::new(start);
    let mut rng = Rng(seed);
    let mut active_ids: Vec<u64> = Vec::new();
    let mut last_fill: Option<(u64, String, Side, Price, Qty)> = None;
    let mut ts_ms = 10_000u64;
    let mut now_ns = 1_000_000_000u64;
    let mut key_seq = 0u64;

    for step in 0..ops {
        ts_ms += 100;
        now_ns += 1_000_000;
        let quotes = [
            ("RELIANCE", 2500_00, 2501_00),
            ("TCS", 3500_00, 3501_00),
            ("INFY", 1500_00, 1501_00),
        ];
        let (normalizer, bindings) = make_normalizer(&quotes, ts_ms);

        // Periodic close & recover directly from SQLite.
        if step > 0 && step % 80 == 0 {
            drop(oms);
            oms = OrderManager::recover(cfg.clone(), db.clone(), 101, 5050, now_ns).unwrap();
            oms.set_validated_fee_policy(policy);
            oms.set_session_status(SessionStatus::Open);
            assert_all_invariants(&oms, &ref_l, &symbols);
        }

        let action = rng.range(100);
        if action < 35 {
            // Submit Buy
            key_seq += 1;
            let idx = rng.range(symbols.len());
            let sym = symbols[idx];
            let limit_price = Price(quotes[idx].1 + 50_00);
            let qty = Qty(1 + (rng.range(8) as i64));
            if let Ok(oid) = oms.submit_order_validated(
                &format!("b-{key_seq}"),
                sym.to_string(),
                Side::Buy,
                limit_price,
                qty,
                now_ns,
                &normalizer,
                &bindings,
                ts_ms,
            ) {
                ref_l.record_order(oid, sym.to_string(), Side::Buy, limit_price, qty, policy);
                active_ids.push(oid);
            }
        } else if action < 55 {
            // Submit Sell (if sellable holdings exist)
            let idx = rng.range(symbols.len());
            let sym = symbols[idx];
            let sellable = oms.sellable_quantity(sym).0;
            if sellable > 0 {
                key_seq += 1;
                let qty = Qty(1 + (rng.range(sellable.min(6) as usize) as i64));
                let price = Price(quotes[idx].1);
                if let Ok(oid) = oms.submit_order_validated(
                    &format!("s-{key_seq}"),
                    sym.to_string(),
                    Side::Sell,
                    price,
                    qty,
                    now_ns,
                    &normalizer,
                    &bindings,
                    ts_ms,
                ) {
                    ref_l.record_order(oid, sym.to_string(), Side::Sell, price, qty, policy);
                    active_ids.push(oid);
                }
            }
        } else if action < 82 && !active_ids.is_empty() {
            // Partial or full fill
            let pos = rng.range(active_ids.len());
            let oid = active_ids[pos];
            if let Some(ord) = oms.get_order(oid).cloned() {
                let rem = ord.remaining_qty().0;
                if rem > 0 && ord.state.is_active() {
                    let take = if rng.range(2) == 0 || rem == 1 {
                        rem
                    } else {
                        1 + (rng.range((rem - 1) as usize) as i64)
                    };
                    let new_cum = Qty(ord.filled_qty.0 + take);
                    let fill_price = match ord.side {
                        Side::Buy => Price((ord.price.0 - (rng.range(5) as i64) * 100).max(100)),
                        Side::Sell => Price(ord.price.0 + (rng.range(5) as i64) * 100),
                    };
                    let ev = ExecutionEvent::Fill {
                        classification: EventClassification::SIMULATION_ONLY,
                        order_id: oid,
                        symbol: ord.symbol.clone(),
                        side: ord.side,
                        price: fill_price,
                        qty: Qty(take),
                        cumulative_qty: new_cum,
                        timestamp_ns: now_ns,
                    };
                    oms.process_simulation_events(&[ev], now_ns).unwrap();
                    ref_l.apply_fill(oid, fill_price, new_cum);
                    last_fill = Some((oid, ord.symbol.clone(), ord.side, fill_price, new_cum));
                    if new_cum.0 >= ord.qty.0 {
                        active_ids.remove(pos);
                    }
                }
            }
        } else if action < 92 && !active_ids.is_empty() {
            // Cancel an active order
            let pos = rng.range(active_ids.len());
            let oid = active_ids.remove(pos);
            if let Some(ord) = oms.get_order(oid) {
                if ord.state.is_active() {
                    oms.cancel_order(oid, now_ns).unwrap();
                    ref_l.cancel(oid);
                }
            }
        } else if let Some((oid, ref sym, side, fill_price, cum)) = last_fill {
            // Duplicate fill replay must be strictly idempotent (zero financial effect).
            let ev = ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: oid,
                symbol: sym.clone(),
                side,
                price: fill_price,
                qty: Qty(1),
                cumulative_qty: cum,
                timestamp_ns: now_ns,
            };
            let _ = oms.process_simulation_events(&[ev], now_ns);
        }

        assert_all_invariants(&oms, &ref_l, &symbols);
    }

    let summary = (
        oms.ledger().cash_balance,
        oms.ledger().realized_pnl,
        oms.ledger().cumulative_fees,
    );
    drop(oms);
    cleanup_db(&db);
    summary
}

#[test]
fn differential_500_ops_multi_symbol_legacy_and_estimated() {
    let _ = run_differential_sequence(FeePolicyVersion::LegacyShare20V1, 0xA1B2_C3D4_E5F6_0718, 500);
    let _ = run_differential_sequence(
        FeePolicyVersion::NseCashIntradayEstimate2026V1,
        0x1122_3344_5566_7788,
        500,
    );
}

#[test]
fn partial_fill_cumulative_fees_match_single_fill_and_legacy_oracle() {
    let start = Money(5_000_000);
    let db = tmp_db("legacy-oracle");
    let cfg = permissive_risk_config(start);
    let mut oms = OrderManager::new_with_account(cfg, Some(db.clone()), 102, 5051, start, 1_000_000).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);

    let (normalizer, bindings) = make_normalizer(&[("RELIANCE", 99_99, 100_01)], 1_000);
    let buy = oms
        .submit_order_validated("o-b", "RELIANCE".into(), Side::Buy, Price(100_00), Qty(10), 1, &normalizer, &bindings, 1_000)
        .unwrap();
    for (i, cum) in [4, 10].into_iter().enumerate() {
        oms.process_simulation_events(
            &[ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: buy,
                symbol: "RELIANCE".into(),
                side: Side::Buy,
                price: Price(100_00),
                qty: Qty(if i == 0 { 4 } else { 6 }),
                cumulative_qty: Qty(cum),
                timestamp_ns: 2 + i as u64,
            }],
            2 + i as u64,
        )
        .unwrap();
    }
    let sell = oms
        .submit_order_validated("o-s", "RELIANCE".into(), Side::Sell, Price(101_00), Qty(10), 10, &normalizer, &bindings, 1_000)
        .unwrap();
    for (i, cum) in [2, 10].into_iter().enumerate() {
        oms.process_simulation_events(
            &[ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: sell,
                symbol: "RELIANCE".into(),
                side: Side::Sell,
                price: Price(101_00),
                qty: Qty(if i == 0 { 2 } else { 8 }),
                cumulative_qty: Qty(cum),
                timestamp_ns: 11 + i as u64,
            }],
            11 + i as u64,
        )
        .unwrap();
    }
    assert_eq!(oms.ledger().cash_balance, Money(5_000_600));
    assert_eq!(oms.ledger().cumulative_fees, Money(400));
    assert_eq!(oms.ledger().realized_pnl, Money(600));
    assert_eq!(oms.total_reserved(), Money::ZERO);
    assert_eq!(oms.get_order(sell).unwrap().state, OrderState::Filled);
    drop(oms);
    cleanup_db(&db);
}

#[test]
fn duplicate_fill_rejection_zero_financial_effect() {
    let start = Money(5_000_000);
    let mut oms = OrderManager::new_with_account(permissive_risk_config(start), None, 103, 5052, start, 1).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::NseCashIntradayEstimate2026V1);
    oms.set_session_status(SessionStatus::Open);
    let (normalizer, bindings) = make_normalizer(&[("TCS", 1000_00, 1001_00)], 1_000);
    let oid = oms
        .submit_order_validated("dup-1", "TCS".into(), Side::Buy, Price(1001_00), Qty(10), 1, &normalizer, &bindings, 1_000)
        .unwrap();
    let ev = ExecutionEvent::Fill {
        classification: EventClassification::SIMULATION_ONLY,
        order_id: oid,
        symbol: "TCS".into(),
        side: Side::Buy,
        price: Price(1000_00),
        qty: Qty(5),
        cumulative_qty: Qty(5),
        timestamp_ns: 2,
    };
    oms.process_simulation_events(&[ev.clone()], 2).unwrap();
    let snap_cash = oms.ledger().cash_balance;
    let snap_fees = oms.ledger().cumulative_fees;
    let snap_res = oms.total_reserved();
    // Replaying identical cumulative_qty must be a no-op.
    oms.process_simulation_events(&[ev], 3).unwrap();
    assert_eq!(oms.ledger().cash_balance, snap_cash);
    assert_eq!(oms.ledger().cumulative_fees, snap_fees);
    assert_eq!(oms.total_reserved(), snap_res);
    assert_eq!(oms.ledger().held_quantity("TCS"), Qty(5));
}

#[test]
fn mtm_unrealized_pnl_fresh_and_stale_mark_rejection() {
    let start = Money(1_000_000);
    let mut oms = OrderManager::new_with_account(permissive_risk_config(start), None, 104, 5053, start, 1).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (norm_buy, bindings) = make_normalizer(&[("INFY", 99_99, 100_01)], 1_000);
    let oid = oms
        .submit_order_validated("mtm-b", "INFY".into(), Side::Buy, Price(100_00), Qty(10), 1, &norm_buy, &bindings, 1_000)
        .unwrap();
    oms.process_simulation_events(
        &[ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: oid,
            symbol: "INFY".into(),
            side: Side::Buy,
            price: Price(100_00),
            qty: Qty(10),
            cumulative_qty: Qty(10),
            timestamp_ns: 2,
        }],
        2,
    )
    .unwrap();
    // Basis = 10 * 100_00 + 200 fee = 100_200. Mid mark @ 110_00 (bid 109_99, ask 110_01) -> unrealized = +9_800.
    let (norm_mtm, _) = make_normalizer(&[("INFY", 109_99, 110_01)], 2_000);
    let fresh_mark = norm_mtm.usable_mark_at("stream-0", "INFY", 2_000).unwrap();
    let fresh = oms.valued_financial_summary(&[fresh_mark], 2_000);
    assert!(fresh.complete);
    assert_eq!(fresh.financial.unrealized_pnl, Some(Money(9_800)));

    // Stale mark check far in the future must NOT fabricate unrealized P&L.
    let stale = oms.valued_financial_summary(&[fresh_mark], 60_000);
    assert!(!stale.complete);
    assert_eq!(stale.financial.unrealized_pnl, None);
}

#[test]
fn deterministic_replay_identical_seeded_runs() {
    let a = run_differential_sequence(FeePolicyVersion::NseCashIntradayEstimate2026V1, 0xCAFE_BABE_DEAD_BEEF, 200);
    let b = run_differential_sequence(FeePolicyVersion::NseCashIntradayEstimate2026V1, 0xCAFE_BABE_DEAD_BEEF, 200);
    assert_eq!(a, b);
}
