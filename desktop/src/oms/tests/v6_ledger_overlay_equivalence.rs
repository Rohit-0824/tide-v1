#![forbid(unsafe_code)]

//! QH-04A staged ledger overlay equivalence suite.
//!
//! Exercises the OMS staged replay-cohort path (which now stages charged fills
//! through `LedgerOverlay` over the immutable base ledger) against:
//! - the direct `LedgerAccount::apply_fill` reference path for the legacy
//!   20-paise-per-share policy (exact summary/lots/applied-id equality),
//! - an independent integer-paise charge-policy reference for the NSE
//!   intraday estimate policy (fee preview, journal ledger entries, lots),
//! - rollback/abort, duplicate cohort replay/restart, and sell-side
//!   reservation parity, plus the legacy desktop oracle (cash 5,000,600,
//!   fees 400, net real +600).

use core_types::fees::{FeePolicyVersion, FeeProgress};
use core_types::{average_price, Money, Price, Qty, Side};
use event_journal::{FillRecord, LedgerEntry};
use market_data::{
    DepthLevel, InstrumentId, MarketDataConfig, Normalizer, PriceLevelInput, RawSnapshot,
    SourceClass, SourceEvent, StreamId,
};
use oms::ledger::LedgerAccount;
use oms::{OmsError, OrderManager, OrderState, ReplayCohortInput, ReplayCohortMatchOutcome};
use risk_engine::{RiskConfig, SessionStatus};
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
        "tide-qh04a-overlay-{tag}-{}-{nanos}-{seq}",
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

fn run_cohort(
    oms: &mut OrderManager,
    run_id: u64,
    cohort_seq: u64,
    digest: &str,
    symbol: &str,
    best_bid: Option<(i64, i64)>,
    best_ask: Option<(i64, i64)>,
    now_ns: u64,
) -> ReplayCohortMatchOutcome {
    oms.match_replay_cohort(&ReplayCohortInput {
        run_id,
        cohort_seq,
        dataset_sha256: digest,
        receive_ms: now_ns / 1_000,
        now_ns,
        symbol,
        best_bid: best_bid.map(|(price, qty)| DepthLevel {
            price: Price(price),
            qty: Qty(qty),
        }),
        best_ask: best_ask.map(|(price, qty)| DepthLevel {
            price: Price(price),
            qty: Qty(qty),
        }),
        allow_entries: true,
        allow_exits: true,
        market_invalid: false,
        max_eligible_order_id: None,
    })
    .expect("replay cohort must commit")
}

fn fill_side(fill: &FillRecord) -> Side {
    match fill.side.as_deref() {
        Some("Buy") => Side::Buy,
        Some("Sell") => Side::Sell,
        other => panic!("unexpected fill side {other:?}"),
    }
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
        let side = fill_side(fill);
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

fn assert_overlay_matches_reference(
    oms: &OrderManager,
    reference: &LedgerAccount,
    symbols: &[&str],
) {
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
    let total_basis: i128 = reference
        .positions()
        .iter()
        .map(|p| i128::from(p.cost_basis.0))
        .sum();
    assert_eq!(
        i128::from(oms.ledger().cash_balance.0) + total_basis
            - i128::from(oms.ledger().realized_pnl.0),
        i128::from(reference.starting_capital.0),
        "cash + cost basis - realized P&L must conserve starting capital"
    );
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

fn verify_nse_reference(
    oms: &OrderManager,
    start: Money,
    fills: &[FillRecord],
    entries: &[LedgerEntry],
    symbols: &[&str],
) {
    let policy = FeePolicyVersion::NseCashIntradayEstimate2026V1;
    let mut progress: HashMap<u64, FeeProgress> = HashMap::new();
    let mut reference = RefLedger::new(start);
    for (fill, entry) in fills.iter().zip(entries.iter()) {
        let order = oms.get_order(fill.order_id).expect("order for fill");
        let side = fill_side(fill);
        assert_eq!(side, order.side);
        let prior = progress.get(&fill.order_id).copied().unwrap_or_default();
        let (next_progress, breakdown) = policy
            .preview_fill(side, prior, Price(fill.price), Qty(fill.qty))
            .expect("NSE charge preview must succeed");
        assert_eq!(fill.cumulative_qty, Some(next_progress.executed_qty.0));
        assert_eq!(fill.fee_components.as_ref(), Some(&breakdown));
        let fee = breakdown.total().expect("fee breakdown total");
        assert_eq!(fill.fee_amount, Some(fee.0));
        progress.insert(fill.order_id, next_progress);
        let (gross, cash_delta, realized_delta) = reference.apply(
            fill.id.0,
            &order.symbol,
            side,
            Qty(fill.qty),
            Price(fill.price),
            fee,
        );
        assert_eq!(entry.id, fill.id.0);
        assert_eq!(entry.fill_id, fill.id.0);
        assert_eq!(entry.amount, gross);
        assert_eq!(entry.fee_amount, Some(fee.0));
        assert_eq!(entry.cash_delta, Some(cash_delta));
        assert_eq!(entry.realized_pnl_delta, Some(realized_delta));
        assert_eq!(
            entry.entry_kind,
            if side == Side::Buy {
                "BuyFill"
            } else {
                "SellFill"
            }
        );
    }
    assert_ref_ledger_matches(oms, &reference, symbols);
}

fn verify_staged_state(
    oms: &OrderManager,
    account_id: u64,
    start: Money,
    policy: FeePolicyVersion,
    symbols: &[&str],
) -> usize {
    let journal = oms.journal().expect("journal enabled");
    let fills = journal.load_fills().expect("load fills");
    let entries = journal.load_ledger().expect("load ledger entries");
    assert_eq!(
        fills.len(),
        entries.len(),
        "exactly one ledger entry per fill"
    );
    match policy {
        FeePolicyVersion::LegacyShare20V1 => {
            let reference =
                rebuild_reference_from_journal(oms, account_id, start, &fills, &entries);
            assert_overlay_matches_reference(oms, &reference, symbols);
        }
        FeePolicyVersion::NseCashIntradayEstimate2026V1 => {
            verify_nse_reference(oms, start, &fills, &entries, symbols);
        }
        other => panic!("unsupported fee policy in overlay differential: {other:?}"),
    }
    fills.len()
}

fn run_seeded_cohort_sequence(
    policy: FeePolicyVersion,
    seed: u64,
    steps: usize,
    tag: &str,
) -> (Money, Money, Money, usize) {
    let symbols = ["RELIANCE", "TCS", "INFY"];
    let base_bid = [2500_00i64, 3500_00, 1500_00];
    let base_ask = [base_bid[0] + 100, base_bid[1] + 100, base_bid[2] + 100];
    let start = Money(50_000_000);
    let session_id = 8600;
    let account_id = 9600;
    let db = tmp_db(tag);
    let cfg = risk_config(start, session_id);
    let mut oms =
        OrderManager::new_with_account(cfg, Some(db.clone()), session_id, account_id, start, 1)
            .unwrap();
    oms.set_validated_fee_policy(policy);
    oms.set_session_status(SessionStatus::Open);
    let digest = "ab".repeat(32);
    let mut rng = Rng(seed);
    let mut key_seq = 0u64;
    let mut cohort_seq = 1u64;
    let mut ts_ms = 10_000u64;
    let mut now_ns = 1_000_000_000u64;
    let mut fills_checked = 0usize;
    for _ in 0..steps {
        ts_ms += 100;
        now_ns += 1_000_000;
        let quotes = [
            (symbols[0], base_bid[0], base_ask[0]),
            (symbols[1], base_bid[1], base_ask[1]),
            (symbols[2], base_bid[2], base_ask[2]),
        ];
        let (normalizer, bindings) = make_normalizer(&quotes, ts_ms);
        let action = rng.range(100);
        if action < 45 {
            let idx = rng.range(3);
            key_seq += 1;
            let qty = Qty(1 + rng.range(6) as i64);
            let _ = oms.submit_order_validated(
                &format!("b-{key_seq}"),
                symbols[idx].to_string(),
                Side::Buy,
                Price(base_ask[idx]),
                qty,
                now_ns,
                &normalizer,
                &bindings,
                ts_ms,
            );
        } else if action < 70 {
            let idx = rng.range(3);
            let sellable = oms.sellable_quantity(symbols[idx]).0;
            if sellable > 0 {
                key_seq += 1;
                let qty = Qty(1 + rng.range(sellable.min(5) as usize) as i64);
                let _ = oms.submit_order_validated(
                    &format!("s-{key_seq}"),
                    symbols[idx].to_string(),
                    Side::Sell,
                    Price(base_bid[idx]),
                    qty,
                    now_ns,
                    &normalizer,
                    &bindings,
                    ts_ms,
                );
            }
        }

        let idx = rng.range(3);
        let allow_entries = rng.range(6) != 0;
        let allow_exits = rng.range(6) != 0 || !allow_entries;
        let market_invalid = rng.range(25) == 0;
        let best_ask = if allow_entries {
            let offset = (rng.range(3) as i64) * 50;
            Some((base_ask[idx] - offset, 1 + rng.range(8) as i64))
        } else {
            None
        };
        let best_bid = if allow_exits {
            let offset = (rng.range(3) as i64) * 50;
            Some((base_bid[idx] + offset, 1 + rng.range(8) as i64))
        } else {
            None
        };
        let outcome = oms
            .match_replay_cohort(&ReplayCohortInput {
                run_id: 1,
                cohort_seq,
                dataset_sha256: &digest,
                receive_ms: ts_ms,
                now_ns,
                symbol: symbols[idx],
                best_bid: best_bid.map(|(price, qty)| DepthLevel {
                    price: Price(price),
                    qty: Qty(qty),
                }),
                best_ask: best_ask.map(|(price, qty)| DepthLevel {
                    price: Price(price),
                    qty: Qty(qty),
                }),
                allow_entries,
                allow_exits,
                market_invalid,
                max_eligible_order_id: None,
            })
            .expect("seeded cohort must commit or fail closed");
        if market_invalid {
            assert_eq!(outcome.fills_committed, 0);
            assert!(!outcome.already_committed);
        } else {
            cohort_seq += 1;
        }
        fills_checked = verify_staged_state(&oms, account_id, start, policy, &symbols);
    }
    let summary = (
        oms.ledger().cash_balance,
        oms.ledger().realized_pnl,
        oms.ledger().cumulative_fees,
        fills_checked,
    );
    drop(oms);
    cleanup_db(&db);
    summary
}

#[test]
fn staged_overlay_matches_direct_apply_fill_for_legacy_fee_policy() {
    for seed in [0x0A11_0001u64, 0x0A11_0002, 0x0A11_0003] {
        let result = run_seeded_cohort_sequence(
            FeePolicyVersion::LegacyShare20V1,
            seed,
            80,
            &format!("legacy-{seed}"),
        );
        assert!(
            result.3 > 0,
            "legacy seeded sequence must exercise charged fills"
        );
    }
}

#[test]
fn staged_overlay_matches_charge_policy_reference_for_nse_estimate() {
    let mut total_fills = 0usize;
    for seed in [0x0B22_0001u64, 0x0B22_0002, 0x0B22_0003] {
        let result = run_seeded_cohort_sequence(
            FeePolicyVersion::NseCashIntradayEstimate2026V1,
            seed,
            80,
            &format!("nse-{seed}"),
        );
        assert!(
            result.3 > 0,
            "NSE seeded sequence must exercise charged fills"
        );
        total_fills += result.3;
    }
    assert!(total_fills > 0);

    let first = run_seeded_cohort_sequence(
        FeePolicyVersion::NseCashIntradayEstimate2026V1,
        0x0B22_9999,
        60,
        "nse-det-a",
    );
    let second = run_seeded_cohort_sequence(
        FeePolicyVersion::NseCashIntradayEstimate2026V1,
        0x0B22_9999,
        60,
        "nse-det-b",
    );
    assert_eq!(first, second, "deterministic replay must match exactly");
}

#[test]
fn legacy_fee_oracle_through_staged_overlay_path() {
    let start = Money(5_000_000);
    let session_id = 8701;
    let account_id = 9701;
    let db = tmp_db("legacy-oracle");
    let cfg = risk_config(start, session_id);
    let mut oms =
        OrderManager::new_with_account(cfg, None, session_id, account_id, start, 1).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (normalizer, bindings) = norm("RELIANCE", 99_99, 100_01, 1_000);
    let digest = "cd".repeat(32);

    let buy = oms
        .submit_order_validated(
            "oracle-buy",
            "RELIANCE".into(),
            Side::Buy,
            Price(100_00),
            Qty(10),
            1,
            &normalizer,
            &bindings,
            1_000,
        )
        .unwrap();
    let first = run_cohort(
        &mut oms,
        1,
        1,
        &digest,
        "RELIANCE",
        None,
        Some((100_00, 4)),
        1_000_000,
    );
    assert_eq!(first.filled_order_ids, vec![buy]);
    assert_eq!(
        oms.get_order(buy).unwrap().state,
        OrderState::PartiallyFilled
    );
    assert_eq!(oms.get_order(buy).unwrap().filled_qty, Qty(4));
    let second = run_cohort(
        &mut oms,
        1,
        2,
        &digest,
        "RELIANCE",
        None,
        Some((100_00, 6)),
        2_000_000,
    );
    assert_eq!(second.filled_order_ids, vec![buy]);
    assert_eq!(oms.get_order(buy).unwrap().state, OrderState::Filled);
    assert_eq!(oms.get_order(buy).unwrap().filled_qty, Qty(10));

    let sell = oms
        .submit_order_validated(
            "oracle-sell",
            "RELIANCE".into(),
            Side::Sell,
            Price(101_00),
            Qty(10),
            3,
            &normalizer,
            &bindings,
            1_000,
        )
        .unwrap();
    let third = run_cohort(
        &mut oms,
        1,
        3,
        &digest,
        "RELIANCE",
        Some((101_00, 2)),
        None,
        3_000_000,
    );
    assert_eq!(third.filled_order_ids, vec![sell]);
    assert_eq!(
        oms.get_order(sell).unwrap().state,
        OrderState::PartiallyFilled
    );
    assert_eq!(oms.get_order(sell).unwrap().filled_qty, Qty(2));
    let fourth = run_cohort(
        &mut oms,
        1,
        4,
        &digest,
        "RELIANCE",
        Some((101_00, 8)),
        None,
        4_000_000,
    );
    assert_eq!(fourth.filled_order_ids, vec![sell]);
    assert_eq!(oms.get_order(sell).unwrap().state, OrderState::Filled);
    assert_eq!(oms.get_order(sell).unwrap().filled_qty, Qty(10));

    // Legacy desktop oracle: closing cash 5,000,600 paise, fees 400, net +600.
    assert_eq!(oms.ledger().cash_balance, Money(5_000_600));
    assert_eq!(oms.ledger().cumulative_fees, Money(400));
    assert_eq!(oms.ledger().realized_pnl, Money(600));
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty::ZERO);
    assert_eq!(oms.ledger().position("RELIANCE"), None);
    assert_eq!(oms.total_reserved(), Money::ZERO);

    let mut reference = LedgerAccount::new(account_id, start);
    reference
        .apply_fill(1, "RELIANCE", Side::Buy, Qty(4), Price(100_00))
        .unwrap();
    reference
        .apply_fill(2, "RELIANCE", Side::Buy, Qty(6), Price(100_00))
        .unwrap();
    reference
        .apply_fill(3, "RELIANCE", Side::Sell, Qty(2), Price(101_00))
        .unwrap();
    reference
        .apply_fill(4, "RELIANCE", Side::Sell, Qty(8), Price(101_00))
        .unwrap();
    assert_eq!(
        oms.ledger().summary(Money::ZERO, &[], 0, 0),
        reference.summary(Money::ZERO, &[], 0, 0)
    );
    cleanup_db(&db);
}

#[test]
fn staged_overlay_replay_and_restart_are_idempotent() {
    let start = Money(5_000_000);
    let session_id = 8702;
    let account_id = 9702;
    let db = tmp_db("overlay-replay");
    let cfg = risk_config(start, session_id);
    let digest = "de".repeat(32);
    let mut oms = OrderManager::new_with_account(
        cfg.clone(),
        Some(db.clone()),
        session_id,
        account_id,
        start,
        1,
    )
    .unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (normalizer, bindings) = norm("RELIANCE", 99_99, 100_01, 1_000);
    let buy = oms
        .submit_order_validated(
            "replay-buy",
            "RELIANCE".into(),
            Side::Buy,
            Price(100_00),
            Qty(10),
            1,
            &normalizer,
            &bindings,
            1_000,
        )
        .unwrap();
    let input = ReplayCohortInput {
        run_id: 9,
        cohort_seq: 1,
        dataset_sha256: &digest,
        receive_ms: 1_000,
        now_ns: 1_000_000,
        symbol: "RELIANCE",
        best_bid: None,
        best_ask: Some(DepthLevel {
            price: Price(100_00),
            qty: Qty(4),
        }),
        allow_entries: true,
        allow_exits: true,
        market_invalid: false,
        max_eligible_order_id: Some(buy),
    };
    let first = oms.match_replay_cohort(&input).unwrap();
    assert!(!first.already_committed);
    assert_eq!(first.fills_committed, 1);
    assert_eq!(first.filled_order_ids, vec![buy]);

    let summary_once = oms.ledger().summary(oms.total_reserved(), &[], 0, 0);
    let lots_once = oms.ledger().lots_for("RELIANCE");
    let applied_once = oms.ledger().applied_fill_ids().clone();
    let reserved_once = oms.total_reserved();
    let filled_once = oms.get_order(buy).unwrap().filled_qty;
    let fills_once = oms.journal().unwrap().load_fills().unwrap().len();
    let entries_once = oms.journal().unwrap().load_ledger().unwrap().len();
    assert_eq!(fills_once, 1);
    assert_eq!(entries_once, 1);

    // Duplicate cohort replay is a strict no-op on every financial surface.
    let dup = oms.match_replay_cohort(&input).unwrap();
    assert!(dup.already_committed);
    assert_eq!(dup.fills_committed, 0);
    assert!(dup.filled_order_ids.is_empty());
    assert_eq!(
        oms.ledger().summary(oms.total_reserved(), &[], 0, 0),
        summary_once
    );
    assert_eq!(oms.ledger().lots_for("RELIANCE"), lots_once);
    assert_eq!(oms.ledger().applied_fill_ids(), &applied_once);
    assert_eq!(oms.total_reserved(), reserved_once);
    assert_eq!(oms.get_order(buy).unwrap().filled_qty, filled_once);
    assert_eq!(
        oms.journal().unwrap().load_fills().unwrap().len(),
        fills_once
    );
    assert_eq!(
        oms.journal().unwrap().load_ledger().unwrap().len(),
        entries_once
    );
    drop(oms);

    // Restart reconciliation restores identical state and still deduplicates.
    let mut recovered =
        OrderManager::recover(cfg, db.clone(), session_id, account_id, 2_000_000).unwrap();
    assert!(!recovered.is_recovery_blocked());
    assert_eq!(recovered.total_reserved(), reserved_once);
    assert_eq!(
        recovered
            .ledger()
            .summary(recovered.total_reserved(), &[], 0, 0),
        summary_once
    );
    assert_eq!(recovered.ledger().lots_for("RELIANCE"), lots_once);
    assert_eq!(recovered.ledger().applied_fill_ids(), &applied_once);
    assert_eq!(recovered.get_order(buy).unwrap().filled_qty, filled_once);
    let dup_after_restart = recovered.match_replay_cohort(&input).unwrap();
    assert!(dup_after_restart.already_committed);
    assert_eq!(dup_after_restart.fills_committed, 0);
    assert_eq!(
        recovered
            .ledger()
            .summary(recovered.total_reserved(), &[], 0, 0),
        summary_once
    );
    assert_eq!(
        recovered.journal().unwrap().load_fills().unwrap().len(),
        fills_once
    );

    // Tampered digest for the committed cohort still fails closed, untouched.
    let tampered_digest = "ef".repeat(32);
    let tampered = recovered.match_replay_cohort(&ReplayCohortInput {
        run_id: 9,
        cohort_seq: 1,
        dataset_sha256: &tampered_digest,
        receive_ms: 1_000,
        now_ns: 1_000_000,
        symbol: "RELIANCE",
        best_bid: None,
        best_ask: None,
        allow_entries: false,
        allow_exits: false,
        market_invalid: false,
        max_eligible_order_id: None,
    });
    assert!(matches!(tampered, Err(OmsError::RecoveryInconsistent(_))));
    assert_eq!(
        recovered
            .ledger()
            .summary(recovered.total_reserved(), &[], 0, 0),
        summary_once
    );
    assert_eq!(recovered.ledger().applied_fill_ids(), &applied_once);
    drop(recovered);
    cleanup_db(&db);
}

#[test]
fn abandoned_overlay_leaves_ledger_orders_and_journal_unchanged() {
    let start = Money(1_000_000);
    let session_id = 8703;
    let account_id = 9703;
    let db = tmp_db("overlay-rollback");
    let cfg = risk_config(start, session_id);
    let digest = "fa".repeat(32);
    let mut oms =
        OrderManager::new_with_account(cfg, Some(db.clone()), session_id, account_id, start, 1)
            .unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (normalizer, bindings) = norm("RELIANCE", 999, 1_000, 1_000);

    // Seed 100 shares @ 1,000 paise: cost 100_000 + 2_000 fee = 102_000.
    let seed = oms
        .submit_order_validated(
            "rollback-seed",
            "RELIANCE".into(),
            Side::Buy,
            Price(1_000),
            Qty(100),
            1,
            &normalizer,
            &bindings,
            1_000,
        )
        .unwrap();
    let seed_outcome = run_cohort(
        &mut oms,
        1,
        1,
        &digest,
        "RELIANCE",
        None,
        Some((1_000, 100)),
        1_000_000,
    );
    assert_eq!(seed_outcome.filled_order_ids, vec![seed]);
    assert_eq!(oms.ledger().cash_balance, Money(898_000));
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty(100));

    // Resting buy reserves 522 * (1_700 + 20) = 897_840, leaving 160 slack.
    let resting = oms
        .submit_order_validated(
            "rollback-buy",
            "RELIANCE".into(),
            Side::Buy,
            Price(1_700),
            Qty(522),
            2,
            &normalizer,
            &bindings,
            1_000,
        )
        .unwrap();
    assert_eq!(oms.total_reserved(), Money(897_840));
    // Resting sell of all 100 shares at a 1-paise limit (20-paise fee > gross).
    let exit = oms
        .submit_order_validated(
            "rollback-sell",
            "RELIANCE".into(),
            Side::Sell,
            Price(1),
            Qty(100),
            3,
            &normalizer,
            &bindings,
            1_000,
        )
        .unwrap();
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty::ZERO);

    let summary_before = oms.ledger().summary(oms.total_reserved(), &[], 0, 0);
    let lots_before = oms.ledger().lots_for("RELIANCE");
    let applied_before = oms.ledger().applied_fill_ids().clone();
    let reserved_before = oms.total_reserved();
    let resting_before = oms.get_order(resting).unwrap().clone();
    let exit_before = oms.get_order(exit).unwrap().clone();
    let st_before = oms.risk_engine().get_session_state();
    let fills_before = oms.journal().unwrap().load_fills().unwrap().len();
    let entries_before = oms.journal().unwrap().load_ledger().unwrap().len();
    let cohorts_before = oms.journal().unwrap().load_matcher_cohorts().unwrap().len();

    // First fitted buy fills 1 @ 1_700 and stages cleanly (cash 896_280 >=
    // reserved 896_120). Then the sell of 100 @ 1 costs 2_000 fee against 100
    // gross: cash 894_380 < reserved 896_120 rejects the whole cohort.
    let failed = oms.match_replay_cohort(&ReplayCohortInput {
        run_id: 1,
        cohort_seq: 2,
        dataset_sha256: &digest,
        receive_ms: 2_000,
        now_ns: 2_000_000,
        symbol: "RELIANCE",
        best_bid: Some(DepthLevel {
            price: Price(1),
            qty: Qty(100),
        }),
        best_ask: Some(DepthLevel {
            price: Price(1_700),
            qty: Qty(1),
        }),
        allow_entries: true,
        allow_exits: true,
        market_invalid: false,
        max_eligible_order_id: None,
    });
    match failed {
        Err(OmsError::InsufficientAvailableFunds(order, required, available)) => {
            assert_eq!(order, exit);
            assert_eq!(required, Money(896_120));
            assert_eq!(available, Money(894_380));
        }
        other => panic!("unexpected cohort outcome: {other:?}"),
    }

    // Zero partial state: staged buy fill and staged sell mutation are abandoned.
    assert_eq!(
        oms.ledger().summary(oms.total_reserved(), &[], 0, 0),
        summary_before
    );
    assert_eq!(oms.ledger().lots_for("RELIANCE"), lots_before);
    assert_eq!(oms.ledger().applied_fill_ids(), &applied_before);
    assert_eq!(oms.ledger().cash_balance, Money(898_000));
    assert_eq!(oms.ledger().realized_pnl, Money::ZERO);
    assert_eq!(oms.ledger().cumulative_fees, Money(2_000));
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty(100));
    assert_eq!(oms.total_reserved(), reserved_before);
    assert_eq!(oms.get_order(resting).unwrap(), &resting_before);
    assert_eq!(oms.get_order(exit).unwrap(), &exit_before);
    assert_eq!(oms.get_order(resting).unwrap().filled_qty, Qty::ZERO);
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty::ZERO);
    assert_eq!(
        oms.journal().unwrap().load_fills().unwrap().len(),
        fills_before
    );
    assert_eq!(
        oms.journal().unwrap().load_ledger().unwrap().len(),
        entries_before
    );
    assert_eq!(
        oms.journal().unwrap().load_matcher_cohorts().unwrap().len(),
        cohorts_before
    );
    let st_after = oms.risk_engine().get_session_state();
    assert_eq!(st_after.cash_balance, st_before.cash_balance);
    assert_eq!(st_after.realized_pnl, st_before.realized_pnl);
    assert_eq!(st_after.cumulative_fees, st_before.cumulative_fees);
    assert_eq!(st_after.reserved_capital, st_before.reserved_capital);
    assert_eq!(
        st_after.max_cost_basis_equity,
        st_before.max_cost_basis_equity
    );
    assert_eq!(st_after.positions.len(), st_before.positions.len());
    assert!(!oms.is_recovery_blocked());

    drop(oms);
    cleanup_db(&db);
}

#[test]
fn sell_side_reservation_and_refund_parity_through_staged_path() {
    let start = Money(5_000_000);
    let session_id = 8704;
    let account_id = 9704;
    let db = tmp_db("sell-parity");
    let cfg = risk_config(start, session_id);
    let digest = "bc".repeat(32);
    let symbols = ["RELIANCE"];
    let mut oms =
        OrderManager::new_with_account(cfg, Some(db.clone()), session_id, account_id, start, 1)
            .unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (normalizer, bindings) = norm("RELIANCE", 9_999, 10_001, 1_000);

    // Seed long 10 @ 10_000 paise through the staged overlay path.
    let buy = oms
        .submit_order_validated(
            "sell-parity-buy",
            "RELIANCE".into(),
            Side::Buy,
            Price(10_000),
            Qty(10),
            1,
            &normalizer,
            &bindings,
            1_000,
        )
        .unwrap();
    let buy_out = run_cohort(
        &mut oms,
        1,
        1,
        &digest,
        "RELIANCE",
        None,
        Some((10_000, 10)),
        1_000_000,
    );
    assert_eq!(buy_out.filled_order_ids, vec![buy]);
    assert_eq!(oms.ledger().cash_balance, Money(4_899_800));
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty(10));
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(10));

    // Sell reservation: 6 shares reserve inventory, not cash.
    let sell_partial = oms
        .submit_order_validated(
            "sell-parity-s1",
            "RELIANCE".into(),
            Side::Sell,
            Price(11_000),
            Qty(6),
            2,
            &normalizer,
            &bindings,
            1_000,
        )
        .unwrap();
    assert_eq!(oms.total_reserved(), Money::ZERO);
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(4));
    // Over-reserving a second sell is rejected without changing reservations.
    let over_sell = oms.submit_order_validated(
        "sell-parity-s2",
        "RELIANCE".into(),
        Side::Sell,
        Price(11_000),
        Qty(5),
        3,
        &normalizer,
        &bindings,
        1_000,
    );
    match over_sell {
        Err(OmsError::InsufficientHoldings(order, symbol, required, available)) => {
            assert_ne!(order, sell_partial);
            assert_eq!(symbol, "RELIANCE");
            assert_eq!(required, Qty(5));
            assert_eq!(available, Qty(4));
        }
        other => panic!("expected insufficient holdings, got {other:?}"),
    }
    assert_eq!(oms.total_reserved(), Money::ZERO);
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(4));

    // Partial sell fill of 2 @ 11_000: reservation shrinks to remaining 4.
    let partial_out = run_cohort(
        &mut oms,
        1,
        2,
        &digest,
        "RELIANCE",
        Some((11_000, 2)),
        None,
        2_000_000,
    );
    assert_eq!(partial_out.filled_order_ids, vec![sell_partial]);
    let partial_order = oms.get_order(sell_partial).unwrap();
    assert_eq!(partial_order.state, OrderState::PartiallyFilled);
    assert_eq!(partial_order.filled_qty, Qty(2));
    assert_eq!(partial_order.reserved_capital, Money::ZERO);
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty(8));
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(4));
    assert_eq!(oms.ledger().cash_balance, Money(4_921_760));
    assert_eq!(oms.ledger().cumulative_fees, Money(240));
    assert_eq!(oms.ledger().realized_pnl, Money(1_920));
    {
        let journal = oms.journal().unwrap();
        let fills = journal.load_fills().unwrap();
        let entries = journal.load_ledger().unwrap();
        assert_eq!(fills.len(), 2);
        let reference = rebuild_reference_from_journal(&oms, account_id, start, &fills, &entries);
        assert_overlay_matches_reference(&oms, &reference, &symbols);
    }

    // Cancel refunds the remaining 4-share inventory reservation, ledger unchanged.
    let summary_before_cancel = oms.ledger().summary(oms.total_reserved(), &[], 0, 0);
    oms.cancel_order(sell_partial, 3_000_000).unwrap();
    assert_eq!(
        oms.get_order(sell_partial).unwrap().state,
        OrderState::Canceled
    );
    assert_eq!(oms.get_order(sell_partial).unwrap().filled_qty, Qty(2));
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(8));
    assert_eq!(
        oms.ledger().summary(oms.total_reserved(), &[], 0, 0),
        summary_before_cancel
    );

    // Full exit of remaining 8 @ 11_000 through the staged path.
    let sell_full = oms
        .submit_order_validated(
            "sell-parity-s3",
            "RELIANCE".into(),
            Side::Sell,
            Price(11_000),
            Qty(8),
            4,
            &normalizer,
            &bindings,
            1_000,
        )
        .unwrap();
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty::ZERO);
    let full_out = run_cohort(
        &mut oms,
        1,
        3,
        &digest,
        "RELIANCE",
        Some((11_000, 8)),
        None,
        4_000_000,
    );
    assert_eq!(full_out.filled_order_ids, vec![sell_full]);
    assert_eq!(oms.get_order(sell_full).unwrap().state, OrderState::Filled);
    assert_eq!(oms.get_order(sell_full).unwrap().filled_qty, Qty(8));
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty::ZERO);
    assert_eq!(oms.ledger().position("RELIANCE"), None);
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty::ZERO);
    assert_eq!(oms.total_reserved(), Money::ZERO);
    assert_eq!(oms.ledger().cash_balance, Money(5_009_600));
    assert_eq!(oms.ledger().cumulative_fees, Money(400));
    assert_eq!(oms.ledger().realized_pnl, Money(9_600));
    {
        let journal = oms.journal().unwrap();
        let fills = journal.load_fills().unwrap();
        let entries = journal.load_ledger().unwrap();
        assert_eq!(fills.len(), 3);
        let reference = rebuild_reference_from_journal(&oms, account_id, start, &fills, &entries);
        assert_overlay_matches_reference(&oms, &reference, &symbols);
    }

    drop(oms);
    cleanup_db(&db);
}
