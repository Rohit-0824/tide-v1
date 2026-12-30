//! Shared contract tests for provider-neutral [`MarketDataPort`] adapters
//! (`FixtureMarketDataAdapter` and `MockMarketDataAdapter`).

use market_data::{
    AppliedKind, FixtureMarketDataAdapter, InstrumentId, MarketDataConfig, MarketDataError,
    MarketDataPort, MockMarketDataAdapter, Normalizer, PortConnectionState, PortEnvelope,
    PortError, PortNormalizerBridge, PriceLevelInput, ProviderIdentity, RawDelta, RawSnapshot,
    RawTrade, SourceClass, SourceEvent, StreamId, StreamStateView, MAX_PORT_QUEUE_CAPACITY,
};

fn level(price_paise: i64, qty_shares: i64) -> PriceLevelInput {
    PriceLevelInput {
        price_paise,
        qty_shares,
    }
}

fn snapshot(
    stream: &str,
    instrument: &str,
    source_class: SourceClass,
    seq: u64,
    ts_ms: u64,
    bid: (i64, i64),
    ask: (i64, i64),
) -> SourceEvent {
    SourceEvent::Snapshot(RawSnapshot {
        stream_id: StreamId::new(stream).unwrap(),
        instrument_id: InstrumentId::new(instrument).unwrap(),
        source_class,
        sequence: Some(seq),
        source_time_ms: ts_ms,
        bids: vec![level(bid.0, bid.1)],
        asks: vec![level(ask.0, ask.1)],
        last_trade: None,
    })
}

fn delta(
    stream: &str,
    instrument: &str,
    source_class: SourceClass,
    seq: u64,
    ts_ms: u64,
    bids: Vec<PriceLevelInput>,
    asks: Vec<PriceLevelInput>,
) -> SourceEvent {
    SourceEvent::Delta(RawDelta {
        stream_id: StreamId::new(stream).unwrap(),
        instrument_id: InstrumentId::new(instrument).unwrap(),
        source_class,
        sequence: Some(seq),
        source_time_ms: ts_ms,
        bids,
        asks,
    })
}

fn trade(
    stream: &str,
    instrument: &str,
    source_class: SourceClass,
    seq: u64,
    ts_ms: u64,
    price_paise: i64,
    qty_shares: i64,
) -> SourceEvent {
    SourceEvent::Trade(RawTrade {
        stream_id: StreamId::new(stream).unwrap(),
        instrument_id: InstrumentId::new(instrument).unwrap(),
        source_class,
        sequence: Some(seq),
        source_time_ms: ts_ms,
        price_paise,
        qty_shares,
    })
}

fn assert_interchangeable_flow<P: MarketDataPort>(port: P, source_class: SourceClass) {
    assert!(port.identity().is_read_only());
    assert_eq!(port.connection_state(), PortConnectionState::Connected);
    let mut bridge = PortNormalizerBridge::new(
        port,
        Normalizer::new(MarketDataConfig::new(5_000).unwrap()),
    );

    let o1 = bridge.step(1_000).unwrap().unwrap();
    assert_eq!(o1.kind, AppliedKind::Snapshot);
    assert!(o1.usable_mark_available);

    let o2 = bridge.step(1_100).unwrap().unwrap();
    assert_eq!(o2.kind, AppliedKind::Delta);
    assert!(o2.usable_mark_available);

    let o3 = bridge.step(1_200).unwrap().unwrap();
    assert_eq!(o3.kind, AppliedKind::Trade);
    assert!(o3.usable_mark_available);

    let mark = bridge
        .risk_snapshot_at("s1", "INFY-EQ", 1_200)
        .expect("fresh mark should be available");
    assert_eq!(mark.source_class(), source_class);
    assert_eq!(mark.bid().map(|p| p.0), Some(150_10));
    assert_eq!(mark.ask().map(|p| p.0), Some(150_30));
    assert!(bridge.port().health().is_healthy());
    assert_eq!(
        bridge.port().health().last_event_source_time_ms,
        Some(1_200)
    );
    assert_eq!(bridge.port().subscriptions().len(), 1);
    assert!(bridge.step(1_300).unwrap().is_none());
}

#[test]
fn identity_is_read_only_and_rejects_unknown_source() {
    assert_eq!(
        ProviderIdentity::new("", SourceClass::Synthetic),
        Err(PortError::InvalidProviderId)
    );
    assert_eq!(
        ProviderIdentity::new("bad id!", SourceClass::Synthetic),
        Err(PortError::InvalidProviderId)
    );
    assert_eq!(
        ProviderIdentity::new("unknown-feed", SourceClass::UnknownSource),
        Err(PortError::UnknownSourceRejected)
    );
    let id = ProviderIdentity::new("fixture-nse-1", SourceClass::HistoricalLocal).unwrap();
    assert!(id.is_read_only());
    assert_eq!(id.provider_id(), "fixture-nse-1");
    assert_eq!(id.source_class(), SourceClass::HistoricalLocal);
    assert_eq!(
        FixtureMarketDataAdapter::new("x", SourceClass::Synthetic, 0).unwrap_err(),
        PortError::InvalidQueueCapacity {
            capacity: 0,
            limit: MAX_PORT_QUEUE_CAPACITY,
        }
    );
    assert_eq!(
        MockMarketDataAdapter::new("x", SourceClass::Synthetic, MAX_PORT_QUEUE_CAPACITY + 1)
            .unwrap_err(),
        PortError::InvalidQueueCapacity {
            capacity: MAX_PORT_QUEUE_CAPACITY + 1,
            limit: MAX_PORT_QUEUE_CAPACITY,
        }
    );
}

#[test]
fn fixture_and_mock_adapters_are_interchangeable_for_quotes_trades_and_depth() {
    let inst = InstrumentId::new("INFY-EQ").unwrap();

    let mut fixture =
        FixtureMarketDataAdapter::new("fixture-1", SourceClass::HistoricalLocal, 16).unwrap();
    fixture.connect().unwrap();
    fixture.subscribe(inst.clone()).unwrap();
    fixture
        .push_event(snapshot(
            "s1",
            "INFY-EQ",
            SourceClass::HistoricalLocal,
            1,
            1_000,
            (150_00, 100),
            (150_30, 120),
        ))
        .unwrap();
    fixture
        .push_event(delta(
            "s1",
            "INFY-EQ",
            SourceClass::HistoricalLocal,
            2,
            1_100,
            vec![level(150_10, 80)],
            vec![],
        ))
        .unwrap();
    fixture
        .push_event(trade(
            "s1",
            "INFY-EQ",
            SourceClass::HistoricalLocal,
            3,
            1_200,
            150_20,
            25,
        ))
        .unwrap();
    assert_interchangeable_flow(fixture, SourceClass::HistoricalLocal);

    let mut mock = MockMarketDataAdapter::new("mock-1", SourceClass::Synthetic, 16).unwrap();
    mock.connect().unwrap();
    mock.subscribe(inst).unwrap();
    mock.enqueue_event(snapshot(
        "s1",
        "INFY-EQ",
        SourceClass::Synthetic,
        1,
        1_000,
        (150_00, 100),
        (150_30, 120),
    ))
    .unwrap();
    mock.enqueue_event(delta(
        "s1",
        "INFY-EQ",
        SourceClass::Synthetic,
        2,
        1_100,
        vec![level(150_10, 80)],
        vec![],
    ))
    .unwrap();
    mock.enqueue_event(trade(
        "s1",
        "INFY-EQ",
        SourceClass::Synthetic,
        3,
        1_200,
        150_20,
        25,
    ))
    .unwrap();
    assert_interchangeable_flow(mock, SourceClass::Synthetic);
}

#[test]
fn bounded_queue_overflow_fails_explicitly_and_records_drop() {
    let inst = InstrumentId::new("TCS-EQ").unwrap();
    let mut fixture = FixtureMarketDataAdapter::new("fixture-q", SourceClass::Synthetic, 1).unwrap();
    fixture.connect().unwrap();
    fixture.subscribe(inst).unwrap();
    fixture
        .push_event(snapshot(
            "s1",
            "TCS-EQ",
            SourceClass::Synthetic,
            1,
            1_000,
            (3900_00, 10),
            (3901_00, 10),
        ))
        .unwrap();
    let err = fixture
        .push_event(trade(
            "s1",
            "TCS-EQ",
            SourceClass::Synthetic,
            2,
            1_100,
            3900_50,
            5,
        ))
        .unwrap_err();
    assert_eq!(err, PortError::QueueFull { capacity: 1 });
    assert_eq!(fixture.health().dropped_overflow, 1);
    assert!(!fixture.health().is_healthy());
}

#[test]
fn malformed_and_unknown_source_envelopes_fail_closed_and_reset_normalizer() {
    let inst = InstrumentId::new("RELIANCE-EQ").unwrap();
    let mut mock = MockMarketDataAdapter::new("mock-err", SourceClass::Synthetic, 8).unwrap();
    mock.connect().unwrap();
    mock.subscribe(inst.clone()).unwrap();
    mock.enqueue_event(snapshot(
        "s1",
        "RELIANCE-EQ",
        SourceClass::Synthetic,
        1,
        1_000,
        (2500_00, 50),
        (2501_00, 50),
    ))
    .unwrap();
    mock.inject_malformed(Some(inst.clone()), "corrupt frame crc", 1_100)
        .unwrap();
    // Bypass push_event provenance check via raw envelope to prove bridge defense-in-depth.
    mock.enqueue_envelope(PortEnvelope::Event(snapshot(
        "s1",
        "RELIANCE-EQ",
        SourceClass::UnknownSource,
        2,
        1_200,
        (2500_00, 50),
        (2501_00, 50),
    )))
    .unwrap();

    let mut bridge = PortNormalizerBridge::new(
        mock,
        Normalizer::new(MarketDataConfig::new(5_000).unwrap()),
    );
    assert!(bridge.step(1_000).unwrap().unwrap().usable_mark_available);
    assert!(bridge.risk_snapshot_at("s1", "RELIANCE-EQ", 1_000).is_some());

    let err = bridge.step(1_100).unwrap_err();
    assert_eq!(
        err,
        PortError::MalformedEvent {
            detail: "corrupt frame crc".to_owned(),
        }
    );
    assert!(bridge.risk_snapshot_at("s1", "RELIANCE-EQ", 1_100).is_none());
    assert_eq!(
        bridge.normalizer().stream_state("s1", "RELIANCE-EQ"),
        StreamStateView::InvalidatedReset
    );
    assert_eq!(bridge.port().health().malformed_count, 1);

    let err2 = bridge.step(1_200).unwrap_err();
    assert_eq!(err2, PortError::UnknownSourceRejected);
    assert!(bridge.risk_snapshot_at("s1", "RELIANCE-EQ", 1_200).is_none());
}

#[test]
fn disconnect_and_reconnect_invalidate_prior_marks_until_fresh_snapshot() {
    let inst = InstrumentId::new("HDFCBANK-EQ").unwrap();
    let mut mock = MockMarketDataAdapter::new("mock-rc", SourceClass::Synthetic, 8).unwrap();
    mock.connect().unwrap();
    mock.subscribe(inst).unwrap();
    mock.enqueue_event(snapshot(
        "s1",
        "HDFCBANK-EQ",
        SourceClass::Synthetic,
        1,
        1_000,
        (1600_00, 40),
        (1600_50, 40),
    ))
    .unwrap();

    let mut bridge = PortNormalizerBridge::new(
        mock,
        Normalizer::new(MarketDataConfig::new(5_000).unwrap()),
    );
    assert!(bridge.step(1_000).unwrap().unwrap().usable_mark_available);
    assert!(bridge.risk_snapshot_at("s1", "HDFCBANK-EQ", 1_000).is_some());

    bridge
        .port_mut()
        .enqueue_event(snapshot(
            "s1",
            "HDFCBANK-EQ",
            SourceClass::Synthetic,
            2,
            1_100,
            (1600_10, 40),
            (1600_60, 40),
        ))
        .unwrap();
    bridge.port_mut().inject_disconnect("network reset", 1_500);
    assert!(bridge.risk_snapshot_at("s1", "HDFCBANK-EQ", 1_500).is_none());
    assert_eq!(bridge.step(1_500).unwrap_err(), PortError::Disconnected);
    assert_eq!(
        bridge.normalizer().stream_state("s1", "HDFCBANK-EQ"),
        StreamStateView::InvalidatedReset
    );

    bridge.port_mut().inject_reconnect(2_000);
    assert!(bridge.step(2_000).unwrap().is_none());
    assert!(bridge.step(2_000).unwrap().is_none());
    assert!(bridge.risk_snapshot_at("s1", "HDFCBANK-EQ", 2_000).is_none());
    // Delta without fresh snapshot must be rejected after reconnect.
    bridge
        .port_mut()
        .enqueue_event(delta(
            "s1",
            "HDFCBANK-EQ",
            SourceClass::Synthetic,
            2,
            2_100,
            vec![level(1600_10, 40)],
            vec![],
        ))
        .unwrap();
    let err = bridge.step(2_100).unwrap_err();
    assert!(matches!(
        err,
        PortError::Normalization(MarketDataError::InvalidatedByReset { .. })
    ));
    assert!(bridge.risk_snapshot_at("s1", "HDFCBANK-EQ", 2_100).is_none());

    // Validated snapshot restores usable marks.
    bridge
        .port_mut()
        .enqueue_event(snapshot(
            "s1",
            "HDFCBANK-EQ",
            SourceClass::Synthetic,
            3,
            2_200,
            (1600_20, 40),
            (1600_60, 40),
        ))
        .unwrap();
    assert!(bridge.step(2_200).unwrap().unwrap().usable_mark_available);
    assert!(bridge.risk_snapshot_at("s1", "HDFCBANK-EQ", 2_200).is_some());
}

#[test]
fn reconnect_before_polling_keeps_cached_mark_unavailable() {
    let mut fixture = FixtureMarketDataAdapter::new("fixture-rc", SourceClass::Synthetic, 2).unwrap();
    fixture.connect().unwrap();
    fixture
        .subscribe(InstrumentId::new("HDFCBANK-EQ").unwrap())
        .unwrap();
    fixture
        .push_event(snapshot(
            "s1",
            "HDFCBANK-EQ",
            SourceClass::Synthetic,
            1,
            1_000,
            (1600_00, 40),
            (1600_50, 40),
        ))
        .unwrap();
    let mut bridge = PortNormalizerBridge::new(fixture, Normalizer::new(MarketDataConfig::default()));
    assert!(bridge.step(1_000).unwrap().unwrap().usable_mark_available);
    bridge.port_mut().disconnect("transport reset").unwrap();
    bridge.port_mut().connect().unwrap();
    assert!(bridge.risk_snapshot_at("s1", "HDFCBANK-EQ", 1_000).is_none());
    assert_eq!(bridge.step(1_000).unwrap_err(), PortError::Disconnected);
    assert!(bridge.step(1_000).unwrap().is_none());
    assert!(bridge.risk_snapshot_at("s1", "HDFCBANK-EQ", 1_000).is_none());
}

#[test]
fn repeated_unpolled_reconnections_keep_only_the_latest_reset_pair() {
    let mut mock = MockMarketDataAdapter::new("mock-flap", SourceClass::Synthetic, 1).unwrap();
    mock.connect().unwrap();
    for at_ms in 1..=32 {
        mock.inject_disconnect("transport reset", at_ms * 2);
        mock.inject_reconnect(at_ms * 2 + 1);
    }
    assert_eq!(mock.health().reconnect_count, 32);
    assert!(matches!(
        mock.poll_envelope(),
        Some(PortEnvelope::Disconnected { at_ms: 64, .. })
    ));
    assert_eq!(mock.poll_envelope(), Some(PortEnvelope::Reconnected { at_ms: 65 }));
    assert!(mock.poll_envelope().is_none());
}

#[test]
fn first_connection_preserves_preloaded_fixture_after_overflow() {
    let mut fixture = FixtureMarketDataAdapter::new("fixture-start", SourceClass::Synthetic, 1).unwrap();
    fixture.subscribe(InstrumentId::new("HDFCBANK-EQ").unwrap()).unwrap();
    let preloaded = snapshot(
        "s1",
        "HDFCBANK-EQ",
        SourceClass::Synthetic,
        1,
        1_000,
        (1600_00, 40),
        (1600_50, 40),
    );
    fixture.push_event(preloaded.clone()).unwrap();
    assert_eq!(fixture.push_event(preloaded.clone()), Err(PortError::QueueFull { capacity: 1 }));
    fixture.connect().unwrap();
    assert_eq!(fixture.health().reconnect_count, 0);
    assert_eq!(fixture.poll_envelope(), Some(PortEnvelope::Event(preloaded)));
}

#[test]
fn stale_event_is_rejected_and_blocks_usable_marks() {
    let inst = InstrumentId::new("SBIN-EQ").unwrap();
    let mut fixture =
        FixtureMarketDataAdapter::new("fixture-stale", SourceClass::Synthetic, 8).unwrap();
    fixture.connect().unwrap();
    fixture.subscribe(inst).unwrap();
    fixture
        .push_event(snapshot(
            "s1",
            "SBIN-EQ",
            SourceClass::Synthetic,
            1,
            1_000,
            (800_00, 100),
            (800_50, 100),
        ))
        .unwrap();
    fixture
        .push_event(trade(
            "s1",
            "SBIN-EQ",
            SourceClass::Synthetic,
            2,
            1_100,
            800_25,
            10,
        ))
        .unwrap();

    let mut bridge = PortNormalizerBridge::new(
        fixture,
        Normalizer::new(MarketDataConfig::new(2_000).unwrap()),
    );
    assert!(bridge.step(1_000).unwrap().unwrap().usable_mark_available);
    // Trade arrives when risk clock is far ahead -> stale event resets cached mark.
    let err = bridge.step(5_000).unwrap_err();
    assert!(matches!(
        err,
        PortError::Normalization(MarketDataError::StaleSourceTime {
            age_ms: 3_900,
            max_mark_age_ms: 2_000,
        })
    ));
    assert!(bridge.risk_snapshot_at("s1", "SBIN-EQ", 5_000).is_none());
    assert_eq!(
        bridge.normalizer().stream_state("s1", "SBIN-EQ"),
        StreamStateView::InvalidatedReset
    );
}
