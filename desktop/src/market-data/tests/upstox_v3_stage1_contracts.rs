use market_data::{
    BookSide, InstrumentId, MarketDataPort, PortEnvelope, PortError, SourceClass, SourceEvent,
    UpstoxInstrumentKey, UpstoxNormalizedRecord, UpstoxV3Error, UpstoxV3FixtureAdapter,
    UpstoxV3Mode, UPSTOX_V3_MAX_DEPTH_D30, UPSTOX_V3_MAX_DEPTH_FULL, UPSTOX_V3_MAX_FRAME_BYTES,
};

fn adapter(capacity: usize) -> UpstoxV3FixtureAdapter {
    let mut a = UpstoxV3FixtureAdapter::new("upstox-v3-stream", SourceClass::Synthetic, capacity)
        .expect("adapter created");
    assert!(a.identity().is_read_only());
    a.connect().expect("connected");
    a
}

fn inst_id(key: &str) -> InstrumentId {
    UpstoxInstrumentKey::new(key)
        .expect("valid key")
        .canonical_instrument_id()
        .expect("valid canonical id")
}

#[test]
fn unknown_source_rejected_on_construction() {
    let err = UpstoxV3FixtureAdapter::new("s", SourceClass::UnknownSource, 8)
        .expect_err("unknown source must fail closed");
    assert_eq!(err, UpstoxV3Error::Port(PortError::UnknownSourceRejected));
}

#[test]
fn ltpc_and_option_greeks_never_fabricate_trade_events() {
    let mut a = adapter(8);
    a.subscribe(inst_id("NSE_EQ|INE002A01018")).unwrap();
    a.subscribe(inst_id("NSE_FO|NIFTY26DEC24000CE")).unwrap();

    let ltpc_json = r#"{
        "feed_generation": 1,
        "sequence": 1,
        "frame_time_ms": 1700000000100,
        "feeds": {
            "NSE_EQ|INE002A01018": {
                "mode": "ltpc",
                "payload": {
                    "ltp_paise": 250050,
                    "ltt_ms": 1700000000050,
                    "ltq_shares": 10,
                    "cp_paise": 249000
                }
            },
            "NSE_FO|NIFTY26DEC24000CE": {
                "mode": "option_greeks",
                "payload": {
                    "ltpc": {
                        "ltp_paise": 12550,
                        "ltt_ms": 1700000000080,
                        "ltq_shares": 50,
                        "cp_paise": 11000
                    },
                    "delta_e6": 512000,
                    "gamma_e6": 1200,
                    "theta_e6": -85000,
                    "vega_e6": 140000,
                    "iv_bps": 1450
                }
            }
        }
    }"#;

    let out = a.ingest_frame_json(ltpc_json).expect("valid ltpc/greeks frame");
    assert_eq!(out.len(), 2);
    assert!(matches!(out[0], UpstoxNormalizedRecord::LtpSnapshot { .. }));
    assert!(matches!(
        out[1],
        UpstoxNormalizedRecord::OptionGreeksSnapshot { .. }
    ));
    // Must NEVER enqueue a fabricated Trade or Snapshot onto MarketDataPort.
    assert_eq!(a.poll_envelope(), None);
}

#[test]
fn full_and_full_d30_depth_mapping_and_bounds() {
    let mut a = adapter(8);
    a.subscribe(inst_id("NSE_EQ|INE009A01021")).unwrap();

    // Build a valid 30-level full_d30 depth frame.
    let mut bids = Vec::new();
    let mut asks = Vec::new();
    for i in 0..UPSTOX_V3_MAX_DEPTH_D30 as i64 {
        bids.push(format!(
            r#"{{"price_paise":{},"qty_shares":{}}}"#,
            150_000 - i * 5,
            10 + i
        ));
        asks.push(format!(
            r#"{{"price_paise":{},"qty_shares":{}}}"#,
            150_005 + i * 5,
            12 + i
        ));
    }
    let d30_json = format!(
        r#"{{
            "feed_generation": 1,
            "sequence": 1,
            "frame_time_ms": 1700000001000,
            "feeds": {{
                "NSE_EQ|INE009A01021": {{
                    "mode": "full_d30",
                    "payload": {{
                        "ltpc": {{ "ltp_paise": 150000, "ltt_ms": 1700000000900, "ltq_shares": 5, "cp_paise": 149500 }},
                        "bids": [{}],
                        "asks": [{}],
                        "total_buy_qty": 1000,
                        "total_sell_qty": 1200,
                        "atp_paise": 149800,
                        "volume_traded_today": 50000,
                        "oi_shares": null
                    }}
                }}
            }}
        }}"#,
        bids.join(","),
        asks.join(",")
    );

    let recs = a.ingest_frame_json(&d30_json).expect("valid full_d30 frame");
    assert_eq!(recs.len(), 1);
    match &recs[0] {
        UpstoxNormalizedRecord::DepthSnapshot {
            mode,
            source_event: SourceEvent::Snapshot(snap),
            ..
        } => {
            assert_eq!(*mode, UpstoxV3Mode::FullD30);
            assert_eq!(snap.bids.len(), UPSTOX_V3_MAX_DEPTH_D30);
            assert_eq!(snap.asks.len(), UPSTOX_V3_MAX_DEPTH_D30);
            assert!(snap.last_trade.is_none());
        }
        other => panic!("expected DepthSnapshot, got {other:?}"),
    }
    assert!(matches!(
        a.poll_envelope(),
        Some(PortEnvelope::Event(SourceEvent::Snapshot(_)))
    ));

    // full mode rejects 6 bid levels (> UPSTOX_V3_MAX_DEPTH_FULL = 5).
    let six_bids: Vec<String> = (0..(UPSTOX_V3_MAX_DEPTH_FULL + 1) as i64)
        .map(|i| format!(r#"{{"price_paise":{},"qty_shares":1}}"#, 150_000 - i))
        .collect();
    let too_deep = format!(
        r#"{{
            "feed_generation": 1,
            "sequence": 2,
            "frame_time_ms": 1700000002000,
            "feeds": {{
                "NSE_EQ|INE009A01021": {{
                    "mode": "full",
                    "payload": {{
                        "ltpc": {{ "ltp_paise": 150000, "ltt_ms": 1700000001900, "ltq_shares": 1, "cp_paise": 149500 }},
                        "bids": [{}],
                        "asks": [],
                        "total_buy_qty": 6,
                        "total_sell_qty": 0,
                        "atp_paise": null,
                        "volume_traded_today": null,
                        "oi_shares": null
                    }}
                }}
            }}
        }}"#,
        six_bids.join(",")
    );
    assert_eq!(
        a.ingest_frame_json(&too_deep),
        Err(UpstoxV3Error::DepthLimitExceeded {
            mode: UpstoxV3Mode::Full,
            side: BookSide::Bid,
            count: 6,
            limit: UPSTOX_V3_MAX_DEPTH_FULL,
        })
    );
    assert_eq!(a.last_sequence(), 1);
}

#[test]
fn continuity_generation_reset_malformed_and_crossed_book_guards() {
    let mut a = adapter(2);
    let f1 = r#"{"feed_generation":1,"sequence":1,"frame_time_ms":1000,"feeds":{"NSE_EQ|RELIANCE":{"mode":"ltpc","payload":{"ltp_paise":100,"ltt_ms":900,"ltq_shares":1,"cp_paise":99}}}}"#;
    let f2_gap = r#"{"feed_generation":1,"sequence":3,"frame_time_ms":1100,"feeds":{"NSE_EQ|RELIANCE":{"mode":"ltpc","payload":{"ltp_paise":101,"ltt_ms":1050,"ltq_shares":1,"cp_paise":99}}}}"#;
    let f2_ts_back = r#"{"feed_generation":1,"sequence":2,"frame_time_ms":999,"feeds":{"NSE_EQ|RELIANCE":{"mode":"ltpc","payload":{"ltp_paise":101,"ltt_ms":900,"ltq_shares":1,"cp_paise":99}}}}"#;
    let f_stale_gen = r#"{"feed_generation":1,"sequence":2,"frame_time_ms":2000,"feeds":{"NSE_EQ|RELIANCE":{"mode":"ltpc","payload":{"ltp_paise":101,"ltt_ms":1900,"ltq_shares":1,"cp_paise":99}}}}"#;
    let f_new_gen = r#"{"feed_generation":2,"sequence":1,"frame_time_ms":500,"feeds":{"NSE_EQ|RELIANCE":{"mode":"ltpc","payload":{"ltp_paise":102,"ltt_ms":400,"ltq_shares":1,"cp_paise":99}}}}"#;

    assert!(a.ingest_frame_json(f1).is_ok());
    // Duplicate sequence rejected
    assert_eq!(
        a.ingest_frame_json(f1),
        Err(UpstoxV3Error::DuplicateOrOutOfOrderSequence { last: 1, got: 1 })
    );
    // Sequence gap rejected
    assert_eq!(
        a.ingest_frame_json(f2_gap),
        Err(UpstoxV3Error::SequenceGap { expected: 2, got: 3 })
    );
    // Timestamp regression rejected
    assert_eq!(
        a.ingest_frame_json(f2_ts_back),
        Err(UpstoxV3Error::TimestampRegression {
            last: 1000,
            got: 999
        })
    );
    // Higher generation resets continuity cleanly
    assert!(a.ingest_frame_json(f_new_gen).is_ok());
    assert_eq!(a.active_generation(), Some(2));
    assert_eq!(a.generation_resets(), 1);
    assert_eq!(a.last_sequence(), 1);
    // Stale lower generation rejected
    assert_eq!(
        a.ingest_frame_json(f_stale_gen),
        Err(UpstoxV3Error::StaleFeedGeneration { active: 2, got: 1 })
    );

    // Oversized frame rejected before JSON parse
    let huge = "x".repeat(UPSTOX_V3_MAX_FRAME_BYTES + 1);
    assert_eq!(
        UpstoxV3FixtureAdapter::parse_frame_json(&huge),
        Err(UpstoxV3Error::FrameTooLarge {
            bytes: UPSTOX_V3_MAX_FRAME_BYTES + 1,
            limit: UPSTOX_V3_MAX_FRAME_BYTES,
        })
    );

    // Unknown mode, unknown field, invalid key, and crossed book fail closed
    let bad_mode = r#"{"feed_generation":2,"sequence":2,"frame_time_ms":600,"feeds":{"NSE_EQ|RELIANCE":{"mode":"mystery","payload":{}}}}"#;
    assert!(matches!(
        a.ingest_or_record_malformed(bad_mode, 600),
        Err(UpstoxV3Error::MalformedJson(_))
    ));
    assert!(matches!(
        a.poll_envelope(),
        Some(PortEnvelope::Malformed { .. })
    ));

    let bad_key = r#"{"feed_generation":2,"sequence":2,"frame_time_ms":600,"feeds":{"BAD_EXCH|ABC":{"mode":"ltpc","payload":{"ltp_paise":100,"ltt_ms":500,"ltq_shares":1,"cp_paise":99}}}}"#;
    assert!(matches!(
        a.ingest_frame_json(bad_key),
        Err(UpstoxV3Error::InvalidInstrumentKey(_))
    ));

    let crossed = r#"{"feed_generation":2,"sequence":2,"frame_time_ms":600,"feeds":{"NSE_EQ|RELIANCE":{"mode":"full","payload":{"ltpc":{"ltp_paise":100,"ltt_ms":500,"ltq_shares":1,"cp_paise":99},"bids":[{"price_paise":105,"qty_shares":1}],"asks":[{"price_paise":104,"qty_shares":1}],"total_buy_qty":1,"total_sell_qty":1,"atp_paise":null,"volume_traded_today":null,"oi_shares":null}}}}"#;
    assert_eq!(
        a.ingest_frame_json(crossed),
        Err(UpstoxV3Error::CrossedDepthBook {
            best_bid_paise: 105,
            best_ask_paise: 104,
        })
    );
}
