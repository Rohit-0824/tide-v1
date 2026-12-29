use market_data::{
    BookSide, InstrumentId, MarketDataConfig, MarketDataPort, Normalizer, PortEnvelope, PortError,
    PortNormalizerBridge, SourceClass, SourceEvent, UpstoxInstrumentKey, UpstoxNormalizedRecord,
    UpstoxV3Error, UpstoxV3FixtureAdapter, UpstoxV3Mode, UPSTOX_V3_MAX_DEPTH_D30,
    UPSTOX_V3_MAX_DEPTH_FULL, UPSTOX_V3_MAX_FRAME_BYTES,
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

#[test]
fn locked_book_backpressure_validation_serde_and_bridge_e2e() {
    // UpstoxInstrumentKey custom Deserialize rejects invalid keys.
    assert!(serde_json::from_str::<UpstoxInstrumentKey>(r#""BAD|KEY""#).is_err());
    assert!(serde_json::from_str::<UpstoxInstrumentKey>(r#""NSE_EQ|RELIANCE""#).is_ok());

    // u64::MAX sequence rejected to match Normalizer::apply_snapshot_inner.
    let seq_max = format!(
        r#"{{"feed_generation":1,"sequence":{},"frame_time_ms":1000,"feeds":{{"NSE_EQ|RELIANCE":{{"mode":"ltpc","payload":{{"ltp_paise":100,"ltt_ms":900,"ltq_shares":1,"cp_paise":99}}}}}}}}"#,
        u64::MAX
    );
    assert_eq!(
        UpstoxV3FixtureAdapter::parse_frame_json(&seq_max),
        Err(UpstoxV3Error::InvalidSequence(u64::MAX))
    );

    // Unknown top-level field rejected by deny_unknown_fields.
    let extra_field = r#"{"feed_generation":1,"sequence":1,"frame_time_ms":1000,"extra":true,"feeds":{"NSE_EQ|RELIANCE":{"mode":"ltpc","payload":{"ltp_paise":100,"ltt_ms":900,"ltq_shares":1,"cp_paise":99}}}}"#;
    assert!(matches!(
        UpstoxV3FixtureAdapter::parse_frame_json(extra_field),
        Err(UpstoxV3Error::MalformedJson(_))
    ));

    let mut a = adapter(1);
    a.subscribe(inst_id("NSE_EQ|RELIANCE")).unwrap();

    // Locked book (bid == ask) rejected fail-closed.
    let locked = r#"{"feed_generation":1,"sequence":1,"frame_time_ms":1000,"feeds":{"NSE_EQ|RELIANCE":{"mode":"full","payload":{"ltpc":{"ltp_paise":100,"ltt_ms":900,"ltq_shares":1,"cp_paise":99},"bids":[{"price_paise":100,"qty_shares":1}],"asks":[{"price_paise":100,"qty_shares":1}],"total_buy_qty":1,"total_sell_qty":1,"atp_paise":null,"volume_traded_today":null,"oi_shares":null}}}}"#;
    assert_eq!(
        a.ingest_frame_json(locked),
        Err(UpstoxV3Error::CrossedDepthBook {
            best_bid_paise: 100,
            best_ask_paise: 100,
        })
    );

    // Duplicate depth level (including qty_shares == 0) rejected.
    let dup_zero = r#"{"feed_generation":1,"sequence":1,"frame_time_ms":1000,"feeds":{"NSE_EQ|RELIANCE":{"mode":"full","payload":{"ltpc":{"ltp_paise":100,"ltt_ms":900,"ltq_shares":1,"cp_paise":99},"bids":[{"price_paise":99,"qty_shares":0},{"price_paise":99,"qty_shares":2}],"asks":[],"total_buy_qty":2,"total_sell_qty":0,"atp_paise":null,"volume_traded_today":null,"oi_shares":null}}}}"#;
    assert_eq!(
        a.ingest_frame_json(dup_zero),
        Err(UpstoxV3Error::DuplicateDepthLevel {
            side: BookSide::Bid,
            price_paise: 99,
        })
    );

    // Ask-side FullD30 limit (> 30) and negative depth qty rejected.
    let ask_31: Vec<String> = (0..(UPSTOX_V3_MAX_DEPTH_D30 + 1) as i64)
        .map(|i| format!(r#"{{"price_paise":{},"qty_shares":1}}"#, 200 + i))
        .collect();
    let ask_too_deep = format!(
        r#"{{"feed_generation":1,"sequence":1,"frame_time_ms":1000,"feeds":{{"NSE_EQ|RELIANCE":{{"mode":"full_d30","payload":{{"ltpc":{{"ltp_paise":100,"ltt_ms":900,"ltq_shares":1,"cp_paise":99}},"bids":[],"asks":[{}],"total_buy_qty":0,"total_sell_qty":31,"atp_paise":null,"volume_traded_today":null,"oi_shares":null}}}}}}}}"#,
        ask_31.join(",")
    );
    assert_eq!(
        a.ingest_frame_json(&ask_too_deep),
        Err(UpstoxV3Error::DepthLimitExceeded {
            mode: UpstoxV3Mode::FullD30,
            side: BookSide::Ask,
            count: 31,
            limit: UPSTOX_V3_MAX_DEPTH_D30,
        })
    );
    let neg_qty = r#"{"feed_generation":1,"sequence":1,"frame_time_ms":1000,"feeds":{"NSE_EQ|RELIANCE":{"mode":"full","payload":{"ltpc":{"ltp_paise":100,"ltt_ms":900,"ltq_shares":1,"cp_paise":99},"bids":[{"price_paise":99,"qty_shares":-1}],"asks":[],"total_buy_qty":0,"total_sell_qty":0,"atp_paise":null,"volume_traded_today":null,"oi_shares":null}}}}"#;
    assert_eq!(
        a.ingest_frame_json(neg_qty),
        Err(UpstoxV3Error::InvalidDepthLevel {
            side: BookSide::Bid,
            price_paise: 99,
            qty_shares: -1,
        })
    );

    // Invalid LTPC/Greeks/summary fail closed.
    let bad_ltpc = r#"{"feed_generation":1,"sequence":1,"frame_time_ms":1000,"feeds":{"NSE_EQ|RELIANCE":{"mode":"ltpc","payload":{"ltp_paise":0,"ltt_ms":900,"ltq_shares":1,"cp_paise":99}}}}"#;
    assert!(matches!(a.ingest_frame_json(bad_ltpc), Err(UpstoxV3Error::InvalidLtpc(_))));
    let bad_greeks = r#"{"feed_generation":1,"sequence":1,"frame_time_ms":1000,"feeds":{"NSE_FO|OPT":{"mode":"option_greeks","payload":{"ltpc":{"ltp_paise":100,"ltt_ms":900,"ltq_shares":1,"cp_paise":99},"delta_e6":0,"gamma_e6":0,"theta_e6":0,"vega_e6":0,"iv_bps":-1}}}}"#;
    assert!(matches!(a.ingest_frame_json(bad_greeks), Err(UpstoxV3Error::InvalidGreeks(_))));
    let bad_summary = r#"{"feed_generation":1,"sequence":1,"frame_time_ms":1000,"feeds":{"NSE_EQ|RELIANCE":{"mode":"full","payload":{"ltpc":{"ltp_paise":100,"ltt_ms":900,"ltq_shares":1,"cp_paise":99},"bids":[],"asks":[],"total_buy_qty":-1,"total_sell_qty":0,"atp_paise":null,"volume_traded_today":null,"oi_shares":null}}}}"#;
    assert!(matches!(a.ingest_frame_json(bad_summary), Err(UpstoxV3Error::InvalidDepthSummary(_))));

    // Happy-path Full (<= 5) fills capacity=1; second snapshot hits QueueFull without Malformed or sequence advance.
    let full1 = r#"{"feed_generation":1,"sequence":1,"frame_time_ms":1000,"feeds":{"NSE_EQ|RELIANCE":{"mode":"full","payload":{"ltpc":{"ltp_paise":10000,"ltt_ms":900,"ltq_shares":1,"cp_paise":9950},"bids":[{"price_paise":9995,"qty_shares":10}],"asks":[{"price_paise":10005,"qty_shares":10}],"total_buy_qty":10,"total_sell_qty":10,"atp_paise":10000,"volume_traded_today":100,"oi_shares":null}}}}"#;
    let full2 = r#"{"feed_generation":1,"sequence":2,"frame_time_ms":1100,"feeds":{"NSE_EQ|RELIANCE":{"mode":"full","payload":{"ltpc":{"ltp_paise":10010,"ltt_ms":1050,"ltq_shares":1,"cp_paise":9950},"bids":[{"price_paise":10000,"qty_shares":5}],"asks":[{"price_paise":10010,"qty_shares":5}],"total_buy_qty":5,"total_sell_qty":5,"atp_paise":10005,"volume_traded_today":105,"oi_shares":null}}}}"#;
    assert!(a.ingest_frame_json(full1).is_ok());
    assert_eq!(
        a.ingest_or_record_malformed(full2, 1100),
        Err(UpstoxV3Error::Port(PortError::QueueFull { capacity: 1 }))
    );
    assert_eq!(a.last_sequence(), 1);
    assert_eq!(a.health().dropped_overflow, 0);
    assert_eq!(a.health().queued, 1);

    // End-to-end PortNormalizerBridge consumes the validated snapshot into a fresh RiskMarkSnapshot.
    let mut bridge = PortNormalizerBridge::new(a, Normalizer::new(MarketDataConfig::default()));
    let outcome = bridge.step(1050).expect("bridge step ok").expect("outcome");
    assert!(outcome.usable_mark_available);
    assert!(bridge
        .risk_snapshot_at("upstox-v3-stream", "NSE_EQ:RELIANCE", 1050)
        .is_some());
}
