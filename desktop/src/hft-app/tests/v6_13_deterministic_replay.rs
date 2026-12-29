//! V6-13 end-to-end deterministic replay, duplicate-liquidity prevention,
//! feed-fault fail-closed suite, durable emergency halt, Goldfish B-4
//! (authorized-but-stale resume rejected), and N-3 (reduce-only buy rejected).

use core_types::{Price, Qty, Side};
use hft_app::auth::AuthError;
use hft_app::{
    AppConfig, AppError, ControlCommand, ControlResponse, ControlService, FeedTransportEvent,
    PaperOrderIntent, ReplayCommand, ReplayRegistration, SessionStatus,
};
use market_data::replay::ReplaySessionWindow;
use market_data::{
    DatasetProvenance, FeedAction, FeedStatus, HistoricalIngestor, IngestOptions, InstrumentId,
    MarketDataConfig, MarketDataPort, MockMarketDataAdapter, Normalizer, OutOfOrderPolicy,
    PortConnectionState, PortError, PortNormalizerBridge, PriceLevelInput, RawInstrumentMetadata,
    RawSnapshot, SourceClass, SourceEvent, StorageQuota, StreamId, TimestampDomain,
};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "tide-v6-13-app-{label}-{}-{nanos}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn setup_service(label: &str) -> (PathBuf, AppConfig, ControlService) {
    let dir = temp_dir(label);
    let config = AppConfig {
        data_dir: dir.display().to_string(),
        journal_path: dir.join("journal.sqlite").display().to_string(),
        emergency_lock_path: dir.join("emergency.lock").display().to_string(),
        ..AppConfig::default()
    };
    let svc = ControlService::open(config.clone()).unwrap();
    (dir, config, svc)
}

fn instrument_meta(symbol: &str) -> RawInstrumentMetadata {
    RawInstrumentMetadata {
        instrument_id: InstrumentId::new(symbol).unwrap(),
        source_class: SourceClass::Synthetic,
        tick_size_paise: 1,
        lot_size_shares: 1,
        lower_circuit_paise: None,
        upper_circuit_paise: None,
        valid_from_ms: 0,
        valid_until_ms: None,
    }
}

fn snapshot(stream_id: &str, symbol: &str, seq: Option<u64>, ts_ms: u64, bid: i64, ask: i64) -> SourceEvent {
    SourceEvent::Snapshot(RawSnapshot {
        stream_id: StreamId::new(stream_id).unwrap(),
        instrument_id: InstrumentId::new(symbol).unwrap(),
        source_class: SourceClass::Synthetic,
        sequence: seq,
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
                stream_id: "fake-feed".into(),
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
            metadata: instrument_meta("TCS"),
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
            events: vec![snapshot("fake-feed", "TCS", Some(1), now_ms, 100_00, 101_00)],
        },
        now_ms,
    )
    .unwrap();
    assert_eq!(svc.feed_status(), FeedStatus::BookReady { generation });
    generation
}

// Note: ControlService has no order-entry command during Idle replay;
// financial cohort causality is verified in oms::tests::v6_13_replay_acceptance.
#[test]
fn end_to_end_csv_replay_two_clean_runs_match_and_causality_holds() {
    let run = |label: &str, csv_bytes: &[u8]| {
        let (dir, _cfg, mut svc) = setup_service(label);
        let tape = dir.join("tape.csv");
        std::fs::write(&tape, csv_bytes).unwrap();
        let sha = format!("{:x}", Sha256::digest(csv_bytes));
        let reg = ReplayRegistration {
            path: tape,
            expected_sha256: sha,
            stream_id: StreamId::new("fixture").unwrap(),
            instrument: instrument_meta("TCS"),
            session: ReplaySessionWindow {
                calendar_version: "nse-replay-test-v1".into(),
                open_ms: 100,
                entry_cutoff_ms: 900,
                close_ms: 2_000,
                verified_open_session: true,
            },
            max_gap_ms: 500,
        };
        svc.handle_command_now(ControlCommand::Replay(ReplayCommand::Load(Box::new(reg))))
            .unwrap();
        svc.handle_command_now(ControlCommand::Replay(ReplayCommand::SetPaperMatching(true)))
            .unwrap();

        let ControlResponse::Replay(Some(v1)) = svc
            .handle_command_now(ControlCommand::Replay(ReplayCommand::Step))
            .unwrap()
        else {
            panic!("expected replay view after step 1");
        };
        let ControlResponse::Snapshot(s1) = svc
            .handle_command_now(ControlCommand::ReadAccountSnapshot)
            .unwrap()
        else {
            panic!("expected snapshot after step 1");
        };
        let ControlResponse::Replay(Some(v2)) = svc
            .handle_command_now(ControlCommand::Replay(ReplayCommand::Step))
            .unwrap()
        else {
            panic!("expected replay view after step 2");
        };
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
        (
            (v1.frames_applied, v1.clock_ms, v1.gaps, v1.session_status, s1.cash_balance, s1.reserved_funds),
            (v2.frames_applied, v2.clock_ms, v2.gaps, v2.session_status),
        )
    };

    let base_csv = b"now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n100,95,10000,10010,5,5\n400,395,10020,10030,5,5\n";
    let future_mutated_csv = b"now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n100,95,10000,10010,5,5\n1200,1195,10500,10510,50,50\n";

    let (r1_s1, r1_s2) = run("csv-clean-1", base_csv);
    let (r2_s1, r2_s2) = run("csv-clean-2", base_csv);
    assert_eq!(r1_s1, r2_s1);
    assert_eq!(r1_s2, r2_s2);

    // Mutating future rows (cohort 2) leaves cohort 1 state 100% identical.
    let (mut_s1, mut_s2) = run("csv-causal-mut", future_mutated_csv);
    assert_eq!(r1_s1, mut_s1);
    assert_ne!(r1_s2, mut_s2);
}

#[test]
fn duplicate_events_aa_and_aba_do_not_fabricate_liquidity() {
    let quota = StorageQuota::new(64 * 1024, 1_000, 8).unwrap();
    let ingestor = HistoricalIngestor::new(quota);
    let session = ReplaySessionWindow {
        calendar_version: "dedup-test-v1".into(),
        open_ms: 1_000,
        entry_cutoff_ms: 5_000,
        close_ms: 10_000,
        verified_open_session: true,
    };
    let make_opts = |id: &str, order: OutOfOrderPolicy| IngestOptions {
        dataset_id: id.into(),
        dataset_version: 1,
        instrument_id: InstrumentId::new("SYNTH-1").unwrap(),
        stream_id: StreamId::new("hist-dedup").unwrap(),
        provenance: DatasetProvenance::new(
            "synth-fixture",
            SourceClass::HistoricalLocal,
            1_000,
            "local-research",
        )
        .unwrap(),
        session: session.clone(),
        max_gap_ms: 5_000,
        timestamp_domain: TimestampDomain::RelativeSyntheticMs,
        out_of_order: order,
        expected_raw_sha256: None,
    };

    // Consecutive duplicate A, A -> only 1 row survives.
    let aa = concat!(
        "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n",
        "1000,990,10000,10010,5,5\n",
        "1000,990,10000,10010,5,5\n",
    );
    let ds_aa = ingestor
        .ingest_csv_bytes(aa.as_bytes(), make_opts("aa", OutOfOrderPolicy::Reject))
        .unwrap();
    assert_eq!(ds_aa.manifest.raw_row_count, 2);
    assert_eq!(ds_aa.manifest.deduplicated_row_count, 1);
    assert_eq!(ds_aa.manifest.duplicate_count, 1);

    // Non-consecutive duplicate A, B, A -> Reject fails closed on regression;
    // DeterministicSort stably orders and deduplicates to 2 novel rows.
    let aba = concat!(
        "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n",
        "1000,990,10000,10010,5,5\n",
        "1100,1090,10005,10015,5,5\n",
        "1000,990,10000,10010,5,5\n",
    );
    assert!(ingestor
        .ingest_csv_bytes(aba.as_bytes(), make_opts("aba-rej", OutOfOrderPolicy::Reject))
        .is_err());
    let ds_aba = ingestor
        .ingest_csv_bytes(
            aba.as_bytes(),
            make_opts("aba-sort", OutOfOrderPolicy::DeterministicSort),
        )
        .unwrap();
    assert_eq!(ds_aba.manifest.raw_row_count, 3);
    assert_eq!(ds_aba.manifest.deduplicated_row_count, 2);
    assert_eq!(ds_aba.manifest.duplicate_count, 1);

    // Equal prices at distinct timestamps are genuine novel events, not duplicates.
    let same_price_novel = concat!(
        "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n",
        "1000,990,10000,10010,5,5\n",
        "1100,1090,10000,10010,5,5\n",
    );
    let ds_same_price = ingestor
        .ingest_csv_bytes(
            same_price_novel.as_bytes(),
            make_opts("same-price-novel", OutOfOrderPolicy::Reject),
        )
        .unwrap();
    assert_eq!(ds_same_price.manifest.raw_row_count, 2);
    assert_eq!(ds_same_price.manifest.deduplicated_row_count, 2);
    assert_eq!(ds_same_price.manifest.duplicate_count, 0);
}

#[test]
fn feed_fault_suite_stale_future_crossed_gap_disconnect_reconnect_queue_saturation() {
    let adapter = MockMarketDataAdapter::new("mock-feed", SourceClass::Synthetic, 2).unwrap();
    let normalizer = Normalizer::new(MarketDataConfig::new(5_000).unwrap());
    let mut bridge = PortNormalizerBridge::new(adapter, normalizer);
    bridge.port_mut().connect().unwrap();
    bridge
        .port_mut()
        .subscribe(InstrumentId::new("TCS").unwrap())
        .unwrap();
    assert_eq!(bridge.port().connection_state(), PortConnectionState::Connected);

    // Valid baseline snapshot establishes usable mark.
    bridge
        .port_mut()
        .enqueue_event(snapshot("mock", "TCS", Some(1), 10_000, 100_00, 100_10))
        .unwrap();
    assert!(bridge.step(10_000).unwrap().unwrap().usable_mark_available);
    assert!(bridge.risk_snapshot_at("mock", "TCS", 10_000).is_some());

    // Bounded queue saturation returns QueueFull.
    bridge
        .port_mut()
        .enqueue_event(snapshot("mock", "TCS", Some(2), 10_100, 100_00, 100_10))
        .unwrap();
    bridge
        .port_mut()
        .enqueue_event(snapshot("mock", "TCS", Some(3), 10_200, 100_00, 100_10))
        .unwrap();
    let full_err = bridge
        .port_mut()
        .enqueue_event(snapshot("mock", "TCS", Some(4), 10_300, 100_00, 100_10))
        .unwrap_err();
    assert!(matches!(full_err, PortError::QueueFull { .. }));
    let _ = bridge.step(10_100).unwrap();
    let _ = bridge.step(10_200).unwrap();

    // Stale quote rejected and resets usable mark.
    bridge
        .port_mut()
        .enqueue_event(snapshot("mock", "TCS", Some(5), 1_000, 100_00, 100_10))
        .unwrap();
    assert!(matches!(bridge.step(20_000), Err(PortError::Normalization(_))));
    assert!(bridge.risk_snapshot_at("mock", "TCS", 20_000).is_none());

    // Re-establish valid mark before future-skewed timestamp fault so it cannot pass trivially.
    bridge
        .port_mut()
        .enqueue_event(snapshot("mock", "TCS", Some(6), 20_000, 100_00, 100_10))
        .unwrap();
    assert!(bridge.step(20_000).unwrap().unwrap().usable_mark_available);
    assert!(bridge.risk_snapshot_at("mock", "TCS", 20_000).is_some());

    // Future-skewed timestamp rejected fail-closed and clears usable mark.
    bridge
        .port_mut()
        .enqueue_event(snapshot("mock", "TCS", Some(7), 90_000, 100_00, 100_10))
        .unwrap();
    assert!(matches!(bridge.step(20_000), Err(PortError::Normalization(_))));
    assert!(bridge.risk_snapshot_at("mock", "TCS", 20_000).is_none());

    // Re-establish valid mark before crossed-book fault so it cannot pass trivially.
    bridge
        .port_mut()
        .enqueue_event(snapshot("mock", "TCS", Some(8), 20_050, 100_00, 100_10))
        .unwrap();
    assert!(bridge.step(20_050).unwrap().unwrap().usable_mark_available);
    assert!(bridge.risk_snapshot_at("mock", "TCS", 20_050).is_some());

    // Crossed book (bid >= ask) rejected fail-closed and clears usable mark.
    bridge
        .port_mut()
        .enqueue_event(snapshot("mock", "TCS", Some(9), 20_050, 101_00, 100_00))
        .unwrap();
    assert!(matches!(bridge.step(20_050), Err(PortError::Normalization(_))));
    assert!(bridge.risk_snapshot_at("mock", "TCS", 20_050).is_none());

    // Disconnect -> reconnect clears cached state until a fresh snapshot arrives.
    bridge
        .port_mut()
        .enqueue_event(snapshot("mock", "TCS", Some(10), 20_100, 100_00, 100_10))
        .unwrap();
    assert!(bridge.step(20_100).unwrap().unwrap().usable_mark_available);
    bridge.port_mut().inject_disconnect("dropped", 20_200);
    assert!(matches!(bridge.step(20_200), Err(PortError::Disconnected)));
    assert!(bridge.risk_snapshot_at("mock", "TCS", 20_200).is_none());

    bridge.port_mut().inject_reconnect(20_300);
    assert!(bridge.step(20_300).unwrap().is_none());
    // Still no usable mark after reconnect until a fresh snapshot arrives.
    assert!(bridge.risk_snapshot_at("mock", "TCS", 20_300).is_none());
    bridge
        .port_mut()
        .enqueue_event(snapshot("mock", "TCS", Some(11), 20_400, 100_00, 100_10))
        .unwrap();
    assert!(bridge.step(20_400).unwrap().unwrap().usable_mark_available);
    assert!(bridge.risk_snapshot_at("mock", "TCS", 20_400).is_some());

    // Replay tape gap detection increments gap counter (ControlService has no
    // order-entry command during Idle replay; OMS gap-suppression with resting
    // orders is verified in oms::tests::v6_13_replay_acceptance).
    let (dir, _cfg, mut svc) = setup_service("gap-fault");
    let gap_csv = b"now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n100,95,10000,10010,5,5\n1500,1495,10020,10030,5,5\n";
    let tape = dir.join("gap.csv");
    std::fs::write(&tape, gap_csv).unwrap();
    let reg = ReplayRegistration {
        path: tape,
        expected_sha256: format!("{:x}", Sha256::digest(gap_csv)),
        stream_id: StreamId::new("fixture").unwrap(),
        instrument: instrument_meta("TCS"),
        session: ReplaySessionWindow {
            calendar_version: "gap-test-v1".into(),
            open_ms: 100,
            entry_cutoff_ms: 1_900,
            close_ms: 2_000,
            verified_open_session: true,
        },
        max_gap_ms: 500,
    };
    start_ready_feed(&mut svc, 1_000);
    assert!(matches!(
        svc.handle_command(ControlCommand::Replay(ReplayCommand::Load(Box::new(reg.clone()))), 1_000),
        Err(AppError::InvalidTransition(ref message)) if message.contains("stop the market feed")
    ));
    svc.handle_command(ControlCommand::StopMarketFeed, 1_000).unwrap();
    svc.handle_command_now(ControlCommand::Replay(ReplayCommand::Load(Box::new(reg))))
        .unwrap();
    svc.handle_command_now(ControlCommand::Replay(ReplayCommand::SetPaperMatching(true)))
        .unwrap();
    let _ = svc
        .handle_command_now(ControlCommand::Replay(ReplayCommand::Step))
        .unwrap();
    let ControlResponse::Replay(Some(after_gap)) = svc
        .handle_command_now(ControlCommand::Replay(ReplayCommand::Step))
        .unwrap()
    else {
        panic!("expected replay view after gap step");
    };
    assert_eq!(after_gap.gaps, 1);
    drop(svc);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn durable_emergency_halt_across_restart_unauthorized_resume_b4_and_n3() {
    let (dir, config, mut svc) = setup_service("halt-b4-n3");
    let gen1 = start_ready_feed(&mut svc, 1_000);
    svc.supervisor_start(1_000, &|| true, true).unwrap();

    // N-3 closure: reduce_only Buy intent MUST be rejected explicitly, not submitted as entry.
    let bad_reduce_only_buy = PaperOrderIntent {
        idempotency_key: "n3-ro-buy".into(),
        symbol: "TCS".into(),
        side: Side::Buy,
        price: Price(100_00),
        qty: Qty(1),
        reduce_only: true,
    };
    let n3_err = svc
        .supervisor_tick(1_050, 0, &|| true, &[bad_reduce_only_buy])
        .unwrap_err();
    assert!(
        matches!(n3_err, AppError::InvalidTransition(ref msg) if msg.contains("reduce-only")),
        "unexpected N-3 error: {n3_err:?}"
    );
    let ControlResponse::Snapshot(after_n3) = svc
        .handle_command_now(ControlCommand::ReadAccountSnapshot)
        .unwrap()
    else {
        panic!("expected snapshot after N-3 rejection");
    };
    assert_eq!(after_n3.reserved_funds, Some(core_types::Money::ZERO));
    assert!(after_n3.positions.is_empty());

    // Push past stale threshold -> auto-pauses.
    let stale_tick = svc.supervisor_tick(10_000, 0, &|| true, &[]).unwrap();
    assert!(stale_tick.auto_paused);
    assert_eq!(stale_tick.session_status, SessionStatus::Paused);

    // Unauthorized resume rejected specifically with AuthError::Failed.
    let unauth_err = svc.supervisor_resume(10_100, &|| false, true).unwrap_err();
    assert!(
        matches!(unauth_err, AppError::Auth(AuthError::Failed)),
        "unexpected unauth error: {unauth_err:?}"
    );

    // B-4 closure: authorized resume while feed is STILL stale must still fail closed.
    let stale_err = svc.supervisor_resume(10_200, &|| true, true).unwrap_err();
    assert!(
        matches!(stale_err, AppError::InvalidTransition(ref msg) if msg.contains("not ready or stale")),
        "unexpected B-4 stale error: {stale_err:?}"
    );

    // Recover feed cleanly after Waiting backoff (10_000 -> 11_000) before resuming at 12_000.
    let ControlResponse::MarketFeed {
        action: FeedAction::Authorize { generation: gen2 },
        ..
    } = svc
        .handle_command(ControlCommand::PollMarketFeed { jitter_ms: 0 }, 12_000)
        .unwrap()
    else {
        panic!("expected FeedAction::Authorize on feed recovery");
    };
    assert!(gen2 > gen1, "expected incremented feed generation after stale reset");
    svc.handle_command(
        ControlCommand::MarketFeedTransportEvent {
            generation: gen2,
            event: FeedTransportEvent::Connected,
            jitter_ms: 0,
        },
        12_000,
    )
    .unwrap();
    svc.handle_command(
        ControlCommand::MarketFeedTransportEvent {
            generation: gen2,
            event: FeedTransportEvent::MarketEligible(true),
            jitter_ms: 0,
        },
        12_000,
    )
    .unwrap();
    svc.handle_command(
        ControlCommand::ApplyMarketFeedEvents {
            generation: gen2,
            events: vec![snapshot("fake-feed", "TCS", Some(2), 12_000, 100_00, 101_00)],
        },
        12_000,
    )
    .unwrap();
    assert_eq!(svc.feed_status(), FeedStatus::BookReady { generation: gen2 });
    svc.supervisor_resume(12_000, &|| true, true).unwrap();

    // Engage emergency halt -> persists durably across restart.
    svc.handle_command(ControlCommand::EngageEmergencyLock, 12_100)
        .unwrap();
    drop(svc);

    let mut reopened = ControlService::open(config).unwrap();
    let ControlResponse::Snapshot(snap) = reopened
        .handle_command_now(ControlCommand::ReadAccountSnapshot)
        .unwrap()
    else {
        panic!("expected recovered snapshot");
    };
    assert!(snap.emergency_lock);
    // require_supervisor_readiness checks emergency_clear before session Paused state.
    let lock_err = reopened.supervisor_resume(12_200, &|| true, false).unwrap_err();
    assert!(
        matches!(lock_err, AppError::EmergencyLock),
        "unexpected reopened lock error: {lock_err:?}"
    );

    drop(reopened);
    let _ = std::fs::remove_dir_all(dir);
}
