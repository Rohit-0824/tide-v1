#![forbid(unsafe_code)]

//! QH-09C adversarial integration tests for the real `market-data`
//! `Normalizer` contract.
//!
//! Every expected value below is derived from the production source:
//! - `contracts.rs`: `Normalizer::normalize` check order, sequence gate,
//!   per-key source identity, mark anchoring, freshness, and
//!   `risk_snapshot_at`.
//! - `book.rs`: `BoundedOrderBook` snapshot/delta rules, crossed/locked
//!   rejection, and half-even mid-price rounding.
//!
//! Behavior that is surprising but intentional is asserted as verified
//! current behavior and marked `SHARP EDGE:`.

use market_data::contracts::{Price, Qty};
use market_data::{
    AppliedKind, BookSide, DepthLevel, InstrumentId, MarkQuality, MarketDataConfig,
    MarketDataError, NormalizationOutcome, Normalizer, PriceLevelInput, RawDelta, RawLastTrade,
    RawSnapshot, RawTrade, RiskMarkSnapshot, RiskTimeMs, SourceClass, SourceEvent, StreamId,
    StreamStateView, DEFAULT_MAX_MARK_AGE_MS,
};

fn level(price_paise: i64, qty_shares: i64) -> PriceLevelInput {
    PriceLevelInput {
        price_paise,
        qty_shares,
    }
}

#[allow(clippy::too_many_arguments)]
fn snapshot(
    stream: &str,
    instrument: &str,
    source_class: SourceClass,
    sequence: Option<u64>,
    source_time_ms: u64,
    bids: &[(i64, i64)],
    asks: &[(i64, i64)],
    last_trade: Option<(i64, i64)>,
) -> SourceEvent {
    SourceEvent::Snapshot(RawSnapshot {
        stream_id: StreamId::new(stream).unwrap(),
        instrument_id: InstrumentId::new(instrument).unwrap(),
        source_class,
        sequence,
        source_time_ms,
        bids: bids.iter().map(|&(p, q)| level(p, q)).collect(),
        asks: asks.iter().map(|&(p, q)| level(p, q)).collect(),
        last_trade: last_trade.map(|(price_paise, qty_shares)| RawLastTrade {
            price_paise,
            qty_shares,
        }),
    })
}

#[allow(clippy::too_many_arguments)]
fn delta(
    stream: &str,
    instrument: &str,
    source_class: SourceClass,
    sequence: Option<u64>,
    source_time_ms: u64,
    bids: &[(i64, i64)],
    asks: &[(i64, i64)],
) -> SourceEvent {
    SourceEvent::Delta(RawDelta {
        stream_id: StreamId::new(stream).unwrap(),
        instrument_id: InstrumentId::new(instrument).unwrap(),
        source_class,
        sequence,
        source_time_ms,
        bids: bids.iter().map(|&(p, q)| level(p, q)).collect(),
        asks: asks.iter().map(|&(p, q)| level(p, q)).collect(),
    })
}

#[allow(clippy::too_many_arguments)]
fn trade(
    stream: &str,
    instrument: &str,
    source_class: SourceClass,
    sequence: Option<u64>,
    source_time_ms: u64,
    price_paise: i64,
    qty_shares: i64,
) -> SourceEvent {
    SourceEvent::Trade(RawTrade {
        stream_id: StreamId::new(stream).unwrap(),
        instrument_id: InstrumentId::new(instrument).unwrap(),
        source_class,
        sequence,
        source_time_ms,
        price_paise,
        qty_shares,
    })
}

// ---------------------------------------------------------------------------
// 1. Out-of-order, duplicate, and gap sequence handling.
// ---------------------------------------------------------------------------

#[test]
fn out_of_order_and_duplicate_sequences_per_key() {
    let mut n = Normalizer::new(MarketDataConfig::default());
    assert_eq!(n.stream_state("s1", "AAA"), StreamStateView::Missing);

    // Delta/trade before a baseline snapshot: MissingSnapshot, no state made.
    assert_eq!(
        n.normalize(
            trade("s1", "AAA", SourceClass::Synthetic, Some(1), 1_000, 100, 1),
            1_000
        ),
        Err(MarketDataError::MissingSnapshot {
            stream_id: "s1".to_owned(),
            instrument_id: "AAA".to_owned(),
        })
    );
    assert_eq!(n.stream_state("s1", "AAA"), StreamStateView::Missing);
    assert_eq!(n.stream_count(), 0);

    // Baseline snapshot seq=10 -> expected_next_seq = 11.
    let out = n
        .normalize(
            snapshot(
                "s1",
                "AAA",
                SourceClass::Synthetic,
                Some(10),
                1_000,
                &[(100, 1)],
                &[(102, 1)],
                None,
            ),
            1_000,
        )
        .unwrap();
    assert_eq!(
        out,
        NormalizationOutcome {
            kind: AppliedKind::Snapshot,
            sequence: Some(10),
            usable_mark_available: true,
        }
    );
    assert_eq!(
        n.stream_state("s1", "AAA"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 11
        }
    );

    // Independent key on another stream id advances on its own counter.
    n.normalize(
        snapshot(
            "s2",
            "AAA",
            SourceClass::Synthetic,
            Some(5),
            1_000,
            &[(300, 1)],
            &[(302, 1)],
            None,
        ),
        1_000,
    )
    .unwrap();
    assert_eq!(
        n.stream_state("s2", "AAA"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 6
        }
    );
    n.normalize(
        delta(
            "s2",
            "AAA",
            SourceClass::Synthetic,
            Some(6),
            1_100,
            &[(300, 2)],
            &[],
        ),
        1_100,
    )
    .unwrap();
    assert_eq!(
        n.stream_state("s2", "AAA"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 7
        }
    );
    // s1/AAA is untouched by events on s2/AAA.
    assert_eq!(
        n.stream_state("s1", "AAA"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 11
        }
    );

    // Exact duplicate and older (late) sequences are rejected with state unchanged.
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "AAA",
                SourceClass::Synthetic,
                Some(10),
                1_100,
                &[(90, 1)],
                &[],
            ),
            1_100
        ),
        Err(MarketDataError::SequenceDuplicateOrLate {
            expected: 11,
            got: 10,
        })
    );
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "AAA",
                SourceClass::Synthetic,
                Some(9),
                1_100,
                &[(90, 1)],
                &[],
            ),
            1_100
        ),
        Err(MarketDataError::SequenceDuplicateOrLate {
            expected: 11,
            got: 9,
        })
    );
    assert_eq!(
        n.normalize(
            trade("s1", "AAA", SourceClass::Synthetic, Some(10), 1_100, 90, 1),
            1_100
        ),
        Err(MarketDataError::SequenceDuplicateOrLate {
            expected: 11,
            got: 10,
        })
    );
    assert_eq!(
        n.stream_state("s1", "AAA"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 11
        }
    );
    let mark = n.mark("s1", "AAA").unwrap();
    assert_eq!(mark.price(), Price(101));
    assert_eq!(mark.bid(), Some(Price(100)));
    assert_eq!(mark.sequence(), Some(10));

    // In-order delta seq=11: bid 101 vs ask 102. Half-even mid:
    // (101 + 102) = 203 -> floor 101 (odd) with odd sum -> rounded up to 102.
    let out = n
        .normalize(
            delta(
                "s1",
                "AAA",
                SourceClass::Synthetic,
                Some(11),
                1_200,
                &[(101, 1)],
                &[],
            ),
            1_200,
        )
        .unwrap();
    assert_eq!(
        out,
        NormalizationOutcome {
            kind: AppliedKind::Delta,
            sequence: Some(11),
            usable_mark_available: true,
        }
    );
    assert_eq!(
        n.stream_state("s1", "AAA"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 12
        }
    );
    let mark = n.mark("s1", "AAA").unwrap();
    assert_eq!(mark.bid(), Some(Price(101)));
    assert_eq!(mark.ask(), Some(Price(102)));
    assert_eq!(mark.price(), Price(102));

    // Gap (got > expected): invalidates and clears the key, expected/got reported.
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "AAA",
                SourceClass::Synthetic,
                Some(13),
                1_300,
                &[(103, 1)],
                &[],
            ),
            1_300
        ),
        Err(MarketDataError::SequenceGap {
            expected: 12,
            got: 13,
        })
    );
    assert_eq!(n.stream_state("s1", "AAA"), StreamStateView::InvalidatedGap);
    assert!(n.mark("s1", "AAA").is_none());
    assert!(n.book("s1", "AAA").unwrap().is_empty());
    assert!(n.risk_snapshot_at("s1", "AAA", 1_300).is_none());
    // Isolation: the gap on (s1, AAA) does not touch (s2, AAA).
    assert_eq!(
        n.stream_state("s2", "AAA"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 7
        }
    );
    assert_eq!(n.mark("s2", "AAA").unwrap().price(), Price(301));

    // After a gap only a validated snapshot restores; delta/trade stay rejected.
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "AAA",
                SourceClass::Synthetic,
                Some(13),
                1_400,
                &[(101, 1)],
                &[],
            ),
            1_400
        ),
        Err(MarketDataError::InvalidatedByGap {
            stream_id: "s1".to_owned(),
            instrument_id: "AAA".to_owned(),
        })
    );
    assert_eq!(
        n.normalize(
            trade("s1", "AAA", SourceClass::Synthetic, Some(13), 1_400, 101, 1),
            1_400
        ),
        Err(MarketDataError::InvalidatedByGap {
            stream_id: "s1".to_owned(),
            instrument_id: "AAA".to_owned(),
        })
    );
    let out = n
        .normalize(
            snapshot(
                "s1",
                "AAA",
                SourceClass::Synthetic,
                Some(20),
                1_500,
                &[(200, 1)],
                &[(202, 1)],
                None,
            ),
            1_500,
        )
        .unwrap();
    assert_eq!(
        out,
        NormalizationOutcome {
            kind: AppliedKind::Snapshot,
            sequence: Some(20),
            usable_mark_available: true,
        }
    );
    assert_eq!(
        n.stream_state("s1", "AAA"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 21
        }
    );
    let mark = n.mark("s1", "AAA").unwrap();
    assert_eq!(mark.price(), Price(201));
    assert_eq!(mark.sequence(), Some(20));

    // Sequence overflow at u64::MAX is rejected before any key/instrument state.
    let mut overflow = Normalizer::new(MarketDataConfig::default());
    assert_eq!(
        overflow.normalize(
            snapshot(
                "s1",
                "OVF",
                SourceClass::Synthetic,
                Some(u64::MAX),
                1_000,
                &[(100, 1)],
                &[(102, 1)],
                None
            ),
            1_000
        ),
        Err(MarketDataError::SequenceOverflow)
    );
    assert_eq!(overflow.stream_state("s1", "OVF"), StreamStateView::Missing);
    assert_eq!(overflow.registered_instrument_count(), 0);
    assert_eq!(overflow.stream_count(), 0);
    assert!(overflow.mark("s1", "OVF").is_none());
}

// ---------------------------------------------------------------------------
// 2. Crossed, locked, empty, and one-sided books.
// ---------------------------------------------------------------------------

#[test]
fn crossed_locked_empty_and_one_sided_books_never_fabricate_marks() {
    let mut n = Normalizer::new(MarketDataConfig::default());

    // Crossed snapshot (bid > ask) rejected atomically: no key, no mark, no instrument.
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "CRS",
                SourceClass::Synthetic,
                Some(1),
                1_000,
                &[(102, 1)],
                &[(100, 1)],
                None
            ),
            1_000
        ),
        Err(MarketDataError::CrossedBook {
            best_bid_paise: 102,
            best_ask_paise: 100,
        })
    );
    assert_eq!(n.stream_state("s1", "CRS"), StreamStateView::Missing);
    assert!(n.mark("s1", "CRS").is_none());
    assert!(n.book("s1", "CRS").is_none());
    assert!(n.risk_snapshot_at("s1", "CRS", 1_000).is_none());

    // SHARP EDGE (book.rs:211-221): a locked book (bid == ask) is reported as
    // `CrossedBook` too (check is `bid >= ask`); there is no separate LockedBook
    // variant, so consumers cannot distinguish locked from crossed via the error.
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "LCK",
                SourceClass::Synthetic,
                Some(1),
                1_000,
                &[(100, 1)],
                &[(100, 1)],
                None
            ),
            1_000
        ),
        Err(MarketDataError::CrossedBook {
            best_bid_paise: 100,
            best_ask_paise: 100,
        })
    );
    assert_eq!(n.stream_state("s1", "LCK"), StreamStateView::Missing);
    assert!(n.mark("s1", "LCK").is_none());
    assert!(n.book("s1", "LCK").is_none());
    assert_eq!(n.registered_instrument_count(), 0);
    assert_eq!(n.stream_count(), 0);

    // Locked by delta: rejected atomically, prior book/mark/sequence preserved.
    n.normalize(
        snapshot(
            "s1",
            "DRC",
            SourceClass::Synthetic,
            Some(1),
            1_000,
            &[(100, 1)],
            &[(102, 1)],
            None,
        ),
        1_000,
    )
    .unwrap();
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "DRC",
                SourceClass::Synthetic,
                Some(2),
                1_100,
                &[(102, 1)],
                &[],
            ),
            1_100
        ),
        Err(MarketDataError::CrossedBook {
            best_bid_paise: 102,
            best_ask_paise: 102,
        })
    );
    assert_eq!(
        n.stream_state("s1", "DRC"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 2
        }
    );
    assert_eq!(n.book("s1", "DRC").unwrap().best_bid(), Some(Price(100)));
    let mark = n.mark("s1", "DRC").unwrap();
    assert_eq!(mark.price(), Price(101));
    assert_eq!(mark.bid(), Some(Price(100)));
    assert_eq!(mark.ask(), Some(Price(102)));
    assert!(n.risk_snapshot_at("s1", "DRC", 1_100).is_some());

    // The rejected delta did not consume sequence 2; resending it applies.
    // Half-even mid: (101 + 102) = 203 -> floor 101 (odd) -> rounded up to 102.
    n.normalize(
        delta(
            "s1",
            "DRC",
            SourceClass::Synthetic,
            Some(2),
            1_200,
            &[(101, 1)],
            &[],
        ),
        1_200,
    )
    .unwrap();
    assert_eq!(
        n.stream_state("s1", "DRC"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 3
        }
    );
    let mark = n.mark("s1", "DRC").unwrap();
    assert_eq!(mark.price(), Price(102));
    assert_eq!(mark.bid(), Some(Price(101)));
    assert_eq!(mark.ask(), Some(Price(102)));

    // Empty book snapshot: accepted, but no mark is fabricated.
    let out = n
        .normalize(
            snapshot(
                "s1",
                "EMP",
                SourceClass::Synthetic,
                Some(1),
                1_000,
                &[],
                &[],
                None,
            ),
            1_000,
        )
        .unwrap();
    assert_eq!(
        out,
        NormalizationOutcome {
            kind: AppliedKind::Snapshot,
            sequence: Some(1),
            usable_mark_available: false,
        }
    );
    assert_eq!(
        n.stream_state("s1", "EMP"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 2
        }
    );
    assert!(n.mark("s1", "EMP").is_none());
    assert!(n.risk_snapshot_at("s1", "EMP", 1_000).is_none());
    assert!(n.book("s1", "EMP").unwrap().is_empty());

    // A trade on the empty book yields a trade-anchored mark with no bid/ask.
    let out = n
        .normalize(
            trade("s1", "EMP", SourceClass::Synthetic, Some(2), 1_500, 105, 2),
            1_500,
        )
        .unwrap();
    assert_eq!(
        out,
        NormalizationOutcome {
            kind: AppliedKind::Trade,
            sequence: Some(2),
            usable_mark_available: true,
        }
    );
    let mark = n.mark("s1", "EMP").unwrap();
    assert_eq!(mark.price(), Price(105));
    assert_eq!(mark.bid(), None);
    assert_eq!(mark.ask(), None);
    assert!(mark.bids().is_empty());
    assert!(mark.asks().is_empty());
    assert_eq!(mark.source_time_ms(), 1_500);
    let risk = n.risk_snapshot_at("s1", "EMP", 1_500).unwrap();
    assert_eq!(risk.price(), Price(105));
    assert_eq!(risk.bid(), None);
    assert_eq!(risk.ask(), None);
    assert_eq!(risk.timestamp_ms(), 1_500);

    // Bid-only snapshot: the mid price falls back to the single present side.
    let out = n
        .normalize(
            snapshot(
                "s1",
                "OB",
                SourceClass::Synthetic,
                None,
                1_000,
                &[(100, 1)],
                &[],
                None,
            ),
            1_000,
        )
        .unwrap();
    assert_eq!(
        out,
        NormalizationOutcome {
            kind: AppliedKind::Snapshot,
            sequence: None,
            usable_mark_available: true,
        }
    );
    let mark = n.mark("s1", "OB").unwrap();
    assert_eq!(mark.price(), Price(100));
    assert_eq!(mark.bid(), Some(Price(100)));
    assert_eq!(mark.ask(), None);
    let risk = n.risk_snapshot_at("s1", "OB", 1_000).unwrap();
    assert_eq!(risk.price(), Price(100));
    assert_eq!(risk.bid(), Some(Price(100)));
    assert_eq!(risk.ask(), None);

    // Ask-only snapshot: same fallback on the ask side.
    let out = n
        .normalize(
            snapshot(
                "s1",
                "OA",
                SourceClass::Synthetic,
                None,
                1_000,
                &[],
                &[(105, 1)],
                None,
            ),
            1_000,
        )
        .unwrap();
    assert_eq!(
        out,
        NormalizationOutcome {
            kind: AppliedKind::Snapshot,
            sequence: None,
            usable_mark_available: true,
        }
    );
    let mark = n.mark("s1", "OA").unwrap();
    assert_eq!(mark.price(), Price(105));
    assert_eq!(mark.bid(), None);
    assert_eq!(mark.ask(), Some(Price(105)));
}

// ---------------------------------------------------------------------------
// 3. Invalid price/quantity levels, duplication, and unsorted input.
// ---------------------------------------------------------------------------

#[test]
fn invalid_price_and_quantity_levels_are_rejected_atomically() {
    let mut n = Normalizer::new(MarketDataConfig::default());

    // Snapshot structural validation (normalize step 4) rejects before any state.
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "ZP",
                SourceClass::Synthetic,
                None,
                1_000,
                &[(0, 5)],
                &[(102, 1)],
                None
            ),
            1_000
        ),
        Err(MarketDataError::NonPositivePrice { price_paise: 0 })
    );
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "NP",
                SourceClass::Synthetic,
                None,
                1_000,
                &[(100, 5)],
                &[(-7, 1)],
                None
            ),
            1_000
        ),
        Err(MarketDataError::NonPositivePrice { price_paise: -7 })
    );
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "NQ",
                SourceClass::Synthetic,
                None,
                1_000,
                &[(100, -1)],
                &[(102, 1)],
                None
            ),
            1_000
        ),
        Err(MarketDataError::NegativeQuantity { qty_shares: -1 })
    );
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "DB",
                SourceClass::Synthetic,
                None,
                1_000,
                &[(100, 1), (100, 2)],
                &[(102, 1)],
                None
            ),
            1_000
        ),
        Err(MarketDataError::DuplicatePriceLevel {
            side: BookSide::Bid,
            price_paise: 100,
        })
    );
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "DA",
                SourceClass::Synthetic,
                None,
                1_000,
                &[(100, 1)],
                &[(102, 1), (102, 2)],
                None
            ),
            1_000
        ),
        Err(MarketDataError::DuplicatePriceLevel {
            side: BookSide::Ask,
            price_paise: 102,
        })
    );
    // SHARP EDGE (contracts.rs:754-772): duplicate-price detection scans the raw
    // input, so a duplicate level carrying qty 0 is still rejected as duplicate
    // even though qty 0 levels are later skipped by the book (book.rs:259-261).
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "D0",
                SourceClass::Synthetic,
                None,
                1_000,
                &[(100, 1), (100, 0)],
                &[(102, 1)],
                None
            ),
            1_000
        ),
        Err(MarketDataError::DuplicatePriceLevel {
            side: BookSide::Bid,
            price_paise: 100,
        })
    );
    // None of the rejected snapshots created state.
    for instrument in ["ZP", "NP", "NQ", "DB", "DA", "D0"] {
        assert_eq!(n.stream_state("s1", instrument), StreamStateView::Missing);
    }
    assert_eq!(n.registered_instrument_count(), 0);
    assert_eq!(n.stream_count(), 0);

    // Snapshot-embedded last trade uses the trade validator.
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "LT",
                SourceClass::Synthetic,
                None,
                1_000,
                &[(100, 1)],
                &[(102, 1)],
                Some((0, 5))
            ),
            1_000
        ),
        Err(MarketDataError::NonPositivePrice { price_paise: 0 })
    );
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "LT",
                SourceClass::Synthetic,
                None,
                1_000,
                &[(100, 1)],
                &[(102, 1)],
                Some((101, 0))
            ),
            1_000
        ),
        Err(MarketDataError::NonPositiveTradeQuantity { qty_shares: 0 })
    );
    assert_eq!(n.stream_state("s1", "LT"), StreamStateView::Missing);

    // qty == 0 in a snapshot is valid input (not NegativeQuantity) and the level
    // is omitted from the retained book; unsorted input is sorted by the book.
    let out = n
        .normalize(
            snapshot(
                "s1",
                "SORT",
                SourceClass::Synthetic,
                None,
                1_000,
                &[(99, 2), (101, 1), (100, 3), (98, 0)],
                &[(105, 1), (103, 4), (104, 2)],
                None,
            ),
            1_000,
        )
        .unwrap();
    assert!(out.usable_mark_available);
    let mark = n.mark("s1", "SORT").unwrap();
    assert_eq!(
        mark.bids(),
        &[
            DepthLevel {
                price: Price(101),
                qty: Qty(1)
            },
            DepthLevel {
                price: Price(100),
                qty: Qty(3)
            },
            DepthLevel {
                price: Price(99),
                qty: Qty(2)
            },
        ]
    );
    assert_eq!(
        mark.asks(),
        &[
            DepthLevel {
                price: Price(103),
                qty: Qty(4)
            },
            DepthLevel {
                price: Price(104),
                qty: Qty(2)
            },
            DepthLevel {
                price: Price(105),
                qty: Qty(1)
            },
        ]
    );
    // (101 + 103) / 2 = 102 exactly.
    assert_eq!(mark.price(), Price(102));
    assert_eq!(mark.bid(), Some(Price(101)));
    assert_eq!(mark.ask(), Some(Price(103)));

    // Delta invalid levels on a sequenced active key: all rejected atomically.
    n.normalize(
        snapshot(
            "s1",
            "LVL",
            SourceClass::Synthetic,
            Some(1),
            1_000,
            &[(100, 1)],
            &[(102, 1)],
            None,
        ),
        1_000,
    )
    .unwrap();
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "LVL",
                SourceClass::Synthetic,
                Some(2),
                1_100,
                &[(0, 1)],
                &[],
            ),
            1_100
        ),
        Err(MarketDataError::NonPositivePrice { price_paise: 0 })
    );
    // SHARP EDGE: a qty == 0 removal still requires a positive price.
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "LVL",
                SourceClass::Synthetic,
                Some(2),
                1_100,
                &[(0, 0)],
                &[],
            ),
            1_100
        ),
        Err(MarketDataError::NonPositivePrice { price_paise: 0 })
    );
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "LVL",
                SourceClass::Synthetic,
                Some(2),
                1_100,
                &[(100, -1)],
                &[],
            ),
            1_100
        ),
        Err(MarketDataError::NegativeQuantity { qty_shares: -1 })
    );
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "LVL",
                SourceClass::Synthetic,
                Some(2),
                1_100,
                &[],
                &[(102, -3)],
            ),
            1_100
        ),
        Err(MarketDataError::NegativeQuantity { qty_shares: -3 })
    );
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "LVL",
                SourceClass::Synthetic,
                Some(2),
                1_100,
                &[(100, 1), (100, 2)],
                &[],
            ),
            1_100
        ),
        Err(MarketDataError::DuplicatePriceLevel {
            side: BookSide::Bid,
            price_paise: 100,
        })
    );
    // Every rejection above was atomic: sequence, book, and mark unchanged.
    assert_eq!(
        n.stream_state("s1", "LVL"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 2
        }
    );
    assert_eq!(n.mark("s1", "LVL").unwrap().bid(), Some(Price(100)));
    assert_eq!(n.book("s1", "LVL").unwrap().bid_len(), 1);
    // The valid delta with the unused sequence still applies.
    n.normalize(
        delta(
            "s1",
            "LVL",
            SourceClass::Synthetic,
            Some(2),
            1_100,
            &[(101, 1)],
            &[],
        ),
        1_100,
    )
    .unwrap();
    assert_eq!(
        n.stream_state("s1", "LVL"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 3
        }
    );
    assert_eq!(n.mark("s1", "LVL").unwrap().bid(), Some(Price(101)));

    // Trade validation precedes the MissingSnapshot lookup (no key is created).
    let mut fresh = Normalizer::new(MarketDataConfig::default());
    assert_eq!(
        fresh.normalize(
            trade("s1", "TR", SourceClass::Synthetic, None, 1_000, 100, 0),
            1_000
        ),
        Err(MarketDataError::NonPositiveTradeQuantity { qty_shares: 0 })
    );
    assert_eq!(
        fresh.normalize(
            trade("s1", "TR", SourceClass::Synthetic, None, 1_000, 100, -5),
            1_000
        ),
        Err(MarketDataError::NonPositiveTradeQuantity { qty_shares: -5 })
    );
    assert_eq!(
        fresh.normalize(
            trade("s1", "TR", SourceClass::Synthetic, None, 1_000, 0, 5),
            1_000
        ),
        Err(MarketDataError::NonPositivePrice { price_paise: 0 })
    );
    assert_eq!(fresh.stream_state("s1", "TR"), StreamStateView::Missing);
    assert_eq!(fresh.stream_count(), 0);
}

// ---------------------------------------------------------------------------
// 4. Stale source time boundary at DEFAULT_MAX_MARK_AGE_MS.
// ---------------------------------------------------------------------------

#[test]
fn stale_source_time_boundary_at_default_max_mark_age() {
    assert_eq!(DEFAULT_MAX_MARK_AGE_MS, 10_000);
    let mut n = Normalizer::new(MarketDataConfig::default());
    assert_eq!(n.config().max_mark_age_ms(), DEFAULT_MAX_MARK_AGE_MS);

    // contracts.rs:1118-1119 rejects only when `age_ms > max_mark_age_ms`,
    // so age == max_mark_age_ms is accepted (inclusive boundary).
    let out = n
        .normalize(
            snapshot(
                "s1",
                "EDGE",
                SourceClass::Synthetic,
                None,
                1_000,
                &[(100, 1)],
                &[(102, 1)],
                None,
            ),
            1_000 + DEFAULT_MAX_MARK_AGE_MS,
        )
        .unwrap();
    assert!(out.usable_mark_available);
    let mark = n.mark("s1", "EDGE").unwrap();
    assert_eq!(mark.source_time_ms(), 1_000);
    assert!(mark.is_fresh_at(1_000 + DEFAULT_MAX_MARK_AGE_MS));
    assert_eq!(
        mark.quality_at(1_000 + DEFAULT_MAX_MARK_AGE_MS + 1),
        MarkQuality::Stale
    );

    // age == max_mark_age_ms + 1 is rejected with exact age and bound.
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "OVER",
                SourceClass::Synthetic,
                None,
                1_000,
                &[(100, 1)],
                &[(102, 1)],
                None,
            ),
            1_000 + DEFAULT_MAX_MARK_AGE_MS + 1,
        ),
        Err(MarketDataError::StaleSourceTime {
            age_ms: DEFAULT_MAX_MARK_AGE_MS + 1,
            max_mark_age_ms: DEFAULT_MAX_MARK_AGE_MS,
        })
    );
    assert_eq!(n.stream_state("s1", "OVER"), StreamStateView::Missing);
    assert!(n.mark("s1", "OVER").is_none());

    // Same boundary on a sequenced delta; the rejected delta keeps its sequence.
    n.normalize(
        snapshot(
            "s1",
            "DSEQ",
            SourceClass::Synthetic,
            Some(1),
            1_000,
            &[(100, 1)],
            &[(102, 1)],
            None,
        ),
        1_000,
    )
    .unwrap();
    n.normalize(
        delta(
            "s1",
            "DSEQ",
            SourceClass::Synthetic,
            Some(2),
            2_000,
            &[(101, 1)],
            &[],
        ),
        2_000 + DEFAULT_MAX_MARK_AGE_MS,
    )
    .unwrap();
    assert_eq!(
        n.stream_state("s1", "DSEQ"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 3
        }
    );
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "DSEQ",
                SourceClass::Synthetic,
                Some(3),
                2_001,
                &[(99, 1)],
                &[],
            ),
            2_001 + DEFAULT_MAX_MARK_AGE_MS + 1,
        ),
        Err(MarketDataError::StaleSourceTime {
            age_ms: DEFAULT_MAX_MARK_AGE_MS + 1,
            max_mark_age_ms: DEFAULT_MAX_MARK_AGE_MS,
        })
    );
    assert_eq!(
        n.stream_state("s1", "DSEQ"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 3
        }
    );
    assert_eq!(n.mark("s1", "DSEQ").unwrap().bid(), Some(Price(101)));

    // Stale rejection (step 3) precedes structural level validation (step 4).
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "ORDER",
                SourceClass::Synthetic,
                None,
                1_000,
                &[(100, 1), (100, 2)],
                &[(102, 1)],
                None,
            ),
            1_000 + DEFAULT_MAX_MARK_AGE_MS + 1,
        ),
        Err(MarketDataError::StaleSourceTime {
            age_ms: DEFAULT_MAX_MARK_AGE_MS + 1,
            max_mark_age_ms: DEFAULT_MAX_MARK_AGE_MS,
        })
    );
    assert_eq!(n.stream_state("s1", "ORDER"), StreamStateView::Missing);

    // A configured bound is honoured identically (1_000 ms config).
    let mut tight = Normalizer::new(MarketDataConfig::new(1_000).unwrap());
    let out = tight
        .normalize(
            snapshot(
                "s1",
                "T1",
                SourceClass::Synthetic,
                None,
                5_000,
                &[(100, 1)],
                &[(102, 1)],
                None,
            ),
            6_000,
        )
        .unwrap();
    assert!(out.usable_mark_available);
    assert_eq!(
        tight
            .risk_snapshot_at("s1", "T1", 6_000)
            .unwrap()
            .max_mark_age_ms(),
        1_000
    );
    assert_eq!(
        tight.normalize(
            snapshot(
                "s1",
                "T2",
                SourceClass::Synthetic,
                None,
                5_000,
                &[(100, 1)],
                &[(102, 1)],
                None,
            ),
            6_001,
        ),
        Err(MarketDataError::StaleSourceTime {
            age_ms: 1_001,
            max_mark_age_ms: 1_000,
        })
    );
}

// ---------------------------------------------------------------------------
// 5. Future source timestamps are rejected, never clamped.
// ---------------------------------------------------------------------------

#[test]
fn future_source_timestamps_rejected_never_clamped() {
    let mut n = Normalizer::new(MarketDataConfig::default());

    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "FUT",
                SourceClass::Synthetic,
                None,
                2_000,
                &[(100, 1)],
                &[(102, 1)],
                None,
            ),
            1_000,
        ),
        Err(MarketDataError::FutureSourceTime {
            source_time_ms: 2_000,
            risk_now_ms: 1_000,
        })
    );
    // Rejected at step 2, so no state, no mark, no instrument registration.
    assert_eq!(n.stream_state("s1", "FUT"), StreamStateView::Missing);
    assert!(n.mark("s1", "FUT").is_none());
    assert_eq!(n.registered_instrument_count(), 0);
    assert_eq!(n.stream_count(), 0);

    // One millisecond into the future is still rejected (no clamp to risk_now).
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "FUT1",
                SourceClass::Synthetic,
                None,
                1_001,
                &[(100, 1)],
                &[(102, 1)],
                None,
            ),
            1_000,
        ),
        Err(MarketDataError::FutureSourceTime {
            source_time_ms: 1_001,
            risk_now_ms: 1_000,
        })
    );

    // source_time_ms == risk_now_ms is accepted (age 0).
    n.normalize(
        snapshot(
            "s1",
            "EQ",
            SourceClass::Synthetic,
            Some(1),
            1_000,
            &[(100, 1)],
            &[(102, 1)],
            None,
        ),
        1_000,
    )
    .unwrap();
    assert_eq!(n.mark("s1", "EQ").unwrap().source_time_ms(), 1_000);
    assert_eq!(
        n.risk_snapshot_at("s1", "EQ", 1_000)
            .unwrap()
            .timestamp_ms(),
        1_000
    );

    // Future delta on an active key: atomic rejection, sequence not consumed.
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "EQ",
                SourceClass::Synthetic,
                Some(2),
                1_500,
                &[(101, 1)],
                &[]
            ),
            1_400,
        ),
        Err(MarketDataError::FutureSourceTime {
            source_time_ms: 1_500,
            risk_now_ms: 1_400,
        })
    );
    assert_eq!(
        n.stream_state("s1", "EQ"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 2
        }
    );
    assert_eq!(n.mark("s1", "EQ").unwrap().bid(), Some(Price(100)));
    // The same delta succeeds once risk_now reaches its source time.
    n.normalize(
        delta(
            "s1",
            "EQ",
            SourceClass::Synthetic,
            Some(2),
            1_500,
            &[(101, 1)],
            &[],
        ),
        1_500,
    )
    .unwrap();
    assert_eq!(
        n.stream_state("s1", "EQ"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 3
        }
    );
    assert_eq!(n.mark("s1", "EQ").unwrap().bid(), Some(Price(101)));

    // Future check (step 2) precedes level validation and the MissingSnapshot lookup.
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "FUTBAD",
                SourceClass::Synthetic,
                None,
                2_000,
                &[(0, 1)],
                &[(102, 1)],
                None,
            ),
            1_000,
        ),
        Err(MarketDataError::FutureSourceTime {
            source_time_ms: 2_000,
            risk_now_ms: 1_000,
        })
    );
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "MISSING",
                SourceClass::Synthetic,
                None,
                2_000,
                &[(100, 1)],
                &[],
            ),
            1_000,
        ),
        Err(MarketDataError::FutureSourceTime {
            source_time_ms: 2_000,
            risk_now_ms: 1_000,
        })
    );
    assert_eq!(n.stream_state("s1", "FUTBAD"), StreamStateView::Missing);
    assert_eq!(n.stream_state("s1", "MISSING"), StreamStateView::Missing);
}

// ---------------------------------------------------------------------------
// 6. SourceClass variants: Synthetic vs HistoricalLocal vs UnknownSource.
// ---------------------------------------------------------------------------

#[test]
fn source_class_synthetic_and_historical_are_uniform_unknown_never_acts() {
    // Synthetic and HistoricalLocal take exactly the same book/mark path in
    // production (no branch differs); the only difference is the provenance
    // tag carried through to the mark and risk snapshot.
    let mut n = Normalizer::new(MarketDataConfig::default());
    let syn = n
        .normalize(
            snapshot(
                "s1",
                "SYN",
                SourceClass::Synthetic,
                Some(7),
                1_000,
                &[(99_900, 10)],
                &[(100_100, 5)],
                None,
            ),
            1_000,
        )
        .unwrap();
    let hist = n
        .normalize(
            snapshot(
                "s2",
                "HIST",
                SourceClass::HistoricalLocal,
                Some(7),
                1_000,
                &[(99_900, 10)],
                &[(100_100, 5)],
                None,
            ),
            1_000,
        )
        .unwrap();
    assert_eq!(syn, hist);
    assert_eq!(
        syn,
        NormalizationOutcome {
            kind: AppliedKind::Snapshot,
            sequence: Some(7),
            usable_mark_available: true,
        }
    );

    let syn_mark = n.mark("s1", "SYN").unwrap();
    let hist_mark = n.mark("s2", "HIST").unwrap();
    assert_eq!(syn_mark.price(), hist_mark.price());
    // (99_900 + 100_100) / 2 = 100_000.
    assert_eq!(syn_mark.price(), Price(100_000));
    assert_eq!(syn_mark.bid(), hist_mark.bid());
    assert_eq!(syn_mark.ask(), hist_mark.ask());
    assert_eq!(syn_mark.source_time_ms(), hist_mark.source_time_ms());
    assert_eq!(syn_mark.quality_at(11_000), hist_mark.quality_at(11_000));
    assert_eq!(syn_mark.quality_at(11_000), MarkQuality::Fresh);
    assert_eq!(syn_mark.quality_at(11_001), MarkQuality::Stale);
    assert_eq!(hist_mark.quality_at(11_001), MarkQuality::Stale);
    assert_eq!(syn_mark.source_class(), SourceClass::Synthetic);
    assert_eq!(hist_mark.source_class(), SourceClass::HistoricalLocal);
    assert_eq!(n.stream_state("s1", "SYN"), n.stream_state("s2", "HIST"));
    assert_eq!(
        n.stream_state("s2", "HIST"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 8
        }
    );

    let syn_risk = n.risk_snapshot_at("s1", "SYN", 1_500).unwrap();
    let hist_risk = n.risk_snapshot_at("s2", "HIST", 1_500).unwrap();
    assert_eq!(syn_risk.price(), hist_risk.price());
    assert_eq!(syn_risk.bid(), hist_risk.bid());
    assert_eq!(syn_risk.ask(), hist_risk.ask());
    assert_eq!(syn_risk.quality(), hist_risk.quality());
    assert_eq!(syn_risk.source_class(), SourceClass::Synthetic);
    assert_eq!(hist_risk.source_class(), SourceClass::HistoricalLocal);

    // UnknownSource is rejected at step 1 for every event kind, before any
    // other check (future time, invalid levels, missing state), with no mutation.
    let mut u = Normalizer::new(MarketDataConfig::default());
    assert_eq!(
        u.normalize(
            snapshot(
                "s1",
                "UNK",
                SourceClass::UnknownSource,
                None,
                2_000,
                &[(0, 1)],
                &[(102, 1)],
                None,
            ),
            1_000,
        ),
        Err(MarketDataError::UnknownSource)
    );
    assert_eq!(
        u.normalize(
            delta(
                "s1",
                "UNK",
                SourceClass::UnknownSource,
                None,
                1_000,
                &[(100, 1)],
                &[],
            ),
            1_000,
        ),
        Err(MarketDataError::UnknownSource)
    );
    assert_eq!(
        u.normalize(
            trade("s1", "UNK", SourceClass::UnknownSource, None, 1_000, 100, 1,),
            1_000,
        ),
        Err(MarketDataError::UnknownSource)
    );
    assert_eq!(u.stream_state("s1", "UNK"), StreamStateView::Missing);
    assert_eq!(u.stream_count(), 0);
    assert_eq!(u.registered_instrument_count(), 0);

    // UnknownSource on an active key is still step-1 UnknownSource (not
    // SourceClassMismatch) and leaves the stored mark untouched.
    u.normalize(
        snapshot(
            "s1",
            "ACT",
            SourceClass::Synthetic,
            Some(1),
            1_000,
            &[(100, 1)],
            &[(102, 1)],
            None,
        ),
        1_000,
    )
    .unwrap();
    let mark_before = u.mark("s1", "ACT").unwrap().clone();
    assert_eq!(
        u.normalize(
            delta(
                "s1",
                "ACT",
                SourceClass::UnknownSource,
                Some(2),
                1_100,
                &[(100, 2)],
                &[],
            ),
            1_100,
        ),
        Err(MarketDataError::UnknownSource)
    );
    assert_eq!(
        u.stream_state("s1", "ACT"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 2
        }
    );
    assert_eq!(u.mark("s1", "ACT").unwrap(), &mark_before);

    // First applied event binds the key's class; a different class on the same
    // key is rejected with the expected/got pair.
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "SYN",
                SourceClass::HistoricalLocal,
                Some(8),
                1_100,
                &[(99_900, 11)],
                &[],
            ),
            1_100,
        ),
        Err(MarketDataError::SourceClassMismatch {
            stream_id: "s1".to_owned(),
            instrument_id: "SYN".to_owned(),
            expected: SourceClass::Synthetic,
            got: SourceClass::HistoricalLocal,
        })
    );
    assert_eq!(
        n.stream_state("s1", "SYN"),
        StreamStateView::ActiveSequenced {
            expected_next_seq: 8
        }
    );
    assert_eq!(n.mark("s1", "SYN").unwrap().bid(), Some(Price(99_900)));

    // SHARP EDGE (contracts.rs:670-675): gap invalidation clears the book/mark
    // but keeps `bound_source_class`, so a class switch is rejected even while
    // the key is InvalidatedGap.
    assert_eq!(
        n.normalize(
            delta(
                "s1",
                "SYN",
                SourceClass::Synthetic,
                Some(99),
                1_200,
                &[(99_900, 11)],
                &[],
            ),
            1_200,
        ),
        Err(MarketDataError::SequenceGap {
            expected: 8,
            got: 99,
        })
    );
    assert_eq!(n.stream_state("s1", "SYN"), StreamStateView::InvalidatedGap);
    assert_eq!(
        n.normalize(
            snapshot(
                "s1",
                "SYN",
                SourceClass::HistoricalLocal,
                Some(100),
                1_300,
                &[(99_900, 10)],
                &[(100_100, 5)],
                None,
            ),
            1_300,
        ),
        Err(MarketDataError::SourceClassMismatch {
            stream_id: "s1".to_owned(),
            instrument_id: "SYN".to_owned(),
            expected: SourceClass::Synthetic,
            got: SourceClass::HistoricalLocal,
        })
    );
    assert_eq!(n.stream_state("s1", "SYN"), StreamStateView::InvalidatedGap);
    assert!(n.mark("s1", "SYN").is_none());
    n.normalize(
        snapshot(
            "s1",
            "SYN",
            SourceClass::Synthetic,
            Some(100),
            1_300,
            &[(99_900, 10)],
            &[(100_100, 5)],
            None,
        ),
        1_300,
    )
    .unwrap();
    assert_eq!(
        n.mark("s1", "SYN").unwrap().source_class(),
        SourceClass::Synthetic
    );

    // The class binding is per (stream, instrument) key: the same instrument id
    // on another stream may bind a different class without conflict.
    n.normalize(
        snapshot(
            "s2",
            "SYN",
            SourceClass::HistoricalLocal,
            None,
            1_000,
            &[(200, 1)],
            &[(202, 1)],
            None,
        ),
        1_000,
    )
    .unwrap();
    assert_eq!(
        n.mark("s2", "SYN").unwrap().source_class(),
        SourceClass::HistoricalLocal
    );
    assert_eq!(n.mark("s2", "SYN").unwrap().price(), Price(201));
    assert_eq!(
        n.mark("s1", "SYN").unwrap().source_class(),
        SourceClass::Synthetic
    );
}

// ---------------------------------------------------------------------------
// 7. risk_snapshot_at availability, expiry boundary, and key isolation.
// ---------------------------------------------------------------------------

#[test]
fn risk_snapshot_at_availability_expiry_and_key_isolation() {
    let mut n = Normalizer::new(MarketDataConfig::default());
    // Nothing normalized yet: no mark and no risk snapshot.
    assert!(n.mark("s1", "AAA").is_none());
    assert!(n.usable_mark_at("s1", "AAA", 1_000).is_none());
    assert!(n.risk_snapshot_at("s1", "AAA", 1_000).is_none());

    n.normalize(
        snapshot(
            "s1",
            "AAA",
            SourceClass::Synthetic,
            None,
            1_000,
            &[(100, 1)],
            &[(102, 1)],
            None,
        ),
        1_200,
    )
    .unwrap();
    n.normalize(
        snapshot(
            "s2",
            "AAA",
            SourceClass::Synthetic,
            None,
            2_000,
            &[(200, 1)],
            &[(202, 1)],
            None,
        ),
        2_000,
    )
    .unwrap();
    n.normalize(
        snapshot(
            "s1",
            "BBB",
            SourceClass::Synthetic,
            None,
            1_500,
            &[(300, 1)],
            &[(302, 1)],
            None,
        ),
        1_500,
    )
    .unwrap();

    // Present while fresh; fields derive from the mark, timestamp == source time.
    let risk = n.risk_snapshot_at("s1", "AAA", 1_200).unwrap();
    assert_eq!(risk.stream_id().as_str(), "s1");
    assert_eq!(risk.instrument_id_str(), "AAA");
    assert_eq!(risk.price(), Price(101));
    assert_eq!(risk.bid(), Some(Price(100)));
    assert_eq!(risk.ask(), Some(Price(102)));
    assert_eq!(risk.timestamp_ms(), 1_000);
    assert_eq!(risk.source_time_ms(), 1_000);
    // normalized_at_risk_ms is the normalize-time risk clock, not query time.
    assert_eq!(risk.normalized_at_risk_ms(), 1_200);
    assert_eq!(risk.quality(), MarkQuality::Fresh);
    assert_eq!(risk.max_mark_age_ms(), DEFAULT_MAX_MARK_AGE_MS);
    assert_eq!(risk.source_class(), SourceClass::Synthetic);
    assert_eq!(
        n.risk_snapshot_at("s1", "AAA", 5_000)
            .unwrap()
            .normalized_at_risk_ms(),
        1_200
    );

    // Exact expiry boundary as risk_now_ms advances: age == max is still fresh
    // (mark.quality_at uses `age <= max`), one ms later it is unavailable.
    assert!(n.risk_snapshot_at("s1", "AAA", 11_000).is_some());
    assert!(n.risk_snapshot_at("s1", "AAA", 11_001).is_none());
    assert!(n.usable_mark_at("s1", "AAA", 11_001).is_none());
    // The stored mark still exists and reports Stale; queries never renew it.
    let stored = n.mark("s1", "AAA").unwrap();
    assert_eq!(stored.quality_at(11_001), MarkQuality::Stale);
    assert_eq!(stored.source_time_ms(), 1_000);
    assert!(n.risk_snapshot_at("s1", "AAA", 11_000).is_some());
    assert!(n.risk_snapshot_at("s1", "AAA", 11_001).is_none());

    // SHARP EDGE (contracts.rs:528-542, 1379-1387): a risk clock behind the
    // source time yields `None` (quality FutureSourceTime), not an error.
    assert_eq!(stored.quality_at(999), MarkQuality::FutureSourceTime);
    assert_eq!(stored.age_ms_at(999), None);
    assert!(n.risk_snapshot_at("s1", "AAA", 999).is_none());

    // Isolation per (stream_id, instrument_id): each key expires on its anchor.
    assert!(n.risk_snapshot_at("s1", "AAA", 11_001).is_none());
    let s2 = n.risk_snapshot_at("s2", "AAA", 11_001).unwrap();
    assert_eq!(s2.timestamp_ms(), 2_000);
    assert_eq!(s2.price(), Price(201));
    assert!(n.risk_snapshot_at("s2", "AAA", 12_000).is_some());
    assert!(n.risk_snapshot_at("s2", "AAA", 12_001).is_none());
    let bbb = n.risk_snapshot_at("s1", "BBB", 11_001).unwrap();
    assert_eq!(bbb.price(), Price(301));
    assert_eq!(bbb.timestamp_ms(), 1_500);
    assert!(n.risk_snapshot_at("s1", "BBB", 11_500).is_some());
    assert!(n.risk_snapshot_at("s1", "BBB", 11_501).is_none());

    // Unknown or never-registered keys never yield snapshots (plain map miss).
    assert!(n.risk_snapshot_at("s3", "AAA", 1_000).is_none());
    assert!(n.risk_snapshot_at("s1", "ZZZ", 1_000).is_none());
    assert!(n.risk_snapshot_at("s1", "", 1_000).is_none());
}

// ---------------------------------------------------------------------------
// 8. Deterministic replay and non-monotonic risk_now_ms.
// ---------------------------------------------------------------------------

/// Deterministic script entries: `(event, normalize risk_now_ms, query risk_now_ms)`.
fn replay_script() -> Vec<(SourceEvent, RiskTimeMs, RiskTimeMs)> {
    vec![
        (
            snapshot(
                "r1",
                "DET",
                SourceClass::Synthetic,
                Some(10),
                1_000,
                &[(99_900, 10)],
                &[(100_100, 5)],
                Some((100_000, 2)),
            ),
            1_100,
            1_100,
        ),
        (
            delta(
                "r1",
                "DET",
                SourceClass::Synthetic,
                Some(11),
                1_200,
                &[(99_950, 4)],
                &[],
            ),
            1_250,
            1_300,
        ),
        (
            trade(
                "r1",
                "DET",
                SourceClass::Synthetic,
                Some(12),
                1_400,
                100_010,
                1,
            ),
            1_400,
            1_400,
        ),
        (
            delta(
                "r1",
                "DET",
                SourceClass::Synthetic,
                Some(13),
                1_500,
                &[(99_950, 0)],
                &[(100_050, 3)],
            ),
            1_600,
            1_700,
        ),
        (
            delta(
                "r1",
                "DET",
                SourceClass::Synthetic,
                Some(99),
                1_800,
                &[(99_000, 1)],
                &[],
            ),
            1_800,
            1_800,
        ),
        (
            snapshot(
                "r1",
                "DET",
                SourceClass::Synthetic,
                Some(20),
                2_000,
                &[(200, 1)],
                &[(202, 1)],
                None,
            ),
            2_000,
            2_100,
        ),
    ]
}

fn run_replay() -> (
    Vec<Result<NormalizationOutcome, MarketDataError>>,
    Vec<Option<RiskMarkSnapshot>>,
) {
    let mut n = Normalizer::new(MarketDataConfig::default());
    let mut outcomes = Vec::new();
    let mut snapshots = Vec::new();
    for (event, risk_now_ms, query_risk_now_ms) in replay_script() {
        outcomes.push(n.normalize(event, risk_now_ms));
        snapshots.push(n.risk_snapshot_at("r1", "DET", query_risk_now_ms));
    }
    (outcomes, snapshots)
}

#[test]
fn deterministic_replay_and_non_monotonic_risk_clock() {
    // Two fresh Normalizers fed the identical script produce identical outcomes,
    // identical RiskMarkSnapshot values, and byte-identical serialized output.
    let (outcomes_a, snaps_a) = run_replay();
    let (outcomes_b, snaps_b) = run_replay();
    assert_eq!(outcomes_a, outcomes_b);
    assert_eq!(snaps_a, snaps_b);
    assert_eq!(
        serde_json::to_string(&snaps_a).unwrap(),
        serde_json::to_string(&snaps_b).unwrap()
    );

    // Sanity-check the script itself so the equality above is not vacuous.
    assert_eq!(outcomes_a.len(), 6);
    assert_eq!(
        outcomes_a[0],
        Ok(NormalizationOutcome {
            kind: AppliedKind::Snapshot,
            sequence: Some(10),
            usable_mark_available: true,
        })
    );
    assert_eq!(
        outcomes_a[1],
        Ok(NormalizationOutcome {
            kind: AppliedKind::Delta,
            sequence: Some(11),
            usable_mark_available: true,
        })
    );
    assert_eq!(
        outcomes_a[2],
        Ok(NormalizationOutcome {
            kind: AppliedKind::Trade,
            sequence: Some(12),
            usable_mark_available: true,
        })
    );
    assert_eq!(
        outcomes_a[3],
        Ok(NormalizationOutcome {
            kind: AppliedKind::Delta,
            sequence: Some(13),
            usable_mark_available: true,
        })
    );
    assert_eq!(
        outcomes_a[4],
        Err(MarketDataError::SequenceGap {
            expected: 14,
            got: 99,
        })
    );
    assert_eq!(
        outcomes_a[5],
        Ok(NormalizationOutcome {
            kind: AppliedKind::Snapshot,
            sequence: Some(20),
            usable_mark_available: true,
        })
    );
    assert!(snaps_a[0].is_some());
    assert!(snaps_a[1].is_some());
    assert!(snaps_a[2].is_some());
    assert!(snaps_a[3].is_some());
    assert!(snaps_a[4].is_none()); // gap cleared the mark
    assert!(snaps_a[5].is_some());

    // Event 4 changed the book, so its mark anchors to its own source time.
    let snap4 = snaps_a[3].as_ref().unwrap();
    assert_eq!(snap4.timestamp_ms(), 1_500);
    assert_eq!(snap4.source_time_ms(), 1_500);
    assert_eq!(snap4.normalized_at_risk_ms(), 1_600);
    assert_eq!(snap4.quality(), MarkQuality::Fresh);
    // Bid 99_950 removed; 99_900 remains best bid. Ask 100_050 inserted ahead.
    assert_eq!(snap4.bid(), Some(Price(99_900)));
    assert_eq!(snap4.ask(), Some(Price(100_050)));
    // (99_900 + 100_050) = 199_950 -> exact half 99_975.
    assert_eq!(snap4.price(), Price(99_975));

    // normalize never requires risk_now_ms to be monotonic: it accepts a risk
    // clock that moves backwards as long as source_time_ms <= risk_now_ms.
    let mut n = Normalizer::new(MarketDataConfig::default());
    let out = n
        .normalize(
            snapshot(
                "m1",
                "MONO",
                SourceClass::Synthetic,
                None,
                1_000,
                &[(100, 1)],
                &[(102, 1)],
                None,
            ),
            5_000,
        )
        .unwrap();
    assert!(out.usable_mark_available);
    let mark = n.mark("m1", "MONO").unwrap();
    assert_eq!(mark.source_time_ms(), 1_000);
    assert_eq!(mark.normalized_at_risk_ms(), 5_000);

    // risk_now_ms regresses 5_000 -> 1_100; the delta is still accepted because
    // 1_100 >= source_time_ms (age 0). A qty bump changes the book and re-anchors.
    let out = n
        .normalize(
            delta(
                "m1",
                "MONO",
                SourceClass::Synthetic,
                None,
                1_100,
                &[(100, 2)],
                &[],
            ),
            1_100,
        )
        .unwrap();
    assert_eq!(
        out,
        NormalizationOutcome {
            kind: AppliedKind::Delta,
            sequence: None,
            usable_mark_available: true,
        }
    );
    let mark = n.mark("m1", "MONO").unwrap();
    assert_eq!(mark.source_time_ms(), 1_100);
    assert_eq!(mark.normalized_at_risk_ms(), 1_100);
    assert_eq!(mark.price(), Price(101)); // (100 + 102) / 2

    let risk = n.risk_snapshot_at("m1", "MONO", 1_100).unwrap();
    assert_eq!(risk.timestamp_ms(), 1_100);
    assert_eq!(risk.normalized_at_risk_ms(), 1_100);
    assert!(n.risk_snapshot_at("m1", "MONO", 1_099).is_none());
    assert!(n.risk_snapshot_at("m1", "MONO", 11_100).is_some());
    assert!(n.risk_snapshot_at("m1", "MONO", 11_101).is_none());
    // A later query at a larger risk clock still reports the normalize-time clock.
    assert_eq!(
        n.risk_snapshot_at("m1", "MONO", 5_000)
            .unwrap()
            .normalized_at_risk_ms(),
        1_100
    );

    // A risk clock behind the event's own source time is still rejected.
    assert_eq!(
        n.normalize(
            delta(
                "m1",
                "MONO",
                SourceClass::Synthetic,
                None,
                1_200,
                &[(100, 3)],
                &[],
            ),
            1_150,
        ),
        Err(MarketDataError::FutureSourceTime {
            source_time_ms: 1_200,
            risk_now_ms: 1_150,
        })
    );
    assert_eq!(n.mark("m1", "MONO").unwrap().source_time_ms(), 1_100);
    assert_eq!(n.book("m1", "MONO").unwrap().bids()[0].qty, Qty(2));
    n.normalize(
        delta(
            "m1",
            "MONO",
            SourceClass::Synthetic,
            None,
            1_200,
            &[(100, 3)],
            &[],
        ),
        1_200,
    )
    .unwrap();
    let mark = n.mark("m1", "MONO").unwrap();
    assert_eq!(mark.source_time_ms(), 1_200);
    assert_eq!(mark.normalized_at_risk_ms(), 1_200);
}
