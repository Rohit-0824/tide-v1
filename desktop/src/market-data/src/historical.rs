//! Historical market-data ingestion, integrity manifests, gap reporting, and
//! bounded replay-compatible storage (V6-11).
//!
//! Storage-format evaluation (recorded 2026-12-23):
//! Parquet, Zstd, DuckDB, and Polars are **deferred to V6-39** until measured
//! multi-year archive scale justifies native C++/Arrow build dependencies and
//! lockfile expansion on the 8 GB RAM Windows GNU target. In V6-11, datasets
//! reuse the existing six-column CSV replay contract
//! (`now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty`) with zero new Cargo
//! dependencies and pure-Rust FIPS 180-4 SHA-256 verification.
//!
//! Safety invariants:
//! - `#![forbid(unsafe_code)]` (crate root).
//! - Rejects `SourceClass::UnknownSource`, non-positive/crossed L1 quotes,
//!   Unix-seconds timestamps under `TimestampDomain::EpochMsSince2000`,
//!   UNC/device paths, SHA-256 mismatches, and tampered manifests.
//! - Consecutive identical 6-tuples are deduplicated in O(1) memory so
//!   duplicate rows cannot distort liquidity or manufacture false gaps.
//! - `OutOfOrderPolicy::DeterministicSort` sorts by `(receive_ms, source_ms,
//!   ordinal)` and fails closed if `source_ms` is still not comonotonic.

use crate::contracts::{
    InstrumentId, PriceLevelInput, RawSnapshot, SourceClass, SourceEvent, StreamId,
};
use crate::replay::{ReplaySessionStatus, ReplaySessionWindow, MAX_TAPE_BYTES};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use thiserror::Error;

/// `2000-01-01T00:00:00Z` in epoch milliseconds. Catches accidental Unix-seconds
/// CSV timestamps (e.g. `1_700_000_000`) under `TimestampDomain::EpochMsSince2000`.
pub const MIN_HISTORICAL_EPOCH_MS: u64 = 946_684_800_000;
/// Maximum rows allowed by any `StorageQuota` (matches `replay::MAX_TAPE_ROWS`).
pub const MAX_HISTORICAL_ROWS: u64 = 1_000_000;
/// Maximum datasets allowed inside one `HistoricalStore`.
pub const MAX_HISTORICAL_DATASETS: usize = 256;
const CSV_HEADER: &str = "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty";
const MAX_LINE_BYTES: usize = 256;
const MAX_PRICE_PAISE: u64 = 100_000_000;
const MAX_QTY_SHARES: u64 = 1_000_000_000;

/// Explicit timestamp domain preventing accidental Unix-seconds ingestion.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimestampDomain {
    /// Wall-clock UTC epoch milliseconds (`>= 2000-01-01T00:00:00Z`).
    EpochMsSince2000,
    /// Relative deterministic synthetic timestamps (`>= 0`).
    RelativeSyntheticMs,
}

/// Handling policy for out-of-order CSV records.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutOfOrderPolicy {
    /// Default fail-closed policy: reject on any receive/source regression.
    Reject,
    /// Stable sort by `(receive_ms, source_ms, ordinal)` then verify that
    /// `source_ms` is comonotonic with `receive_ms` (else fail closed).
    DeterministicSort,
}

/// Classification of detected time anomalies inside a historical dataset.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GapKind {
    ReceiveTimeGap,
    FrozenSourceTime,
}

/// Explicit report entry for a detected gap or frozen-source interval.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GapReport {
    pub after_ordinal: u64,
    pub from_ms: u64,
    pub to_ms: u64,
    pub delta_ms: u64,
    pub kind: GapKind,
}

/// Bounded storage quota enforced during ingestion and catalog insertion.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageQuota {
    max_bytes: usize,
    max_rows: u64,
    max_datasets: usize,
}

impl StorageQuota {
    pub fn new(max_bytes: usize, max_rows: u64, max_datasets: usize) -> Result<Self, HistoricalError> {
        if max_bytes == 0 || max_bytes > MAX_TAPE_BYTES {
            return Err(HistoricalError::InvalidQuota("max_bytes"));
        }
        if max_rows == 0 || max_rows > MAX_HISTORICAL_ROWS {
            return Err(HistoricalError::InvalidQuota("max_rows"));
        }
        if max_datasets == 0 || max_datasets > MAX_HISTORICAL_DATASETS {
            return Err(HistoricalError::InvalidQuota("max_datasets"));
        }
        Ok(Self {
            max_bytes,
            max_rows,
            max_datasets,
        })
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn max_rows(&self) -> u64 {
        self.max_rows
    }

    pub fn max_datasets(&self) -> usize {
        self.max_datasets
    }
}

/// Provenance metadata bound to every ingested historical dataset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetProvenance {
    provider_id: String,
    source_class: SourceClass,
    ingested_at_ms: u64,
    license_note: String,
}

impl DatasetProvenance {
    pub fn new(
        provider_id: &str,
        source_class: SourceClass,
        ingested_at_ms: u64,
        license_note: &str,
    ) -> Result<Self, HistoricalError> {
        if provider_id.is_empty() || provider_id.len() > 64 {
            return Err(HistoricalError::InvalidProvenance("provider_id"));
        }
        if !source_class.may_yield_values() {
            return Err(HistoricalError::UnknownSource);
        }
        if license_note.is_empty() || license_note.len() > 256 {
            return Err(HistoricalError::InvalidProvenance("license_note"));
        }
        Ok(Self {
            provider_id: provider_id.to_owned(),
            source_class,
            ingested_at_ms,
            license_note: license_note.to_owned(),
        })
    }

    pub fn provider_id(&self) -> &str {
        &self.provider_id
    }

    pub fn source_class(&self) -> SourceClass {
        self.source_class
    }

    pub fn ingested_at_ms(&self) -> u64 {
        self.ingested_at_ms
    }

    pub fn license_note(&self) -> &str {
        &self.license_note
    }
}

/// One validated L1 historical observation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoricalRecord {
    pub receive_ms: u64,
    pub source_ms: u64,
    pub bid_paise: u64,
    pub ask_paise: u64,
    pub bid_qty: u64,
    pub ask_qty: u64,
    pub session_status: ReplaySessionStatus,
}

/// Tamper-evident dataset manifest binding raw bytes, canonical bytes,
/// instrument, stream, session window, and provenance metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetManifest {
    pub dataset_id: String,
    pub dataset_version: u32,
    pub instrument_id: InstrumentId,
    pub stream_id: StreamId,
    pub provenance: DatasetProvenance,
    pub session: ReplaySessionWindow,
    pub raw_row_count: u64,
    pub deduplicated_row_count: u64,
    pub duplicate_count: u64,
    pub gap_count: u64,
    pub byte_size: usize,
    pub first_source_ms: u64,
    pub last_source_ms: u64,
    pub raw_sha256: String,
    pub canonical_sha256: String,
    pub manifest_sha256: String,
}

impl DatasetManifest {
    /// Computes the canonical digest covering every manifest field except `manifest_sha256`.
    pub fn compute_digest(&self) -> String {
        let mut payload = String::with_capacity(512);
        payload.push_str("v1|");
        payload.push_str(&self.dataset_id);
        payload.push('|');
        payload.push_str(&self.dataset_version.to_string());
        payload.push('|');
        payload.push_str(self.instrument_id.as_str());
        payload.push('|');
        payload.push_str(self.stream_id.as_str());
        payload.push('|');
        payload.push_str(self.provenance.provider_id());
        payload.push('|');
        payload.push_str(&format!("{:?}", self.provenance.source_class()));
        payload.push('|');
        payload.push_str(&self.provenance.ingested_at_ms().to_string());
        payload.push('|');
        payload.push_str(self.provenance.license_note());
        payload.push('|');
        payload.push_str(&self.session.calendar_version);
        payload.push('|');
        payload.push_str(&self.session.open_ms.to_string());
        payload.push('|');
        payload.push_str(&self.session.entry_cutoff_ms.to_string());
        payload.push('|');
        payload.push_str(&self.session.close_ms.to_string());
        payload.push('|');
        payload.push_str(&self.session.verified_open_session.to_string());
        payload.push('|');
        payload.push_str(&self.raw_row_count.to_string());
        payload.push('|');
        payload.push_str(&self.deduplicated_row_count.to_string());
        payload.push('|');
        payload.push_str(&self.duplicate_count.to_string());
        payload.push('|');
        payload.push_str(&self.gap_count.to_string());
        payload.push('|');
        payload.push_str(&self.byte_size.to_string());
        payload.push('|');
        payload.push_str(&self.first_source_ms.to_string());
        payload.push('|');
        payload.push_str(&self.last_source_ms.to_string());
        payload.push('|');
        payload.push_str(&self.raw_sha256);
        payload.push('|');
        payload.push_str(&self.canonical_sha256);
        sha256_hex(payload.as_bytes())
    }

    pub fn verify_integrity(&self) -> Result<(), HistoricalError> {
        let expected = self.compute_digest();
        if self.manifest_sha256 != expected {
            return Err(HistoricalError::ManifestIntegrityMismatch);
        }
        Ok(())
    }
}

/// Result of a validated historical dataset ingestion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IngestedDataset {
    pub manifest: DatasetManifest,
    pub canonical_csv: Vec<u8>,
    pub gaps: Vec<GapReport>,
}

/// Error classification for historical data ingestion and storage operations.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum HistoricalError {
    #[error("invalid storage quota field: {0}")]
    InvalidQuota(&'static str),
    #[error("invalid dataset provenance field: {0}")]
    InvalidProvenance(&'static str),
    #[error("invalid dataset identifier")]
    InvalidDatasetId,
    #[error("unknown source provenance is rejected")]
    UnknownSource,
    #[error("invalid replay session contract")]
    InvalidSessionContract,
    #[error("invalid max_gap_ms: {0} (must be 1..=60000)")]
    InvalidMaxGap(u64),
    #[error("unsafe or non-local path rejected")]
    UnsafePath,
    #[error("i/o error reading historical file")]
    Io,
    #[error("storage quota exceeded: {0}")]
    QuotaExceeded(&'static str),
    #[error("checksum mismatch: expected={expected} actual={actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("manifest integrity hash mismatch")]
    ManifestIntegrityMismatch,
    #[error("invalid six-column CSV header")]
    InvalidHeader,
    #[error("empty historical dataset")]
    EmptyDataset,
    #[error("malformed record at line {0}")]
    MalformedRecord(u64),
    #[error("timestamp below epoch-ms minimum at line {0}")]
    TimestampBelowEpochFloor(u64),
    #[error("out-of-order timestamp regression at line {0}")]
    TimeRegression(u64),
    #[error("source timestamps remain non-comonotonic with receive timestamps after sort")]
    NonComonotonicTimestamps,
    #[error("duplicate dataset id: {0}")]
    DuplicateDataset(String),
    #[error("dataset not found: {0}")]
    DatasetNotFound(String),
    #[error("stored dataset bytes failed integrity verification")]
    CorruptStoredData,
}

/// Configuration for one `HistoricalIngestor` instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IngestOptions {
    pub dataset_id: String,
    pub dataset_version: u32,
    pub instrument_id: InstrumentId,
    pub stream_id: StreamId,
    pub provenance: DatasetProvenance,
    pub session: ReplaySessionWindow,
    pub max_gap_ms: u64,
    pub timestamp_domain: TimestampDomain,
    pub out_of_order: OutOfOrderPolicy,
    pub expected_raw_sha256: Option<String>,
}

/// Deterministic, bounded CSV ingestor producing replay-compatible datasets.
#[derive(Clone, Debug)]
pub struct HistoricalIngestor {
    quota: StorageQuota,
}

impl HistoricalIngestor {
    pub fn new(quota: StorageQuota) -> Self {
        Self { quota }
    }

    pub fn quota(&self) -> StorageQuota {
        self.quota
    }

    /// Reads an absolute local file once via a bounded `.take(max_bytes + 1)`
    /// handle. Rejects relative paths, UNC paths (`\\server\share`), and
    /// Windows device paths (`\\?\`, `\\.\`).
    pub fn ingest_csv_file(
        &self,
        path: &Path,
        options: IngestOptions,
    ) -> Result<IngestedDataset, HistoricalError> {
        let raw_path = path.to_string_lossy();
        if !path.is_absolute()
            || raw_path.starts_with("\\\\")
            || raw_path.starts_with("//")
        {
            return Err(HistoricalError::UnsafePath);
        }
        let file = File::open(path).map_err(|_| HistoricalError::Io)?;
        let mut bytes = Vec::new();
        let limit = (self.quota.max_bytes as u64).saturating_add(1);
        file.take(limit)
            .read_to_end(&mut bytes)
            .map_err(|_| HistoricalError::Io)?;
        if bytes.len() > self.quota.max_bytes {
            return Err(HistoricalError::QuotaExceeded("max_bytes"));
        }
        self.ingest_csv_bytes(&bytes, options)
    }

    /// Validates, deduplicates, checks gaps, and builds a tamper-evident
    /// canonical replay dataset from raw six-column CSV bytes.
    pub fn ingest_csv_bytes(
        &self,
        bytes: &[u8],
        options: IngestOptions,
    ) -> Result<IngestedDataset, HistoricalError> {
        if options.dataset_id.is_empty()
            || options.dataset_id.len() > 128
            || !options
                .dataset_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        {
            return Err(HistoricalError::InvalidDatasetId);
        }
        if !options.provenance.source_class().may_yield_values() {
            return Err(HistoricalError::UnknownSource);
        }
        options
            .session
            .validate()
            .map_err(|_| HistoricalError::InvalidSessionContract)?;
        if options.max_gap_ms == 0 || options.max_gap_ms > 60_000 {
            return Err(HistoricalError::InvalidMaxGap(options.max_gap_ms));
        }
        if bytes.len() > self.quota.max_bytes {
            return Err(HistoricalError::QuotaExceeded("max_bytes"));
        }
        let raw_sha256 = sha256_hex(bytes);
        if let Some(ref expected) = options.expected_raw_sha256 {
            let expected_lower = expected.to_ascii_lowercase();
            if raw_sha256 != expected_lower {
                return Err(HistoricalError::ChecksumMismatch {
                    expected: expected_lower,
                    actual: raw_sha256,
                });
            }
        }

        let text = std::str::from_utf8(bytes).map_err(|_| HistoricalError::InvalidHeader)?;
        let mut lines = text.split('\n');
        let header = lines
            .next()
            .ok_or(HistoricalError::InvalidHeader)?
            .trim_end_matches('\r');
        if header != CSV_HEADER {
            return Err(HistoricalError::InvalidHeader);
        }

        let mut parsed: Vec<(u64, HistoricalRecord)> = Vec::new();
        let mut raw_row_count: u64 = 0;
        let mut last_recv: Option<u64> = None;
        let mut last_src: Option<u64> = None;

        for (idx, raw_line) in lines.enumerate() {
            let line = raw_line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            let line_no = (idx as u64) + 2;
            if line.len() > MAX_LINE_BYTES {
                return Err(HistoricalError::QuotaExceeded("max_line_bytes"));
            }
            raw_row_count = raw_row_count
                .checked_add(1)
                .ok_or(HistoricalError::QuotaExceeded("max_rows"))?;
            if raw_row_count > self.quota.max_rows {
                return Err(HistoricalError::QuotaExceeded("max_rows"));
            }
            let rec = parse_record(line, line_no, options.timestamp_domain, &options.session)?;
            if options.out_of_order == OutOfOrderPolicy::Reject {
                if last_recv.is_some_and(|r| rec.receive_ms < r)
                    || last_src.is_some_and(|s| rec.source_ms < s)
                {
                    return Err(HistoricalError::TimeRegression(line_no));
                }
            }
            last_recv = Some(rec.receive_ms);
            last_src = Some(rec.source_ms);
            parsed.push((raw_row_count, rec));
        }

        if parsed.is_empty() {
            return Err(HistoricalError::EmptyDataset);
        }

        if options.out_of_order == OutOfOrderPolicy::DeterministicSort {
            parsed.sort_by_key(|(ord, rec)| (rec.receive_ms, rec.source_ms, *ord));
            let mut prev_src: Option<u64> = None;
            for (_, rec) in &parsed {
                if prev_src.is_some_and(|s| rec.source_ms < s) {
                    return Err(HistoricalError::NonComonotonicTimestamps);
                }
                prev_src = Some(rec.source_ms);
            }
        }

        // Consecutive identical 6-tuple deduplication (O(1) memory, no false gaps).
        let mut canonical_rows: Vec<HistoricalRecord> = Vec::with_capacity(parsed.len());
        let mut duplicate_count: u64 = 0;
        let mut gaps: Vec<GapReport> = Vec::new();
        let mut prev_key: Option<(u64, u64, u64, u64, u64, u64)> = None;
        let mut frozen_source_start_ms: Option<u64> = None;
        let mut prev_kept: Option<&HistoricalRecord> = None;

        for (_, rec) in parsed {
            let key = (
                rec.receive_ms,
                rec.source_ms,
                rec.bid_paise,
                rec.ask_paise,
                rec.bid_qty,
                rec.ask_qty,
            );
            if prev_key == Some(key) {
                duplicate_count = duplicate_count.saturating_add(1);
                continue;
            }
            prev_key = Some(key);

            if let Some(prev) = prev_kept {
                let ord = canonical_rows.len() as u64;
                let recv_delta = rec.receive_ms.saturating_sub(prev.receive_ms);
                if recv_delta > options.max_gap_ms {
                    gaps.push(GapReport {
                        after_ordinal: ord,
                        from_ms: prev.receive_ms,
                        to_ms: rec.receive_ms,
                        delta_ms: recv_delta,
                        kind: GapKind::ReceiveTimeGap,
                    });
                }
                if rec.source_ms == prev.source_ms {
                    let start = frozen_source_start_ms.unwrap_or(prev.receive_ms);
                    frozen_source_start_ms = Some(start);
                    let frozen_span = rec.receive_ms.saturating_sub(start);
                    if frozen_span > options.max_gap_ms {
                        gaps.push(GapReport {
                            after_ordinal: ord,
                            from_ms: start,
                            to_ms: rec.receive_ms,
                            delta_ms: frozen_span,
                            kind: GapKind::FrozenSourceTime,
                        });
                    }
                } else {
                    frozen_source_start_ms = None;
                }
            }

            canonical_rows.push(rec);
            prev_kept = canonical_rows.last();
        }

        let mut canonical_csv = Vec::with_capacity(bytes.len().min(self.quota.max_bytes));
        canonical_csv.extend_from_slice(CSV_HEADER.as_bytes());
        canonical_csv.push(b'\n');
        for rec in &canonical_rows {
            let row = format!(
                "{},{},{},{},{},{}\n",
                rec.receive_ms,
                rec.source_ms,
                rec.bid_paise,
                rec.ask_paise,
                rec.bid_qty,
                rec.ask_qty
            );
            canonical_csv.extend_from_slice(row.as_bytes());
        }
        let canonical_sha256 = sha256_hex(&canonical_csv);
        let first_source_ms = canonical_rows[0].source_ms;
        let last_source_ms = canonical_rows[canonical_rows.len() - 1].source_ms;

        let mut manifest = DatasetManifest {
            dataset_id: options.dataset_id,
            dataset_version: options.dataset_version,
            instrument_id: options.instrument_id,
            stream_id: options.stream_id,
            provenance: options.provenance,
            session: options.session,
            raw_row_count,
            deduplicated_row_count: canonical_rows.len() as u64,
            duplicate_count,
            gap_count: gaps.len() as u64,
            byte_size: canonical_csv.len(),
            first_source_ms,
            last_source_ms,
            raw_sha256,
            canonical_sha256,
            manifest_sha256: String::new(),
        };
        manifest.manifest_sha256 = manifest.compute_digest();

        Ok(IngestedDataset {
            manifest,
            canonical_csv,
            gaps,
        })
    }
}

/// Bounded in-memory historical dataset catalog enforcing storage quotas and
/// re-verifying manifest + payload SHA-256 digests on insert and replay load.
#[derive(Debug)]
pub struct HistoricalStore {
    quota: StorageQuota,
    entries: HashMap<String, IngestedDataset>,
    total_bytes: usize,
}

impl HistoricalStore {
    pub fn new(quota: StorageQuota) -> Self {
        Self {
            quota,
            entries: HashMap::new(),
            total_bytes: 0,
        }
    }

    pub fn dataset_count(&self) -> usize {
        self.entries.len()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn insert(&mut self, dataset: IngestedDataset) -> Result<(), HistoricalError> {
        dataset.manifest.verify_integrity()?;
        if sha256_hex(&dataset.canonical_csv) != dataset.manifest.canonical_sha256 {
            return Err(HistoricalError::CorruptStoredData);
        }
        let timestamps_monotonic = std::str::from_utf8(&dataset.canonical_csv)
            .ok()
            .is_some_and(|text| {
                let mut prev: Option<(u64, u64)> = None;
                for raw_line in text.split('\n').skip(1) {
                    let line = raw_line.trim_end_matches('\r');
                    if line.is_empty() {
                        continue;
                    }
                    let mut cols = line.split(',');
                    let (Some(rcv), Some(src)) = (
                        cols.next().and_then(|s| s.parse::<u64>().ok()),
                        cols.next().and_then(|s| s.parse::<u64>().ok()),
                    ) else {
                        return false;
                    };
                    if let Some((pr, ps)) = prev {
                        if rcv < pr || src < ps {
                            return false;
                        }
                    }
                    prev = Some((rcv, src));
                }
                true
            });
        let publish_gate = ValidatedDatasetPublishGate {
            canonical_sha256: dataset.manifest.canonical_sha256.clone(),
            row_count: dataset.manifest.deduplicated_row_count,
            byte_size: dataset.canonical_csv.len() as u64,
            timestamps_monotonic,
            source_class: dataset.manifest.provenance.source_class(),
        };
        publish_gate
            .validate(self.quota.max_bytes as u64, self.quota.max_rows)
            .map_err(|err| match err {
                PublishGateError::UnknownSourceClass => HistoricalError::UnknownSource,
                PublishGateError::InvalidDigest => HistoricalError::ManifestIntegrityMismatch,
                PublishGateError::EmptyDataset => HistoricalError::EmptyDataset,
                PublishGateError::NonMonotonicTimestamps => {
                    HistoricalError::NonComonotonicTimestamps
                }
                PublishGateError::ByteQuotaExceeded { .. } => {
                    HistoricalError::QuotaExceeded("max_bytes")
                }
                PublishGateError::RowQuotaExceeded { .. } => {
                    HistoricalError::QuotaExceeded("max_rows")
                }
            })?;
        if self.entries.contains_key(&dataset.manifest.dataset_id) {
            return Err(HistoricalError::DuplicateDataset(
                dataset.manifest.dataset_id,
            ));
        }
        if self.entries.len() >= self.quota.max_datasets {
            return Err(HistoricalError::QuotaExceeded("max_datasets"));
        }
        let next_bytes = self
            .total_bytes
            .checked_add(dataset.canonical_csv.len())
            .ok_or(HistoricalError::QuotaExceeded("max_bytes"))?;
        if next_bytes > self.quota.max_bytes {
            return Err(HistoricalError::QuotaExceeded("max_bytes"));
        }
        self.total_bytes = next_bytes;
        self.entries
            .insert(dataset.manifest.dataset_id.clone(), dataset);
        Ok(())
    }

    pub fn get_manifest(&self, dataset_id: &str) -> Option<&DatasetManifest> {
        self.entries.get(dataset_id).map(|d| &d.manifest)
    }

    /// Returns the deterministic storage-format comparison (`V6-39`) for a stored dataset.
    pub fn storage_comparison(&self, dataset_id: &str) -> Option<Vec<DatasetStorageComparison>> {
        let entry = self.entries.get(dataset_id)?;
        Some(default_storage_comparisons(
            entry.manifest.byte_size as u64,
            entry.manifest.deduplicated_row_count,
        ))
    }

    /// Re-verifies integrity hashes fail-closed and emits deterministic
    /// `(receive_ms, SourceEvent::Snapshot)` pairs suitable for `Normalizer`.
    pub fn replay_events(&self, dataset_id: &str) -> Result<Vec<(u64, SourceEvent)>, HistoricalError> {
        let entry = self
            .entries
            .get(dataset_id)
            .ok_or_else(|| HistoricalError::DatasetNotFound(dataset_id.to_owned()))?;
        entry.manifest.verify_integrity()?;
        if sha256_hex(&entry.canonical_csv) != entry.manifest.canonical_sha256 {
            return Err(HistoricalError::CorruptStoredData);
        }
        let text = std::str::from_utf8(&entry.canonical_csv)
            .map_err(|_| HistoricalError::CorruptStoredData)?;
        let mut lines = text.split('\n');
        let header = lines
            .next()
            .ok_or(HistoricalError::CorruptStoredData)?
            .trim_end_matches('\r');
        if header != CSV_HEADER {
            return Err(HistoricalError::CorruptStoredData);
        }
        let mut out = Vec::with_capacity(entry.manifest.deduplicated_row_count as usize);
        for (idx, raw_line) in lines.enumerate() {
            let line = raw_line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            let rec = parse_record(
                line,
                (idx as u64) + 2,
                TimestampDomain::RelativeSyntheticMs,
                &entry.manifest.session,
            )
            .map_err(|_| HistoricalError::CorruptStoredData)?;
            out.push((
                rec.receive_ms,
                SourceEvent::Snapshot(RawSnapshot {
                    stream_id: entry.manifest.stream_id.clone(),
                    instrument_id: entry.manifest.instrument_id.clone(),
                    source_class: entry.manifest.provenance.source_class(),
                    sequence: None,
                    source_time_ms: rec.source_ms,
                    bids: vec![PriceLevelInput {
                        price_paise: rec.bid_paise as i64,
                        qty_shares: rec.bid_qty as i64,
                    }],
                    asks: vec![PriceLevelInput {
                        price_paise: rec.ask_paise as i64,
                        qty_shares: rec.ask_qty as i64,
                    }],
                    last_trade: None,
                }),
            ));
        }
        Ok(out)
    }
}

fn parse_record(
    line: &str,
    line_no: u64,
    domain: TimestampDomain,
    session: &ReplaySessionWindow,
) -> Result<HistoricalRecord, HistoricalError> {
    let invalid = || HistoricalError::MalformedRecord(line_no);
    let mut fields = line.split(',');
    let mut next_u64 = || {
        fields
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(invalid)
    };
    let receive_ms = next_u64()?;
    let source_ms = next_u64()?;
    let bid_paise = next_u64()?;
    let ask_paise = next_u64()?;
    let bid_qty = next_u64()?;
    let ask_qty = next_u64()?;
    if fields.next().is_some()
        || receive_ms > crate::replay::MAX_RECORDED_MS
        || source_ms > receive_ms
        || bid_paise < 1
        || ask_paise <= bid_paise
        || ask_paise > MAX_PRICE_PAISE
        || !(1..=MAX_QTY_SHARES).contains(&bid_qty)
        || !(1..=MAX_QTY_SHARES).contains(&ask_qty)
    {
        return Err(invalid());
    }
    if domain == TimestampDomain::EpochMsSince2000 && source_ms < MIN_HISTORICAL_EPOCH_MS {
        return Err(HistoricalError::TimestampBelowEpochFloor(line_no));
    }
    Ok(HistoricalRecord {
        receive_ms,
        source_ms,
        bid_paise,
        ask_paise,
        bid_qty,
        ask_qty,
        session_status: session.status_at(receive_ms),
    })
}

/// Pure-Rust FIPS 180-4 SHA-256 returning lowercase 64-char hex.
/// Zero external dependencies; zero `unsafe`.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut hex = String::with_capacity(64);
    for word in h {
        hex.push_str(&format!("{word:08x}"));
    }
    hex
}

/// Candidate storage backends evaluated under `V6-39`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DatasetStorageFormat {
    CsvSixColumn,
    Parquet,
    ArrowIpc,
    DuckDb,
    Polars,
}

/// Offline comparison record documenting zero-dependency CSV vs external backends (`V6-39`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetStorageComparison {
    pub format: DatasetStorageFormat,
    pub available_offline_zero_dep: bool,
    pub blocked_reason: Option<String>,
    pub estimated_bytes: u64,
    pub row_count: u64,
    pub memory_ceiling_bytes: u64,
}

/// Produces the deterministic `V6-39` storage comparison without adding external deps.
pub fn default_storage_comparisons(csv_bytes: u64, row_count: u64) -> Vec<DatasetStorageComparison> {
    let blocked = Some(
        "BLOCKED_DEPENDENCY: requires external C++/Arrow dependencies and Cargo.lock update"
            .to_string(),
    );
    vec![
        DatasetStorageComparison {
            format: DatasetStorageFormat::CsvSixColumn,
            available_offline_zero_dep: true,
            blocked_reason: None,
            estimated_bytes: csv_bytes,
            row_count,
            memory_ceiling_bytes: 64 * 1024 * 1024,
        },
        DatasetStorageComparison {
            format: DatasetStorageFormat::Parquet,
            available_offline_zero_dep: false,
            blocked_reason: blocked.clone(),
            estimated_bytes: 0,
            row_count,
            memory_ceiling_bytes: 0,
        },
        DatasetStorageComparison {
            format: DatasetStorageFormat::ArrowIpc,
            available_offline_zero_dep: false,
            blocked_reason: blocked.clone(),
            estimated_bytes: 0,
            row_count,
            memory_ceiling_bytes: 0,
        },
        DatasetStorageComparison {
            format: DatasetStorageFormat::DuckDb,
            available_offline_zero_dep: false,
            blocked_reason: blocked.clone(),
            estimated_bytes: 0,
            row_count,
            memory_ceiling_bytes: 0,
        },
        DatasetStorageComparison {
            format: DatasetStorageFormat::Polars,
            available_offline_zero_dep: false,
            blocked_reason: blocked,
            estimated_bytes: 0,
            row_count,
            memory_ceiling_bytes: 0,
        },
    ]
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum PublishGateError {
    #[error("dataset source class is unknown")]
    UnknownSourceClass,
    #[error("invalid canonical SHA-256 digest")]
    InvalidDigest,
    #[error("dataset has zero rows")]
    EmptyDataset,
    #[error("timestamps are not monotonic")]
    NonMonotonicTimestamps,
    #[error("dataset exceeds byte quota ({actual} > {max})")]
    ByteQuotaExceeded { actual: u64, max: u64 },
    #[error("dataset exceeds row quota ({actual} > {max})")]
    RowQuotaExceeded { actual: u64, max: u64 },
}

/// Fail-closed gate required before publishing a dataset into local storage (`V6-39`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedDatasetPublishGate {
    pub canonical_sha256: String,
    pub row_count: u64,
    pub byte_size: u64,
    pub timestamps_monotonic: bool,
    pub source_class: SourceClass,
}

impl ValidatedDatasetPublishGate {
    pub fn validate(&self, max_bytes: u64, max_rows: u64) -> Result<(), PublishGateError> {
        if self.source_class == SourceClass::UnknownSource {
            return Err(PublishGateError::UnknownSourceClass);
        }
        if self.canonical_sha256.len() != 64
            || !self
                .canonical_sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
        {
            return Err(PublishGateError::InvalidDigest);
        }
        if self.row_count == 0 {
            return Err(PublishGateError::EmptyDataset);
        }
        if !self.timestamps_monotonic {
            return Err(PublishGateError::NonMonotonicTimestamps);
        }
        if self.byte_size > max_bytes {
            return Err(PublishGateError::ByteQuotaExceeded {
                actual: self.byte_size,
                max: max_bytes,
            });
        }
        if self.row_count > max_rows {
            return Err(PublishGateError::RowQuotaExceeded {
                actual: self.row_count,
                max: max_rows,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_and_padding_boundary_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(&[b'a'; 55]),
            "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"
        );
        assert_eq!(
            sha256_hex(&[b'a'; 56]),
            "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"
        );
        assert_eq!(
            sha256_hex(&[b'a'; 64]),
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
        );
    }

    #[test]
    fn publish_gate_and_storage_comparison_are_enforced() {
        let bad_gate = ValidatedDatasetPublishGate {
            canonical_sha256: "0".repeat(64),
            row_count: 10,
            byte_size: 128,
            timestamps_monotonic: false,
            source_class: SourceClass::HistoricalLocal,
        };
        assert_eq!(
            bad_gate.validate(1024, 100),
            Err(PublishGateError::NonMonotonicTimestamps)
        );
        let cmp = default_storage_comparisons(1024, 10);
        assert_eq!(cmp.len(), 5);
        assert!(cmp[0].available_offline_zero_dep);
        assert!(cmp[1..].iter().all(|c| !c.available_offline_zero_dep
            && c.blocked_reason
                .as_deref()
                .is_some_and(|r| r.contains("BLOCKED_DEPENDENCY"))));
    }
}
