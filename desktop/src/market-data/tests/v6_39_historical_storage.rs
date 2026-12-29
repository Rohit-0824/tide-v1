//! V6-39 historical-storage integration contracts (std-only, simulation-only).
//!
//! V6-39 ships the bounded in-memory CSV catalog plus the deterministic
//! storage-format comparison; Parquet/Arrow/DuckDB/Polars remain blocked by
//! the dependency freeze. There is no disk-persistence API in `historical.rs`,
//! so "reopen" is exercised by re-ingesting the canonical bytes into a fresh
//! ingestor/store and comparing canonical digests and replayed events.
//!
//! No filesystem paths, no network, no live data.

use market_data::historical::{
    default_storage_comparisons, DatasetStorageFormat, PublishGateError, ValidatedDatasetPublishGate,
};
use market_data::replay::ReplaySessionWindow;
use market_data::{
    sha256_hex, DatasetProvenance, HistoricalError, HistoricalIngestor, HistoricalStore, IngestOptions,
    InstrumentId, MAX_HISTORICAL_ROWS, OutOfOrderPolicy, SourceClass, SourceEvent, StorageQuota,
    StreamId, TimestampDomain,
};

const CSV_HEADER: &str = "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty";

fn row_line(index: usize) -> String {
    let receive = 1_000 + index as u64 * 100;
    let source = 900 + index as u64 * 100;
    format!("{receive},{source},10000,10010,100,120\n")
}

fn csv_for(rows: usize) -> String {
    let mut out = String::from(CSV_HEADER);
    out.push('\n');
    for index in 0..rows {
        out.push_str(&row_line(index));
    }
    out
}

/// Same data plus one consecutive duplicate after the second row, so the
/// canonical payload differs from the raw bytes (dedup, no false gap).
fn csv_with_one_duplicate(rows: usize) -> String {
    let mut out = String::from(CSV_HEADER);
    out.push('\n');
    for index in 0..rows {
        out.push_str(&row_line(index));
        if index == 1 {
            out.push_str(&row_line(index));
        }
    }
    out
}

fn options(dataset_id: &str) -> IngestOptions {
    IngestOptions {
        dataset_id: dataset_id.to_owned(),
        dataset_version: 1,
        instrument_id: InstrumentId::new("INFY-EQ").unwrap(),
        stream_id: StreamId::new("hist-v6-39").unwrap(),
        provenance: DatasetProvenance::new(
            "tide-local-research",
            SourceClass::HistoricalLocal,
            1_700_000_000_000,
            "simulation-only",
        )
        .unwrap(),
        session: ReplaySessionWindow {
            calendar_version: "nse-test-v1".to_owned(),
            open_ms: 500,
            entry_cutoff_ms: 5_000,
            close_ms: 6_000,
            verified_open_session: true,
        },
        max_gap_ms: 60_000,
        timestamp_domain: TimestampDomain::RelativeSyntheticMs,
        out_of_order: OutOfOrderPolicy::Reject,
        expected_raw_sha256: None,
    }
}

fn expected_signature(rows: usize) -> Vec<(u64, u64, u64, u64)> {
    (0..rows)
        .map(|index| {
            let receive = 1_000 + index as u64 * 100;
            let source = 900 + index as u64 * 100;
            (receive, source, 10_000, 10_010)
        })
        .collect()
}

fn event_signature(events: &[(u64, SourceEvent)]) -> Vec<(u64, u64, u64, u64)> {
    events
        .iter()
        .map(|(receive_ms, event)| match event {
            SourceEvent::Snapshot(snapshot) => (
                *receive_ms,
                snapshot.source_time_ms,
                snapshot.bids[0].price_paise as u64,
                snapshot.asks[0].price_paise as u64,
            ),
            other => panic!("expected snapshot, got {other:?}"),
        })
        .collect()
}

#[test]
fn write_segment_then_read_back_preserves_canonical_digest() {
    let csv = csv_for(4);
    let quota = StorageQuota::new(64 * 1024, 1_000, 4).unwrap();
    let ingestor = HistoricalIngestor::new(quota);
    let dataset = ingestor
        .ingest_csv_bytes(csv.as_bytes(), options("v639-roundtrip"))
        .unwrap();

    assert_eq!(dataset.manifest.raw_row_count, 4);
    assert_eq!(dataset.manifest.deduplicated_row_count, 4);
    assert_eq!(dataset.manifest.duplicate_count, 0);
    assert!(dataset.gaps.is_empty());
    assert_eq!(dataset.manifest.raw_sha256, sha256_hex(csv.as_bytes()));
    assert_eq!(
        dataset.manifest.canonical_sha256,
        sha256_hex(dataset.canonical_csv.as_slice())
    );
    dataset.manifest.verify_integrity().unwrap();

    let mut store = HistoricalStore::new(quota);
    store.insert(dataset.clone()).unwrap();
    assert_eq!(store.dataset_count(), 1);
    assert_eq!(store.total_bytes(), dataset.manifest.byte_size);

    let stored = store.get_manifest("v639-roundtrip").expect("dataset stored");
    assert_eq!(stored.canonical_sha256, dataset.manifest.canonical_sha256);
    assert_eq!(
        event_signature(&store.replay_events("v639-roundtrip").unwrap()),
        expected_signature(4)
    );

    let comparisons = store
        .storage_comparison("v639-roundtrip")
        .expect("comparison for stored dataset");
    assert_eq!(comparisons.len(), 5);
    assert_eq!(comparisons[0].format, DatasetStorageFormat::CsvSixColumn);
    assert!(comparisons[0].available_offline_zero_dep);
    let expected_bytes = u64::try_from(dataset.manifest.byte_size)
        .expect("fixture byte size fits the comparison API");
    assert_eq!(comparisons[0].estimated_bytes, expected_bytes);
    let expected_rows = u64::try_from(dataset.manifest.deduplicated_row_count)
        .expect("fixture row count fits the comparison API");
    assert_eq!(comparisons[0].row_count, expected_rows);
    assert_eq!(comparisons[0].memory_ceiling_bytes, 64 * 1024 * 1024);
    for blocked in &comparisons[1..] {
        assert!(!blocked.available_offline_zero_dep);
        assert!(blocked
            .blocked_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("BLOCKED_DEPENDENCY")));
    }
    assert_eq!(
        default_storage_comparisons(expected_bytes, expected_rows),
        comparisons
    );
    assert_eq!(store.storage_comparison("missing"), None);
}

#[test]
fn reingest_canonical_bytes_reopens_identically_with_stable_digest() {
    let raw = csv_with_one_duplicate(5);
    let quota = StorageQuota::new(64 * 1024, 1_000, 4).unwrap();
    let ingestor = HistoricalIngestor::new(quota);

    let first = ingestor
        .ingest_csv_bytes(raw.as_bytes(), options("v639-reopen"))
        .unwrap();
    assert_eq!(first.manifest.raw_row_count, 6);
    assert_eq!(first.manifest.deduplicated_row_count, 5);
    assert_eq!(first.manifest.duplicate_count, 1);
    assert!(first.gaps.is_empty());

    let second = ingestor
        .ingest_csv_bytes(raw.as_bytes(), options("v639-reopen"))
        .unwrap();
    assert_eq!(first, second, "identical inputs must produce identical manifests");

    // Reopen: the canonical bytes (already deduplicated) are re-ingested into a
    // fresh ingestor and stored in a fresh catalog.
    let reopened = ingestor
        .ingest_csv_bytes(first.canonical_csv.as_slice(), options("v639-reopen"))
        .unwrap();
    assert_eq!(reopened.canonical_csv, first.canonical_csv);
    assert_eq!(reopened.manifest.canonical_sha256, first.manifest.canonical_sha256);
    assert_eq!(reopened.manifest.deduplicated_row_count, first.manifest.deduplicated_row_count);
    assert_eq!(reopened.manifest.raw_row_count, 5);
    assert_eq!(reopened.manifest.duplicate_count, 0);
    assert_eq!(reopened.gaps, first.gaps);
    reopened.manifest.verify_integrity().unwrap();
    assert_ne!(reopened.manifest.raw_sha256, first.manifest.raw_sha256);

    let mut original_store = HistoricalStore::new(quota);
    original_store.insert(first.clone()).unwrap();
    let original_events = original_store.replay_events("v639-reopen").unwrap();

    let mut reopened_store = HistoricalStore::new(quota);
    reopened_store.insert(reopened).unwrap();
    assert_eq!(
        event_signature(&reopened_store.replay_events("v639-reopen").unwrap()),
        event_signature(&original_events)
    );
    assert_eq!(
        reopened_store.get_manifest("v639-reopen").unwrap().canonical_sha256,
        original_store.get_manifest("v639-reopen").unwrap().canonical_sha256
    );
}

#[test]
fn tamper_before_insert_is_rejected_and_publish_gate_is_fail_closed() {
    let csv = csv_for(3);
    let quota = StorageQuota::new(64 * 1024, 1_000, 4).unwrap();
    let ingestor = HistoricalIngestor::new(quota);

    let mut manifest_tampered = ingestor
        .ingest_csv_bytes(csv.as_bytes(), options("v639-tamper"))
        .unwrap();
    manifest_tampered.manifest.manifest_sha256 = "0".repeat(64);
    let mut manifest_store = HistoricalStore::new(quota);
    assert_eq!(
        manifest_store.insert(manifest_tampered),
        Err(HistoricalError::ManifestIntegrityMismatch)
    );

    let dataset = ingestor
        .ingest_csv_bytes(csv.as_bytes(), options("v639-tamper-fields"))
        .unwrap();
    let mut version_tampered = dataset.manifest.clone();
    version_tampered.dataset_version += 1;
    assert_eq!(
        version_tampered.verify_integrity(),
        Err(HistoricalError::ManifestIntegrityMismatch)
    );
    let mut row_count_tampered = dataset.manifest.clone();
    row_count_tampered.raw_row_count += 1;
    assert_eq!(
        row_count_tampered.verify_integrity(),
        Err(HistoricalError::ManifestIntegrityMismatch)
    );
    let mut canonical_tampered = dataset.manifest;
    canonical_tampered.canonical_sha256 = "0".repeat(64);
    assert_eq!(
        canonical_tampered.verify_integrity(),
        Err(HistoricalError::ManifestIntegrityMismatch)
    );

    let mut payload_tampered = ingestor
        .ingest_csv_bytes(csv.as_bytes(), options("v639-tamper"))
        .unwrap();
    let last = payload_tampered.canonical_csv.len() - 1;
    payload_tampered.canonical_csv[last] ^= 0x01;
    let mut payload_store = HistoricalStore::new(quota);
    assert_eq!(
        payload_store.insert(payload_tampered),
        Err(HistoricalError::CorruptStoredData)
    );

    let digest = sha256_hex(b"canonical-bytes");
    let gate = |canonical_sha256: &str, row_count: u64, byte_size: u64, monotonic: bool| {
        ValidatedDatasetPublishGate {
            canonical_sha256: canonical_sha256.to_owned(),
            row_count,
            byte_size,
            timestamps_monotonic: monotonic,
            source_class: SourceClass::HistoricalLocal,
        }
    };

    assert_eq!(gate(&digest, 3, 100, true).validate(100, 3), Ok(()));
    assert_eq!(
        gate(&digest, 3, 100, true).validate(99, 100),
        Err(PublishGateError::ByteQuotaExceeded { actual: 100, max: 99 })
    );
    assert_eq!(
        gate(&digest, 3, 100, true).validate(1024, 2),
        Err(PublishGateError::RowQuotaExceeded { actual: 3, max: 2 })
    );
    assert_eq!(
        gate(&digest, 0, 100, true).validate(1024, 100),
        Err(PublishGateError::EmptyDataset)
    );
    assert_eq!(
        gate(&digest, 3, 100, false).validate(1024, 100),
        Err(PublishGateError::NonMonotonicTimestamps)
    );
    let short = "0".repeat(63);
    assert_eq!(
        gate(&short, 3, 100, true).validate(1024, 100),
        Err(PublishGateError::InvalidDigest)
    );
    let long = "0".repeat(65);
    assert_eq!(
        gate(&long, 3, 100, true).validate(1024, 100),
        Err(PublishGateError::InvalidDigest)
    );
    let non_hex = "z".repeat(64);
    assert_eq!(
        gate(&non_hex, 3, 100, true).validate(1024, 100),
        Err(PublishGateError::InvalidDigest)
    );
    let unknown_source = ValidatedDatasetPublishGate {
        source_class: SourceClass::UnknownSource,
        ..gate(&digest, 3, 100, true)
    };
    assert_eq!(
        unknown_source.validate(1024, 100),
        Err(PublishGateError::UnknownSourceClass)
    );

    assert_eq!(
        StorageQuota::new(0, 100, 4).unwrap_err(),
        HistoricalError::InvalidQuota("max_bytes")
    );
    assert_eq!(
        StorageQuota::new(64 * 1024, 0, 4).unwrap_err(),
        HistoricalError::InvalidQuota("max_rows")
    );
    assert_eq!(
        StorageQuota::new(64 * 1024, 1_000, 0).unwrap_err(),
        HistoricalError::InvalidQuota("max_datasets")
    );
    assert_eq!(
        StorageQuota::new(64 * 1024, MAX_HISTORICAL_ROWS + 1, 4).unwrap_err(),
        HistoricalError::InvalidQuota("max_rows")
    );
}

#[test]
fn store_enforces_byte_row_and_dataset_quotas_on_insert() {
    let csv = csv_for(3);
    let ingest_quota = StorageQuota::new(64 * 1024, 1_000, 4).unwrap();
    let ingestor = HistoricalIngestor::new(ingest_quota);
    let dataset = ingestor
        .ingest_csv_bytes(csv.as_bytes(), options("v639-quota"))
        .unwrap();

    let tight_bytes = StorageQuota::new(dataset.canonical_csv.len() - 1, 1_000, 4).unwrap();
    let mut byte_store = HistoricalStore::new(tight_bytes);
    assert_eq!(
        byte_store.insert(dataset.clone()),
        Err(HistoricalError::QuotaExceeded("max_bytes"))
    );

    let tight_rows = StorageQuota::new(64 * 1024, 2, 4).unwrap();
    let mut row_store = HistoricalStore::new(tight_rows);
    assert_eq!(
        row_store.insert(dataset.clone()),
        Err(HistoricalError::QuotaExceeded("max_rows"))
    );

    let one_dataset = StorageQuota::new(64 * 1024, 1_000, 1).unwrap();
    let mut dataset_store = HistoricalStore::new(one_dataset);
    dataset_store.insert(dataset.clone()).unwrap();
    let second = ingestor
        .ingest_csv_bytes(csv.as_bytes(), options("v639-quota-2"))
        .unwrap();
    assert_eq!(
        dataset_store.insert(second),
        Err(HistoricalError::QuotaExceeded("max_datasets"))
    );

    let mut roomy = HistoricalStore::new(StorageQuota::new(64 * 1024, 1_000, 4).unwrap());
    roomy.insert(dataset.clone()).unwrap();
    assert_eq!(
        roomy.insert(dataset),
        Err(HistoricalError::DuplicateDataset("v639-quota".to_owned()))
    );
}

#[test]
fn ingest_rejects_empty_malformed_and_over_quota_bodies() {
    let quota = StorageQuota::new(64 * 1024, 2, 4).unwrap();
    let ingestor = HistoricalIngestor::new(quota);

    assert_eq!(
        ingestor
            .ingest_csv_bytes(
                b"now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n",
                options("v639-empty")
            )
            .unwrap_err(),
        HistoricalError::EmptyDataset
    );
    assert_eq!(
        ingestor
            .ingest_csv_bytes(b"wrong,header\n1,2,3,4,5,6\n", options("v639-header"))
            .unwrap_err(),
        HistoricalError::InvalidHeader
    );
    assert_eq!(
        ingestor
            .ingest_csv_bytes(csv_for(3).as_bytes(), options("v639-rows"))
            .unwrap_err(),
        HistoricalError::QuotaExceeded("max_rows")
    );

    let oversized = StorageQuota::new(csv_for(3).len() - 1, 1_000, 4).unwrap();
    let oversized_ingestor = HistoricalIngestor::new(oversized);
    assert_eq!(
        oversized_ingestor
            .ingest_csv_bytes(csv_for(3).as_bytes(), options("v639-bytes"))
            .unwrap_err(),
        HistoricalError::QuotaExceeded("max_bytes")
    );
}