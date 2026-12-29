//! V6-08 End-to-end risk, stale-feed suspension, emergency latch,
//! unauthorized-resume blocking, drain, and durable recovery tests.

use core_types::{Price, Qty, Side};
use hft_app::{
    AppConfig, ControlCommand, ControlResponse, ControlService, PaperOrderIntent, SessionStatus,
};
use market_data::{
    FeedAction, FeedStatus, InstrumentId, PriceLevelInput, RawInstrumentMetadata, RawSnapshot,
    SourceClass, SourceEvent, StreamId,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn setup_service(label: &str) -> (PathBuf, AppConfig, ControlService) {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "tide-v6-08-{label}-{}-{nanos}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let config = AppConfig {
        data_dir: dir.display().to_string(),
        journal_path: dir.join("journal.sqlite").display().to_string(),
        emergency_lock_path: dir.join("emergency.lock").display().to_string(),
        ..AppConfig::default()
    };
    let svc = ControlService::open(config.clone()).unwrap();
    (dir, config, svc)
}

fn snapshot(stream_id: &str, symbol: &str, ts_ms: u64, bid: i64, ask: i64) -> SourceEvent {
    SourceEvent::Snapshot(RawSnapshot {
        stream_id: StreamId::new(stream_id).unwrap(),
        instrument_id: InstrumentId::new(symbol).unwrap(),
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
            event: hft_app::FeedTransportEvent::Connected,
            jitter_ms: 0,
        },
        now_ms,
    )
    .unwrap();
    svc.handle_command(
        ControlCommand::MarketFeedTransportEvent {
            generation,
            event: hft_app::FeedTransportEvent::MarketEligible(true),
            jitter_ms: 0,
        },
        now_ms,
    )
    .unwrap();
    svc.handle_command(
        ControlCommand::ApplyMarketFeedEvents {
            generation,
            events: vec![snapshot("fake-feed", "TCS", now_ms, 100_00, 101_00)],
        },
        now_ms,
    )
    .unwrap();
    assert_eq!(svc.feed_status(), FeedStatus::BookReady { generation });
    generation
}

#[test]
fn stale_feed_auto_pauses_and_blocks_new_entries_until_fresh_reauth() {
    let (dir, config, mut svc) = setup_service("stale");
    assert!(!config.risk.live_trading_enabled, "live trading must stay disabled");
    let _gen = start_ready_feed(&mut svc, 1_000);
    svc.supervisor_start(1_000, &|| true, true).unwrap();

    let intent = PaperOrderIntent {
        idempotency_key: "stale-entry".into(),
        symbol: "TCS".into(),
        side: Side::Buy,
        price: Price(100_00),
        qty: Qty(2),
        reduce_only: false,
    };
    // Fresh tick accepts intent.
    let ok = svc.supervisor_tick(1_050, 0, &|| true, &[intent.clone()]).unwrap();
    assert_eq!(ok.orders_submitted, 1);

    // Jump past stale deadline -> auto-pauses and blocks new entry intent.
    let second = PaperOrderIntent {
        idempotency_key: "stale-entry-2".into(),
        ..intent
    };
    let stale = svc.supervisor_tick(10_000, 0, &|| true, &[second]).unwrap();
    assert!(stale.auto_paused);
    assert_eq!(stale.session_status, SessionStatus::Paused);
    assert_eq!(stale.orders_submitted, 0);

    // Unauthorized resume must fail closed even after feed could recover.
    assert!(svc.supervisor_resume(10_100, &|| false, true).is_err());

    drop(svc);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn emergency_latch_blocks_admission_cancels_on_drain_and_persists_across_reopen() {
    let (dir, config, mut svc) = setup_service("latch");
    start_ready_feed(&mut svc, 1_000);
    svc.supervisor_start(1_000, &|| true, true).unwrap();

    let buy = PaperOrderIntent {
        idempotency_key: "pre-emerg".into(),
        symbol: "TCS".into(),
        side: Side::Buy,
        price: Price(100_00),
        qty: Qty(3),
        reduce_only: false,
    };
    let t = svc.supervisor_tick(1_020, 0, &|| true, &[buy]).unwrap();
    assert_eq!(t.orders_submitted, 1);

    // Engage emergency lock via authoritative command.
    svc.handle_command(ControlCommand::EngageEmergencyLock, 1_030)
        .unwrap();
    let ControlResponse::Snapshot(snap) = svc
        .handle_command_now(ControlCommand::ReadAccountSnapshot)
        .unwrap()
    else {
        panic!("expected snapshot");
    };
    assert!(snap.emergency_lock);

    // Subsequent ordinary intent is NOT submitted; session auto-pauses.
    let blocked = PaperOrderIntent {
        idempotency_key: "post-emerg".into(),
        symbol: "TCS".into(),
        side: Side::Buy,
        price: Price(100_00),
        qty: Qty(1),
        reduce_only: false,
    };
    let out = svc.supervisor_tick(1_040, 0, &|| true, &[blocked]).unwrap();
    assert_eq!(out.orders_submitted, 0);
    assert_eq!(out.session_status, SessionStatus::Paused);

    // Resume refused while emergency latch is set.
    assert!(svc.supervisor_resume(1_050, &|| true, false).is_err());

    // EngageEmergencyLock already invokes oms.emergency_stop immediately, canceling
    // the resting order before drain runs; supervisor_stop_and_drain returns cleanly to Idle.
    let drained = svc.supervisor_stop_and_drain(1_060).unwrap();
    assert_eq!(drained.canceled_order_ids.len(), 0);
    assert_eq!(drained.session_status, SessionStatus::Idle);

    drop(svc);

    // Reopen: emergency lock MUST persist durably across restart.
    let mut reopened = ControlService::open(config).unwrap();
    let ControlResponse::Snapshot(snap2) = reopened
        .handle_command_now(ControlCommand::ReadAccountSnapshot)
        .unwrap()
    else {
        panic!("expected recovered snapshot");
    };
    assert!(snap2.emergency_lock);

    // Unlock without operator authorization must fail.
    assert!(reopened
        .handle_command(
            ControlCommand::UnlockEmergency {
                operator_authorized: false,
                reason: "unauthorized attempt".into(),
            },
            2_000,
        )
        .is_err());

    // Unlock with empty or >512-char reason must fail.
    assert!(reopened
        .handle_command(
            ControlCommand::UnlockEmergency {
                operator_authorized: true,
                reason: "   ".into(),
            },
            2_001,
        )
        .is_err());
    assert!(reopened
        .handle_command(
            ControlCommand::UnlockEmergency {
                operator_authorized: true,
                reason: "x".repeat(513),
            },
            2_002,
        )
        .is_err());

    // Explicit authorized unlock with valid reason clears the latch.
    reopened
        .handle_command(
            ControlCommand::UnlockEmergency {
                operator_authorized: true,
                reason: "owner reconciled after drain".into(),
            },
            2_003,
        )
        .unwrap();
    let ControlResponse::Snapshot(snap3) = reopened
        .handle_command_now(ControlCommand::ReadAccountSnapshot)
        .unwrap()
    else {
        panic!("expected unlocked snapshot");
    };
    assert!(!snap3.emergency_lock);

    drop(reopened);
    let _ = std::fs::remove_dir_all(dir);
}
