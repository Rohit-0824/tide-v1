//! PT-20 / V6-43 / V6-46 End-to-end deterministic autonomous paper-session
//! acceptance test (`SIMULATION_ONLY`).
//!
//! Exercises the full connected pipeline:
//! virtual capital (PT-01 / K-004) -> authoritative qualification projection
//! (V6-18 / K-001) -> market feed readiness & normalized observations (PT-02)
//! -> qualified strategy signal intent (PT-11 / K-005) -> independent
//! RiskEngine & OMS admission (PT-12) -> simulated execution & fees (PT-13)
//! -> durable SQLite ledger & restart recovery (PT-14) -> checked-paise
//! gross/realized/unrealized/fees/net P&L & Unavailable on stale marks
//! (PT-15 / K-009) -> audit trail digest parity across two clean runs.

use core_types::{Money, Price, Qty, Side};
use core_types::fees::{
    ChargeExchange, ChargeQuery, ChargeRuleRegistry, ChargeSegment, InstrumentClass,
    FEE_MODEL_UNVERIFIED,
};
use core_types::rules::EffectiveDate;
use hft_app::{
    parse_virtual_capital, AppConfig, ControlCommand, ControlResponse, ControlService,
    FeedTransportEvent, PaperObservation, PaperStrategyDecision, PaperStrategyEvaluator,
    SessionStatus, StrategyAbstentionReason, StrategyIdentity, StrategySignal,
    StrategySignalMetadata, TRADING_CLASSIFICATION_SIMULATION_ONLY,
};
use market_data::{
    FeedAction, FeedStatus, InstrumentId, PriceLevelInput, RawInstrumentMetadata, RawSnapshot,
    SourceClass, SourceEvent, StreamId,
};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const FIXED_NOW_MS: u64 = 1_700_000_000_000;
const TEST_CANDIDATE_SHA: &str =
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, PartialEq, Eq)]
struct SessionDigest {
    order_count: usize,
    positions_count: usize,
    cash_balance: Option<Money>,
    available_funds: Option<Money>,
    reserved_funds: Option<Money>,
    realized_pnl: Option<Money>,
    unrealized_pnl: Option<Money>,
    fees: Option<Money>,
    net_pnl: Option<Money>,
    gross_pnl: Option<Money>,
    stale_unrealized: Option<Money>,
    stale_net: Option<Money>,
    stale_gross: Option<Money>,
    recovered_cash: Option<Money>,
    recovered_reserved: Option<Money>,
    recovered_orders: usize,
    audit_digest_hex: String,
    demo_invalid_rejected: bool,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn make_test_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "tide-v6-pt20-{label}-{}-{nanos}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_config(dir: &Path, capital: Money) -> AppConfig {
    let mut cfg = AppConfig {
        data_dir: dir.display().to_string(),
        journal_path: dir.join("journal.sqlite").display().to_string(),
        emergency_lock_path: dir.join("emergency.lock").display().to_string(),
        demo_capital: capital,
        ..AppConfig::default()
    };
    cfg.risk.session_id = (1u128..1000)
        .find(|&s| hft_app::derive_account_id_checked(s).is_ok())
        .expect("valid deterministic session_id");
    cfg.risk.max_capital = capital;
    cfg.risk.live_trading_enabled = false;
    cfg
}

fn write_qualified_projection(dir: &Path, strategy_id: &str, version: &str, sha: &str) {
    let projection = format!(
        r#"{{
            "schema_version": "v1",
            "simulation_only": true,
            "eligible_dataset_available": true,
            "independent_review_complete": true,
            "experiments": [
                {{"experiment_id":"exp-pt20","attempt_id":"att-20",
                  "strategy_identity":{{"strategy_id":"{strategy_id}","strategy_version":"{version}"}},
                  "candidate_sha256":"{sha}","stage":"validation","outcome":"QUALIFIED",
                  "failed_checks":[],"reason":"pt20 qualified simulation fixture",
                  "trial_count":1,"sample_info":{{"session_count":5}},
                  "identity_resolved":true,"simulation_only":true,
                  "authorizes_live_trading":false,"mutates_oms_or_risk":false}},
                {{"experiment_id":"exp-pt20-beta","attempt_id":"att-21",
                  "strategy_identity":{{"strategy_id":"pt20.beta","strategy_version":"1.0.0"}},
                  "candidate_sha256":"{sha}","stage":"validation","outcome":"QUALIFIED",
                  "failed_checks":[],"reason":"pt20 secondary qualified simulation fixture",
                  "trial_count":1,"sample_info":{{"session_count":5}},
                  "identity_resolved":true,"simulation_only":true,
                  "authorizes_live_trading":false,"mutates_oms_or_risk":false}}
            ]
        }}"#
    );
    let digest = sha256_hex(projection.as_bytes());
    std::fs::write(dir.join("qualification_status.json"), &projection).unwrap();
    std::fs::write(
        dir.join("qualification_projection_publication.json"),
        format!(r#"{{"status":"OK","projection_sha256":"{digest}"}}"#),
    )
    .unwrap();
}

fn tcs_snapshot(ts_ms: u64, bid: i64, ask: i64) -> SourceEvent {
    SourceEvent::Snapshot(RawSnapshot {
        stream_id: StreamId::new("pt20-feed").unwrap(),
        instrument_id: InstrumentId::new("TCS").unwrap(),
        source_class: SourceClass::Synthetic,
        sequence: None,
        source_time_ms: ts_ms,
        bids: vec![PriceLevelInput {
            price_paise: bid,
            qty_shares: 100,
        }],
        asks: vec![PriceLevelInput {
            price_paise: ask,
            qty_shares: 100,
        }],
        last_trade: None,
    })
}

fn start_ready_feed(svc: &mut ControlService, now_ms: u64) -> u64 {
    let ControlResponse::MarketFeed {
        action: FeedAction::Authorize { generation },
        ..
    } = svc
        .handle_command(
            ControlCommand::StartMarketFeed {
                stream_id: "pt20-feed".into(),
                instrument_id: "TCS".into(),
            },
            now_ms,
        )
        .unwrap()
    else {
        panic!("expected FeedAction::Authorize");
    };
    svc.handle_command(
        ControlCommand::RegisterMarketInstrument {
            metadata: RawInstrumentMetadata {
                instrument_id: InstrumentId::new("TCS").unwrap(),
                source_class: SourceClass::Synthetic,
                tick_size_paise: 1,
                lot_size_shares: 1,
                lower_circuit_paise: None,
                upper_circuit_paise: None,
                valid_from_ms: 0,
                valid_until_ms: None,
            },
        },
        now_ms,
    )
    .unwrap();
    svc.handle_command(
        ControlCommand::MarketFeedTransportEvent {
            generation,
            event: FeedTransportEvent::Connected,
            jitter_ms: 0,
        },
        now_ms,
    )
    .unwrap();
    svc.handle_command(
        ControlCommand::MarketFeedTransportEvent {
            generation,
            event: FeedTransportEvent::MarketEligible(true),
            jitter_ms: 0,
        },
        now_ms,
    )
    .unwrap();
    svc.handle_command(
        ControlCommand::ApplyMarketFeedEvents {
            generation,
            events: vec![tcs_snapshot(now_ms, 100_00, 101_00)],
        },
        now_ms,
    )
    .unwrap();
    assert_eq!(svc.feed_status(), FeedStatus::BookReady { generation });
    generation
}

fn qualified_signal(strategy_id: &str, version: &str, signal_id: &str, qty: i64) -> StrategySignal {
    StrategySignal {
        identity: StrategyIdentity {
            strategy_id: strategy_id.into(),
            strategy_version: version.into(),
            experiment_id: "exp-pt20".into(),
            attempt_id: "att-20".into(),
            candidate_sha256: TEST_CANDIDATE_SHA.into(),
        },
        metadata: StrategySignalMetadata {
            signal_id: signal_id.into(),
            classification: TRADING_CLASSIFICATION_SIMULATION_ONLY.into(),
            generated_at_ms: FIXED_NOW_MS,
            reduce_only: false,
            rationale: Some("pt20 deterministic signal".into()),
            feed_generation: 0,
            market_generation: 0,
            tick_sequence: 0,
        },
        symbol: "TCS".into(),
        side: Side::Buy,
        price: Price(100_00),
        qty: Qty(qty),
    }
}

fn run_deterministic_session(label: &str) -> SessionDigest {
    let dir = make_test_dir(label);
    let capital = parse_virtual_capital("1000000.00").unwrap();
    let config = make_config(&dir, capital);
    write_qualified_projection(&dir, "pt20.alpha", "1.0.0", TEST_CANDIDATE_SHA);

    let mut svc = ControlService::open(config.clone()).unwrap();

    // 1. Qualification status is honest, SIMULATION_ONLY, never authorizes live.
    let ControlResponse::QualificationStatus(qual) = svc
        .handle_command(ControlCommand::ReadQualificationStatus, FIXED_NOW_MS)
        .unwrap()
    else {
        panic!("expected QualificationStatus");
    };
    assert_eq!(qual.state, "QUALIFIED");
    assert!(qual.simulation_only);
    assert!(!qual.authorizes_live_trading);
    assert!(!qual.mutates_oms_or_risk);

    // 2. Start ready market feed and supervised session.
    let feed_gen = start_ready_feed(&mut svc, FIXED_NOW_MS);
    svc.supervisor_start(FIXED_NOW_MS, &|| true, true).unwrap();
    let _ = svc.autonomous_paper_tick(FIXED_NOW_MS, 0, &|| true, "TCS", &mut []).unwrap();

    // 3. Unqualified signal fails closed with zero orders submitted.
    let mut bad_sig = qualified_signal("pt20.unqualified", "1.0.0", "sig-bad", 1);
    bad_sig.metadata.feed_generation = feed_gen;
    bad_sig.metadata.market_generation = svc.market_generation();
    bad_sig.metadata.tick_sequence = svc.scheduler_tick_sequence();
    assert!(svc
        .submit_qualified_strategy_signals(FIXED_NOW_MS + 10, 0, &|| true, &[bad_sig])
        .is_err());
    assert!(svc.order_manager().orders_sorted().is_empty());

    // 4. Qualified signal emits typed SIMULATION_ONLY intent through RiskEngine + OMS.
    let mut ok_sig = qualified_signal("pt20.alpha", "1.0.0", "sig-ok-1", 2);
    ok_sig.metadata.feed_generation = feed_gen;
    ok_sig.metadata.market_generation = svc.market_generation();
    ok_sig.metadata.tick_sequence = svc.scheduler_tick_sequence();
    let tick = svc
        .submit_qualified_strategy_signals(FIXED_NOW_MS + 20, 0, &|| true, &[ok_sig])
        .unwrap();
    assert_eq!(tick.orders_submitted, 1);

    // 5. Run deterministic demo scenario (fill + fees + marks + oversized rejection).
    let ControlResponse::DemoScenario(demo) = svc
        .handle_command(ControlCommand::RunDemoScenario, FIXED_NOW_MS + 30)
        .unwrap()
    else {
        panic!("expected DemoScenario");
    };
    assert_eq!(demo.classification, TRADING_CLASSIFICATION_SIMULATION_ONLY);
    assert!(demo.valid_order_filled);
    assert!(demo.invalid_order_rejected);

    // 6. Verify fresh P&L components (gross = net + fees) and stale mark -> Unavailable (None).
    let fresh = svc.account_snapshot(FIXED_NOW_MS + 30);
    assert_eq!(fresh.trading_classification, TRADING_CLASSIFICATION_SIMULATION_ONLY);
    let net = fresh.net_pnl.expect("fresh net_pnl required");
    let fees = fresh.fees.expect("fresh fees required");
    assert!(fees.0 > 0, "expected non-zero simulated fees");
    assert!(
        fresh.reserved_funds.expect("reserved_funds required").0 > 0,
        "expected non-zero reservation for resting qualified TCS entry"
    );
    assert_eq!(fresh.gross_pnl, net.checked_add(fees));

    let stale = svc.account_snapshot(FIXED_NOW_MS + 3_600_000);
    assert_eq!(stale.unrealized_pnl, None);
    assert_eq!(stale.net_pnl, None);
    assert_eq!(stale.gross_pnl, None);

    // 7. Digest durable audit event types + classifications (independent of wall clock).
    let ControlResponse::ActivityAndAudit(events) = svc
        .handle_command(
            ControlCommand::ReadActivityAndAuditEvents { limit: 200 },
            FIXED_NOW_MS + 30,
        )
        .unwrap()
    else {
        panic!("expected ActivityAndAudit");
    };
    assert!(!events.activity.is_empty());
    let mut audit_hasher = Sha256::new();
    for act in &events.activity {
        audit_hasher.update(format!("{:?}", act.kind).as_bytes());
        audit_hasher.update(b"|");
        audit_hasher.update(act.title.as_bytes());
        audit_hasher.update(b"|");
        audit_hasher.update(if act.critical { b"1" } else { b"0" });
        audit_hasher.update(b"\n");
    }
    for ev in &events.audit_events {
        audit_hasher.update(ev.event_type.as_bytes());
        audit_hasher.update(b"|");
        audit_hasher.update(ev.classification.as_bytes());
        audit_hasher.update(b"\n");
    }
    let audit_digest_hex = format!("{:x}", audit_hasher.finalize());

    let ControlResponse::FinancialHistory(hist) = svc
        .handle_command(
            ControlCommand::ReadFinancialHistory { limit: 50 },
            FIXED_NOW_MS + 30,
        )
        .unwrap()
    else {
        panic!("expected FinancialHistory");
    };
    let order_count = hist.total_order_count;
    let positions_count = hist.positions.len();

    drop(svc);

    // 8. Durable SQLite restart recovery preserves cash, positions, and order
    //    history; ControlService::open safely cancels unattended resting entry
    //    orders and releases their exact reservation back to available_funds.
    let recovered = ControlService::open(config).unwrap();
    let rec_snap = recovered.account_snapshot(FIXED_NOW_MS + 40);
    let rec_orders = recovered.order_manager().orders_sorted().len();
    assert_eq!(rec_snap.cash_balance, fresh.cash_balance);
    assert_eq!(rec_snap.reserved_funds, Some(Money::ZERO));
    assert_eq!(
        rec_snap.available_funds,
        fresh
            .available_funds
            .and_then(|avail| fresh.reserved_funds.and_then(|res| avail.checked_add(res)))
    );
    assert_eq!(rec_snap.positions.len(), positions_count);
    assert_eq!(rec_orders, order_count);

    drop(recovered);
    let _ = std::fs::remove_dir_all(&dir);

    SessionDigest {
        order_count,
        positions_count,
        cash_balance: fresh.cash_balance,
        available_funds: fresh.available_funds,
        reserved_funds: fresh.reserved_funds,
        realized_pnl: fresh.realized_pnl,
        unrealized_pnl: fresh.unrealized_pnl,
        fees: fresh.fees,
        net_pnl: fresh.net_pnl,
        gross_pnl: fresh.gross_pnl,
        stale_unrealized: stale.unrealized_pnl,
        stale_net: stale.net_pnl,
        stale_gross: stale.gross_pnl,
        recovered_cash: rec_snap.cash_balance,
        recovered_reserved: rec_snap.reserved_funds,
        recovered_orders: rec_orders,
        audit_digest_hex,
        demo_invalid_rejected: demo.invalid_order_rejected,
    }
}

#[test]
fn pt20_e2e_two_clean_deterministic_runs_match_and_recover() {
    let run_a = run_deterministic_session("run-a");
    let run_b = run_deterministic_session("run-b");
    assert_eq!(run_a, run_b);
    assert!(run_a.demo_invalid_rejected);
    assert_eq!(run_a.order_count, 3); // 1 qualified TCS resting order + 1 filled RELIANCE demo order + 1 risk-rejected RELIANCE demo order
    assert_eq!(run_a.positions_count, 1);
    assert_eq!(run_a.stale_unrealized, None);
    assert_eq!(run_a.stale_net, None);
    assert_eq!(run_a.stale_gross, None);
}

#[test]
fn pt20_e2e_emergency_lock_blocks_qualified_entries_and_persists_across_restart() {
    let dir = make_test_dir("emergency");
    let capital = parse_virtual_capital("1000000.00").unwrap();
    let config = make_config(&dir, capital);
    write_qualified_projection(&dir, "pt20.alpha", "1.0.0", TEST_CANDIDATE_SHA);

    let mut svc = ControlService::open(config.clone()).unwrap();
    start_ready_feed(&mut svc, FIXED_NOW_MS);
    svc.supervisor_start(FIXED_NOW_MS, &|| true, true).unwrap();

    // Pre-lock demo fill establishes a durable confirmed position.
    svc.handle_command(ControlCommand::RunDemoScenario, FIXED_NOW_MS + 10)
        .unwrap();
    let before_positions = svc.account_snapshot(FIXED_NOW_MS + 10).positions;
    assert_eq!(before_positions.len(), 1);

    // Engage emergency lock.
    svc.handle_command(ControlCommand::EngageEmergencyLock, FIXED_NOW_MS + 20)
        .unwrap();

    // New qualified entry signal must NOT submit while emergency lock is engaged.
    let blocked_sig = qualified_signal("pt20.alpha", "1.0.0", "sig-after-lock", 1);
    let out = svc
        .submit_qualified_strategy_signals(FIXED_NOW_MS + 30, 0, &|| true, &[blocked_sig])
        .unwrap();
    assert_eq!(out.orders_submitted, 0);
    assert_eq!(out.session_status, SessionStatus::Paused);
    assert!(svc.account_snapshot(FIXED_NOW_MS + 30).emergency_lock);
    assert_eq!(
        svc.account_snapshot(FIXED_NOW_MS + 30).positions.len(),
        before_positions.len()
    );
    assert!(svc.supervisor_resume(FIXED_NOW_MS + 40, &|| true, false).is_err());

    drop(svc);

    // Restart preserves emergency lock latch and confirmed positions.
    let mut reopened = ControlService::open(config).unwrap();
    assert!(reopened.account_snapshot(FIXED_NOW_MS + 50).emergency_lock);
    assert_eq!(
        reopened.account_snapshot(FIXED_NOW_MS + 50).positions.len(),
        before_positions.len()
    );
    assert!(reopened
        .handle_command(
            ControlCommand::UnlockEmergency {
                operator_authorized: false,
                reason: "unauthorized".into(),
            },
            FIXED_NOW_MS + 60,
        )
        .is_err());
    assert!(reopened.account_snapshot(FIXED_NOW_MS + 60).emergency_lock);

    drop(reopened);
    let _ = std::fs::remove_dir_all(&dir);
}

struct TestEvaluator {
    identity: StrategyIdentity,
    decision: Option<PaperStrategyDecision>,
    calls: usize,
}

impl PaperStrategyEvaluator for TestEvaluator {
    fn identity(&self) -> &StrategyIdentity {
        &self.identity
    }

    fn evaluate(&mut self, obs: &PaperObservation) -> PaperStrategyDecision {
        self.calls += 1;
        assert_eq!(obs.symbol, "TCS");
        match self.decision.clone() {
            Some(PaperStrategyDecision::Signal(mut sig)) => {
                sig.metadata.feed_generation = obs.feed_generation;
                sig.metadata.market_generation = obs.market_generation;
                sig.metadata.tick_sequence = obs.tick_sequence;
                PaperStrategyDecision::Signal(sig)
            }
            other => other.unwrap_or(PaperStrategyDecision::Abstain(
                StrategyAbstentionReason::WarmupIncomplete,
            )),
        }
    }
}

#[test]
fn pt20_autonomous_scheduler_filters_unqualified_abstains_on_stale_and_honors_emergency_lock() {
    let dir = make_test_dir("autonomous-sched");
    let capital = parse_virtual_capital("1000000.00").unwrap();
    let config = make_config(&dir, capital);
    write_qualified_projection(&dir, "pt20.alpha", "1.0.0", TEST_CANDIDATE_SHA);

    let mut svc = ControlService::open(config).unwrap();
    start_ready_feed(&mut svc, FIXED_NOW_MS);
    svc.supervisor_start(FIXED_NOW_MS, &|| true, true).unwrap();

    let qual_sig = qualified_signal("pt20.alpha", "1.0.0", "auto-sig-1", 2);
    let unqual_sig = qualified_signal("pt20.rogue", "1.0.0", "rogue-sig-1", 1);

    let mut qualified_ev = TestEvaluator {
        identity: qual_sig.identity.clone(),
        decision: Some(PaperStrategyDecision::Signal(qual_sig)),
        calls: 0,
    };
    let mut unqualified_ev = TestEvaluator {
        identity: unqual_sig.identity.clone(),
        decision: Some(PaperStrategyDecision::Signal(unqual_sig)),
        calls: 0,
    };
    let mut warmup_ev = TestEvaluator {
        identity: StrategyIdentity {
            strategy_id: "pt20.beta".into(),
            strategy_version: "1.0.0".into(),
            experiment_id: "exp-pt20-beta".into(),
            attempt_id: "att-21".into(),
            candidate_sha256: TEST_CANDIDATE_SHA.into(),
        },
        decision: Some(PaperStrategyDecision::Abstain(
            StrategyAbstentionReason::WarmupIncomplete,
        )),
        calls: 0,
    };

    let mut invalid_sig = qualified_signal("pt20.alpha", "1.0.0", "bad-live-sig", 1);
    invalid_sig.metadata.classification = "LIVE".into();
    let mut invalid_ev = TestEvaluator {
        identity: invalid_sig.identity.clone(),
        decision: Some(PaperStrategyDecision::Signal(invalid_sig)),
        calls: 0,
    };

    let report = svc
        .autonomous_paper_tick(
            FIXED_NOW_MS + 20,
            0,
            &|| true,
            "TCS",
            &mut [&mut qualified_ev, &mut unqualified_ev, &mut warmup_ev, &mut invalid_ev],
        )
        .unwrap();

    assert_eq!(report.evaluated_count, 3);
    assert_eq!(report.signals_emitted, 1);
    assert_eq!(report.tick_outcome.orders_submitted, 1);
    assert_eq!(unqualified_ev.calls, 0);
    assert_eq!(qualified_ev.calls, 1);
    assert_eq!(warmup_ev.calls, 1);
    assert_eq!(invalid_ev.calls, 1);
    assert!(report
        .abstentions
        .iter()
        .any(|(id, r)| id == "pt20.rogue" && *r == StrategyAbstentionReason::UnqualifiedStrategy));
    assert!(report
        .abstentions
        .iter()
        .any(|(id, r)| id == "pt20.beta" && *r == StrategyAbstentionReason::WarmupIncomplete));
    assert!(report
        .abstentions
        .iter()
        .any(|(id, r)| id == "pt20.alpha" && matches!(r, StrategyAbstentionReason::InvalidSignal(_))));
    assert_eq!(svc.order_manager().orders_sorted().len(), 1);

    // Cross-tick duplicate signal_id abstains with DuplicateSignal (zero resubmission).
    let dup_report = svc
        .autonomous_paper_tick(
            FIXED_NOW_MS + 30,
            0,
            &|| true,
            "TCS",
            &mut [&mut qualified_ev],
        )
        .unwrap();
    assert_eq!(dup_report.signals_emitted, 0);
    assert_eq!(dup_report.tick_outcome.orders_submitted, 0);
    assert!(dup_report
        .abstentions
        .iter()
        .any(|(id, r)| id == "pt20.alpha" && *r == StrategyAbstentionReason::DuplicateSignal));

    // Stale timestamp triggers StaleData abstention without calling evaluators.
    let stale_report = svc
        .autonomous_paper_tick(
            FIXED_NOW_MS + 60_000,
            0,
            &|| true,
            "TCS",
            &mut [&mut qualified_ev],
        )
        .unwrap();
    assert_eq!(stale_report.evaluated_count, 0);
    assert_eq!(stale_report.signals_emitted, 0);
    assert_eq!(qualified_ev.calls, 2);
    assert!(stale_report
        .abstentions
        .iter()
        .any(|(_, r)| *r == StrategyAbstentionReason::StaleData));

    // Emergency lock blocks autonomous scheduling without calling evaluators.
    svc.handle_command(ControlCommand::EngageEmergencyLock, FIXED_NOW_MS + 60_010)
        .unwrap();
    let emg_report = svc
        .autonomous_paper_tick(
            FIXED_NOW_MS + 60_020,
            0,
            &|| true,
            "TCS",
            &mut [&mut qualified_ev],
        )
        .unwrap();
    assert_eq!(emg_report.evaluated_count, 0);
    assert_eq!(emg_report.tick_outcome.orders_submitted, 0);
    assert!(emg_report
        .abstentions
        .iter()
        .any(|(_, r)| *r == StrategyAbstentionReason::EmergencyLocked));

    drop(svc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pt20_autonomous_scheduler_checks_suspend_before_evaluating_fresh_data() {
    let dir = make_test_dir("autonomous-suspend");
    let capital = parse_virtual_capital("1000000.00").unwrap();
    write_qualified_projection(&dir, "pt20.alpha", "1.0.0", TEST_CANDIDATE_SHA);
    let mut svc = ControlService::open(make_config(&dir, capital)).unwrap();
    svc.supervisor_tick(FIXED_NOW_MS - 20_000, 0, &|| true, &[])
        .unwrap();
    let generation = start_ready_feed(&mut svc, FIXED_NOW_MS);
    svc.supervisor_start(FIXED_NOW_MS, &|| true, true).unwrap();
    let signal = qualified_signal("pt20.alpha", "1.0.0", "wake", 1);
    let mut evaluator = TestEvaluator {
        identity: signal.identity.clone(),
        decision: Some(PaperStrategyDecision::Signal(signal)),
        calls: 0,
    };

    let report = svc
        .autonomous_paper_tick(
            FIXED_NOW_MS + 20,
            0,
            &|| true,
            "TCS",
            &mut [&mut evaluator],
        )
        .unwrap();

    assert_eq!(
        report.tick_outcome.feed_status,
        FeedStatus::BookReady { generation }
    );
    assert_eq!(report.tick_outcome.session_status, SessionStatus::Paused);
    assert!(report.tick_outcome.auto_paused);
    assert_eq!(report.evaluated_count, 0);
    assert_eq!(evaluator.calls, 0);
    assert_eq!(report.signals_emitted, 0);
    assert!(report.abstentions.contains(&(
        "pt20.alpha".into(),
        StrategyAbstentionReason::ReauthRequired,
    )));
    assert!(svc.order_manager().orders_sorted().is_empty());
    drop(svc);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pt20_unverified_statutory_fee_registry_fails_closed_never_zero() {
    let registry = ChargeRuleRegistry::new();
    let res = registry.evaluate_single(&ChargeQuery {
        exchange: ChargeExchange::Nse,
        segment: ChargeSegment::EquityCash,
        instrument_class: InstrumentClass::EquityIntraday,
        side: Side::Sell,
        charge_type: "stt".into(),
        trade_date: EffectiveDate::new(2026, 12, 29).unwrap(),
        turnover: Some(Money(100_000_00)),
        quantity: Some(Qty(100)),
        option_premium: None,
        unit_count: None,
        instrument_groups: vec![],
    });
    match res {
        core_types::fees::ChargeEvaluationResult::Unverified { code, .. } => {
            assert_eq!(code, FEE_MODEL_UNVERIFIED);
        }
        other => panic!("expected FEE_MODEL_UNVERIFIED, got {other:?}"),
    }
}
