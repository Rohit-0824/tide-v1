//! Contract tests for V6-11 historical market-data ingestion, manifests,
//! deduplication, gap reporting, quotas, and replay compatibility.

use market_data::replay::ReplaySessionWindow;
use market_data::{
    sha256_hex, DatasetProvenance, GapKind, HistoricalError, HistoricalIngestor, HistoricalStore,
    IngestOptions, InstrumentId, MarketDataConfig, Normalizer, OutOfOrderPolicy, SourceClass,
    StorageQuota, StreamId, TimestampDomain,
};
use std::path::Path;

fn session(open: u64, cutoff: u64, close: u64) -> ReplaySessionWindow {
    ReplaySessionWindow {
        calendar_version: "nse-test-v1".to_owned(),
        open_ms: open,
        entry_cutoff_ms: cutoff,
        close_ms: close,
        verified_open_session: true,
    }
}

fn opts(
    id: &str,
    session: ReplaySessionWindow,
    max_gap_ms: u64,
    domain: TimestampDomain,
    order: OutOfOrderPolicy,
    expected_sha: Option<String>,
) -> IngestOptions {
    IngestOptions {
        dataset_id: id.to_owned(),
        dataset_version: 1,
        instrument_id: InstrumentId::new("INFY-EQ").unwrap(),
        stream_id: StreamId::new("hist-1").unwrap(),
        provenance: DatasetProvenance::new(
            "nse-local-fixture",
            SourceClass::HistoricalLocal,
            1_700_000_000_000,
            "personal-local-research-only",
        )
        .unwrap(),
        session,
        max_gap_ms,
        timestamp_domain: domain,
        out_of_order: order,
        expected_raw_sha256: expected_sha,
    }
}

#[test]
fn valid_dataset_loads_preserves_provenance_and_feeds_normalizer() {
    let csv = concat!(
        "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n",
        "1700000001000,1700000000900,150000,150010,100,120\n",
        "1700000001500,1700000001400,150010,150020,80,90\n",
    );
    let quota = StorageQuota::new(64 * 1024, 1_000, 8).unwrap();
    let ingestor = HistoricalIngestor::new(quota);
    let ds = ingestor
        .ingest_csv_bytes(
            csv.as_bytes(),
            opts(
                "infy-2026-12",
                session(1_700_000_000_000, 1_700_000_050_000, 1_700_000_060_000),
                5_000,
                TimestampDomain::EpochMsSince2000,
                OutOfOrderPolicy::Reject,
                Some(sha256_hex(csv.as_bytes())),
            ),
        )
        .unwrap();

    assert_eq!(ds.manifest.raw_row_count, 2);
    assert_eq!(ds.manifest.deduplicated_row_count, 2);
    assert_eq!(ds.manifest.duplicate_count, 0);
    assert_eq!(ds.manifest.gap_count, 0);
    assert_eq!(ds.manifest.provenance.provider_id(), "nse-local-fixture");
    assert_eq!(ds.manifest.provenance.source_class(), SourceClass::HistoricalLocal);
    ds.manifest.verify_integrity().unwrap();

    let mut store = HistoricalStore::new(quota);
    store.insert(ds).unwrap();
    let events = store.replay_events("infy-2026-12").unwrap();
    assert_eq!(events.len(), 2);

    let mut normalizer = Normalizer::new(MarketDataConfig::new(5_000).unwrap());
    for (receive_ms, ev) in events {
        let out = normalizer.normalize(ev, receive_ms).unwrap();
        assert!(out.usable_mark_available);
    }
    let snap = normalizer
        .risk_snapshot_at("hist-1", "INFY-EQ", 1_700_000_001_500)
        .unwrap();
    assert_eq!(snap.bid().map(|p| p.0), Some(150010));
    assert_eq!(snap.ask().map(|p| p.0), Some(150020));
}

#[test]
fn identical_inputs_produce_deterministic_manifests_and_replay() {
    let csv = "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n1000,900,10000,10010,50,60\n2000,1900,10010,10020,40,70\n";
    let quota = StorageQuota::new(64 * 1024, 1_000, 4).unwrap();
    let ingestor = HistoricalIngestor::new(quota);
    let a = ingestor
        .ingest_csv_bytes(
            csv.as_bytes(),
            opts(
                "det-1",
                session(500, 5_000, 6_000),
                5_000,
                TimestampDomain::RelativeSyntheticMs,
                OutOfOrderPolicy::Reject,
                None,
            ),
        )
        .unwrap();
    let b = ingestor
        .ingest_csv_bytes(
            csv.as_bytes(),
            opts(
                "det-1",
                session(500, 5_000, 6_000),
                5_000,
                TimestampDomain::RelativeSyntheticMs,
                OutOfOrderPolicy::Reject,
                None,
            ),
        )
        .unwrap();
    assert_eq!(a.manifest, b.manifest);
    assert_eq!(a.canonical_csv, b.canonical_csv);
    assert_eq!(a.gaps, b.gaps);
}

#[test]
fn consecutive_exact_duplicates_dropped_without_false_gaps() {
    let csv = concat!(
        "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n",
        "1000,900,10000,10010,50,60\n",
        "1000,900,10000,10010,50,60\n",
        "1500,1400,10000,10010,50,60\n",
    );
    let ingestor = HistoricalIngestor::new(StorageQuota::new(64 * 1024, 1_000, 4).unwrap());
    let ds = ingestor
        .ingest_csv_bytes(
            csv.as_bytes(),
            opts(
                "dup-1",
                session(500, 5_000, 6_000),
                1_000,
                TimestampDomain::RelativeSyntheticMs,
                OutOfOrderPolicy::Reject,
                None,
            ),
        )
        .unwrap();
    assert_eq!(ds.manifest.raw_row_count, 3);
    assert_eq!(ds.manifest.deduplicated_row_count, 2);
    assert_eq!(ds.manifest.duplicate_count, 1);
    assert_eq!(ds.manifest.gap_count, 0);
}

#[test]
fn out_of_order_reject_and_deterministic_sort_comonotonic_check() {
    let comonotonic = concat!(
        "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n",
        "2000,1900,10010,10020,40,70\n",
        "1000,900,10000,10010,50,60\n",
    );
    let ingestor = HistoricalIngestor::new(StorageQuota::new(64 * 1024, 1_000, 4).unwrap());
    let err = ingestor
        .ingest_csv_bytes(
            comonotonic.as_bytes(),
            opts(
                "ooo-1",
                session(500, 5_000, 6_000),
                5_000,
                TimestampDomain::RelativeSyntheticMs,
                OutOfOrderPolicy::Reject,
                None,
            ),
        )
        .unwrap_err();
    assert_eq!(err, HistoricalError::TimeRegression(3));

    let sorted = ingestor
        .ingest_csv_bytes(
            comonotonic.as_bytes(),
            opts(
                "ooo-1",
                session(500, 5_000, 6_000),
                5_000,
                TimestampDomain::RelativeSyntheticMs,
                OutOfOrderPolicy::DeterministicSort,
                None,
            ),
        )
        .unwrap();
    assert_eq!(sorted.manifest.first_source_ms, 900);
    assert_eq!(sorted.manifest.last_source_ms, 1900);

    // Non-comonotonic: receive_ms increases while source_ms decreases.
    let bad = concat!(
        "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n",
        "1000,950,10000,10010,50,60\n",
        "2000,900,10010,10020,40,70\n",
    );
    assert_eq!(
        ingestor
            .ingest_csv_bytes(
                bad.as_bytes(),
                opts(
                    "ooo-2",
                    session(500, 5_000, 6_000),
                    5_000,
                    TimestampDomain::RelativeSyntheticMs,
                    OutOfOrderPolicy::DeterministicSort,
                    None,
                ),
            )
            .unwrap_err(),
        HistoricalError::NonComonotonicTimestamps
    );
}

#[test]
fn corruption_tampering_unknown_source_and_unix_seconds_fail_closed() {
    let ingestor = HistoricalIngestor::new(StorageQuota::new(64 * 1024, 1_000, 4).unwrap());
    let valid_csv = "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n1000,900,10000,10010,50,60\n";

    // Wrong SHA-256 fails closed.
    assert!(matches!(
        ingestor
            .ingest_csv_bytes(
                valid_csv.as_bytes(),
                opts(
                    "bad-sha",
                    session(500, 5_000, 6_000),
                    5_000,
                    TimestampDomain::RelativeSyntheticMs,
                    OutOfOrderPolicy::Reject,
                    Some("0".repeat(64)),
                ),
            )
            .unwrap_err(),
        HistoricalError::ChecksumMismatch { .. }
    ));

    // UnknownSource rejected at provenance construction.
    assert_eq!(
        DatasetProvenance::new("x", SourceClass::UnknownSource, 1, "note").unwrap_err(),
        HistoricalError::UnknownSource
    );

    // Unix seconds caught under EpochMsSince2000.
    let seconds_csv =
        "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n1700000001,1700000000,10000,10010,50,60\n";
    assert_eq!(
        ingestor
            .ingest_csv_bytes(
                seconds_csv.as_bytes(),
                opts(
                    "sec-1",
                    session(1_000, 2_000_000_000, 3_000_000_000),
                    5_000,
                    TimestampDomain::EpochMsSince2000,
                    OutOfOrderPolicy::Reject,
                    None,
                ),
            )
            .unwrap_err(),
        HistoricalError::TimestampBelowEpochFloor(2)
    );

    // Tampered manifest rejected by HistoricalStore::insert.
    let mut ds = ingestor
        .ingest_csv_bytes(
            valid_csv.as_bytes(),
            opts(
                "tamper-1",
                session(500, 5_000, 6_000),
                5_000,
                TimestampDomain::RelativeSyntheticMs,
                OutOfOrderPolicy::Reject,
                None,
            ),
        )
        .unwrap();
    ds.manifest.instrument_id = InstrumentId::new("TCS-EQ").unwrap();
    let mut store = HistoricalStore::new(StorageQuota::new(64 * 1024, 1_000, 4).unwrap());
    assert_eq!(
        store.insert(ds).unwrap_err(),
        HistoricalError::ManifestIntegrityMismatch
    );
}

#[test]
fn receive_gap_and_frozen_source_time_are_explicitly_reported() {
    let csv = concat!(
        "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n",
        "1000,900,10000,10010,50,60\n",
        "1500,900,10001,10011,50,60\n",
        "2500,900,10002,10012,50,60\n",
        "6000,5900,10010,10020,50,60\n",
    );
    let ingestor = HistoricalIngestor::new(StorageQuota::new(64 * 1024, 1_000, 4).unwrap());
    let ds = ingestor
        .ingest_csv_bytes(
            csv.as_bytes(),
            opts(
                "gap-1",
                session(500, 10_000, 12_000),
                1_000,
                TimestampDomain::RelativeSyntheticMs,
                OutOfOrderPolicy::Reject,
                None,
            ),
        )
        .unwrap();
    assert!(ds.gaps.iter().any(|g| g.kind == GapKind::FrozenSourceTime && g.delta_ms == 1_500));
    assert!(ds.gaps.iter().any(|g| g.kind == GapKind::ReceiveTimeGap && g.delta_ms == 3_500));
    assert_eq!(ds.manifest.gap_count, ds.gaps.len() as u64);
}

#[test]
fn storage_quotas_are_enforced_for_bytes_rows_and_datasets() {
    let csv = "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n1000,900,10000,10010,50,60\n2000,1900,10010,10020,50,60\n";

    let tiny_bytes = HistoricalIngestor::new(StorageQuota::new(32, 100, 4).unwrap());
    assert_eq!(
        tiny_bytes
            .ingest_csv_bytes(
                csv.as_bytes(),
                opts(
                    "q-bytes",
                    session(500, 5_000, 6_000),
                    5_000,
                    TimestampDomain::RelativeSyntheticMs,
                    OutOfOrderPolicy::Reject,
                    None,
                ),
            )
            .unwrap_err(),
        HistoricalError::QuotaExceeded("max_bytes")
    );

    let tiny_rows = HistoricalIngestor::new(StorageQuota::new(64 * 1024, 1, 4).unwrap());
    assert_eq!(
        tiny_rows
            .ingest_csv_bytes(
                csv.as_bytes(),
                opts(
                    "q-rows",
                    session(500, 5_000, 6_000),
                    5_000,
                    TimestampDomain::RelativeSyntheticMs,
                    OutOfOrderPolicy::Reject,
                    None,
                ),
            )
            .unwrap_err(),
        HistoricalError::QuotaExceeded("max_rows")
    );

    let one_ds_quota = StorageQuota::new(64 * 1024, 100, 1).unwrap();
    let ingestor = HistoricalIngestor::new(one_ds_quota);
    let mut store = HistoricalStore::new(one_ds_quota);
    let d1 = ingestor
        .ingest_csv_bytes(
            csv.as_bytes(),
            opts(
                "d1",
                session(500, 5_000, 6_000),
                5_000,
                TimestampDomain::RelativeSyntheticMs,
                OutOfOrderPolicy::Reject,
                None,
            ),
        )
        .unwrap();
    let d2 = ingestor
        .ingest_csv_bytes(
            csv.as_bytes(),
            opts(
                "d2",
                session(500, 5_000, 6_000),
                5_000,
                TimestampDomain::RelativeSyntheticMs,
                OutOfOrderPolicy::Reject,
                None,
            ),
        )
        .unwrap();
    store.insert(d1).unwrap();
    assert_eq!(
        store.insert(d2).unwrap_err(),
        HistoricalError::QuotaExceeded("max_datasets")
    );
}

#[test]
fn unc_and_device_paths_are_rejected_fail_closed() {
    let ingestor = HistoricalIngestor::new(StorageQuota::new(64 * 1024, 100, 4).unwrap());
    for bad in [
        r"\\server\share\tape.csv",
        r"\\?\C:\data\tape.csv",
        r"\\.\pipe\tide",
        "relative/tape.csv",
    ] {
        assert_eq!(
            ingestor
                .ingest_csv_file(
                    Path::new(bad),
                    opts(
                        "p1",
                        session(500, 5_000, 6_000),
                        5_000,
                        TimestampDomain::RelativeSyntheticMs,
                        OutOfOrderPolicy::Reject,
                        None,
                    ),
                )
                .unwrap_err(),
            HistoricalError::UnsafePath,
            "path={bad}"
        );
    }
}
