#![forbid(unsafe_code)]

//! Offline strategy evaluation adapter.
//!
//! Runs the existing `tide-lab` research oracle on a worker thread and returns
//! typed results. This module is deliberately outside `ControlService`: it has
//! no access to the OMS, risk engine, journal, account, reservations or
//! emergency state, and it cannot submit orders or change any trading state.
//! The lab is deterministic and side-effect free; identical inputs produce
//! identical results (only the measured duration differs). A worker-local
//! 32-entry FIFO cache serves identical completed evaluations without
//! re-running the lab.

use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The lab's own acceptance fixture, compiled in so the desktop can always run
/// the documented oracle without depending on the launch directory.
pub const BUNDLED_FIXTURE: &str = include_str!("../../../../lab/fixtures/rounds.csv");
pub const BUNDLED_FIXTURE_NAME: &str = "lab/fixtures/rounds.csv (bundled)";
pub const MAX_DATASET_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_DATASET_ROWS: usize = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LabPolicyChoice {
    Certainty,
    Paper,
}

impl LabPolicyChoice {
    pub const ALL: [LabPolicyChoice; 2] = [LabPolicyChoice::Certainty, LabPolicyChoice::Paper];

    pub fn label(self) -> &'static str {
        match self {
            LabPolicyChoice::Certainty => "Certainty (abstains)",
            LabPolicyChoice::Paper => "Paper research",
        }
    }

    fn to_lab(self) -> tide_lab::Policy {
        match self {
            LabPolicyChoice::Certainty => tide_lab::Policy::Certainty,
            LabPolicyChoice::Paper => tide_lab::Policy::Paper,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DatasetChoice {
    Bundled,
    File(String),
}

impl DatasetChoice {
    pub fn label(&self) -> String {
        match self {
            DatasetChoice::Bundled => BUNDLED_FIXTURE_NAME.to_string(),
            DatasetChoice::File(path) => path.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvaluationRequest {
    pub policy: LabPolicyChoice,
    pub tick_paise: i64,
    pub dataset: DatasetChoice,
}

/// Everything shown in the UI comes from this struct, and every field is
/// produced by the lab run or the dataset itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvaluationResult {
    pub policy_label: String,
    pub tick_paise: i64,
    pub dataset_label: String,
    pub dataset_rows: usize,
    pub dataset_fingerprint_sha256: String,
    pub engine_version: String,
    pub final_state: String,
    pub entries: u32,
    pub closed_net_paise: i64,
    pub locked: bool,
    pub buy_fills: u32,
    pub sell_fills: u32,
    pub exit_target: u32,
    pub exit_stop: u32,
    pub exit_time: u32,
    pub exit_loss: u32,
    pub elapsed: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvaluationStatus {
    Idle,
    Running,
    Completed(EvaluationResult),
    Failed(String),
    Cancelled,
}

impl EvaluationStatus {
    pub fn label(&self) -> &'static str {
        match self {
            EvaluationStatus::Idle => "Ready",
            EvaluationStatus::Running => "Running",
            EvaluationStatus::Completed(_) => "Completed",
            EvaluationStatus::Failed(_) => "Failed",
            EvaluationStatus::Cancelled => "Cancelled",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvaluationReply {
    pub id: u64,
    pub status: EvaluationStatus,
}

#[derive(Debug)]
enum Outcome {
    Completed(EvaluationResult),
    Cancelled,
}

/// 64 lowercase ASCII hex bytes encoding a 32-byte SHA-256 digest.
type StackHex = [u8; 64];

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
const EVAL_CACHE_CAPACITY: usize = 32;

/// One SHA-256 of the exact bytes, computed without heap allocation.
fn sha256_digest_stack(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Stack-buffered lowercase hex encoding of a 32-byte digest.
fn hex_encode_stack(digest: &[u8; 32]) -> StackHex {
    let mut out = [0u8; 64];
    for (index, byte) in digest.iter().enumerate() {
        out[index * 2] = HEX_DIGITS[usize::from(byte >> 4)];
        out[index * 2 + 1] = HEX_DIGITS[usize::from(byte & 0x0f)];
    }
    out
}

#[cfg(test)]
fn hex_decode_stack(hex: &StackHex) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    for index in 0..32 {
        out[index] = (hex_nibble(hex[index * 2])? << 4) | hex_nibble(hex[index * 2 + 1])?;
    }
    Some(out)
}

#[cfg(test)]
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Zero-allocation SHA-256 hex of `bytes` (64 ASCII bytes).
fn sha256_hex_stack(bytes: &[u8]) -> StackHex {
    hex_encode_stack(&sha256_digest_stack(bytes))
}

fn fingerprint(text: &str) -> String {
    // The public field is a String, so this conversion allocates once; the
    // digest and hex encoding themselves stay on the stack.
    String::from_utf8_lossy(&sha256_hex_stack(text.as_bytes())).into_owned()
}

/// Cache key: the SHA-256 of the raw dataset bytes (stack-hex encoded) plus
/// every input that changes the result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct EvalKey {
    raw_bytes_sha256_hex: StackHex,
    policy: LabPolicyChoice,
    tick_paise: i64,
    engine_version: &'static str,
}

impl EvalKey {
    fn new(text: &str, policy: LabPolicyChoice, tick_paise: i64) -> Self {
        Self {
            raw_bytes_sha256_hex: sha256_hex_stack(text.as_bytes()),
            policy,
            tick_paise,
            engine_version: tide_lab::ENGINE_VERSION,
        }
    }
}

/// Worker-local 32-entry FIFO cache of completed evaluations.
///
/// Owned exclusively by the evaluation worker thread, so it needs no lock.
/// Only `Outcome::Completed` results are inserted; errors and cancellations
/// are never cached and are recomputed on every run.
#[derive(Debug)]
struct EvalCache {
    entries: VecDeque<(EvalKey, EvaluationResult)>,
}

impl EvalCache {
    fn new() -> Self {
        Self {
            entries: VecDeque::with_capacity(EVAL_CACHE_CAPACITY),
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn get(&self, key: &EvalKey) -> Option<&EvaluationResult> {
        self.entries
            .iter()
            .find(|(candidate, _)| candidate == key)
            .map(|(_, result)| result)
    }

    /// Insert on a miss. When full, evict the oldest entry first (FIFO).
    fn insert(&mut self, key: EvalKey, result: EvaluationResult) {
        if self.entries.len() >= EVAL_CACHE_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back((key, result));
    }
}

fn load_dataset(choice: &DatasetChoice) -> Result<(String, String), String> {
    match choice {
        DatasetChoice::Bundled => Ok((BUNDLED_FIXTURE_NAME.to_string(), BUNDLED_FIXTURE.to_string())),
        DatasetChoice::File(path) => {
            let path = path.trim();
            if path.is_empty() {
                return Err("Dataset unavailable: choose a CSV file.".to_string());
            }
            // Read with a hard bound instead of trusting metadata first: the
            // file cannot grow past the limit between a check and the read.
            let file = std::fs::File::open(path)
                .map_err(|e| format!("Dataset unavailable: {path}: {e}"))?;
            let mut bytes = Vec::new();
            file.take((MAX_DATASET_BYTES as u64) + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| format!("Dataset unreadable: {path}: {e}"))?;
            if bytes.len() > MAX_DATASET_BYTES {
                return Err(format!(
                    "Dataset rejected: exceeds the {} byte bound.",
                    MAX_DATASET_BYTES
                ));
            }
            let text = String::from_utf8(bytes)
                .map_err(|_| format!("Dataset unreadable: {path}: not valid UTF-8"))?;
            Ok((path.to_string(), text))
        }
    }
}

/// Evaluate one dataset text with the existing lab. Pure w.r.t. the outside
/// world except for the cancellation flag and the duration measurement.
fn evaluate_text(
    dataset_label: String,
    text: &str,
    policy: LabPolicyChoice,
    tick_paise: i64,
    cancel: &AtomicBool,
) -> Result<Outcome, String> {
    let started = Instant::now();
    let mut lab = tide_lab::Lab::new(policy.to_lab(), tick_paise).map_err(|e| e.to_string())?;
    let mut rows = 0usize;
    let mut buys = 0u32;
    let mut sells = 0u32;
    let (mut targets, mut stops, mut times, mut losses) = (0u32, 0u32, 0u32, 0u32);
    let mut saw_header = false;
    for (index, line) in text.lines().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(Outcome::Cancelled);
        }
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        if !saw_header {
            if line != tide_lab::HEADER {
                return Err(format!("row {}: invalid CSV header", index + 1));
            }
            saw_header = true;
            continue;
        }
        if rows >= MAX_DATASET_ROWS {
            return Err(format!(
                "Dataset rejected: more than {} rows.",
                MAX_DATASET_ROWS
            ));
        }
        let quote = tide_lab::Quote::parse(line)
            .map_err(|e| format!("row {}: {e}", index + 1))?;
        let message = lab
            .step(quote)
            .map_err(|e| format!("row {}: {e}", index + 1))?;
        rows += 1;
        if message.starts_with("BUY ") {
            buys += 1;
        } else if message.starts_with("SELL ") {
            sells += 1;
            match message.split_whitespace().nth(1) {
                Some("Target") => targets += 1,
                Some("Stop") => stops += 1,
                Some("Time") => times += 1,
                Some("Loss") => losses += 1,
                _ => {}
            }
        }
    }
    if !saw_header {
        return Err("Dataset rejected: missing CSV header.".to_string());
    }
    if rows == 0 {
        return Err("Dataset rejected: no data rows.".to_string());
    }
    Ok(Outcome::Completed(EvaluationResult {
        policy_label: policy.label().to_string(),
        tick_paise,
        dataset_label,
        dataset_rows: rows,
        dataset_fingerprint_sha256: fingerprint(text),
        engine_version: format!("tide-lab {}", tide_lab::ENGINE_VERSION),
        final_state: if lab.has_open_exposure() {
            "UNRESOLVED".to_string()
        } else {
            "FLAT".to_string()
        },
        entries: lab.entries(),
        closed_net_paise: lab.closed_net_paise(),
        locked: lab.is_blocked(),
        buy_fills: buys,
        sell_fills: sells,
        exit_target: targets,
        exit_stop: stops,
        exit_time: times,
        exit_loss: losses,
        elapsed: started.elapsed(),
    }))
}

/// Run one request through the worker-local cache.
///
/// The dataset is loaded and validated before the lookup, so invalid paths,
/// oversized files, bad headers and bad ticks return the exact same errors as
/// before and are never served a cached success. Cancellation is checked before
/// the cache lookup, so an already-cancelled run never returns a stale
/// completion. Only `Outcome::Completed` is cached; the cached result is
/// returned verbatim, so a hit does not re-run the lab.
fn run_request(
    request: &EvaluationRequest,
    cancel: &AtomicBool,
    cache: &mut EvalCache,
) -> Result<Outcome, String> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(Outcome::Cancelled);
    }
    let (label, text) = load_dataset(&request.dataset)?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(Outcome::Cancelled);
    }
    let key = EvalKey::new(&text, request.policy, request.tick_paise);
    if let Some(cached) = cache.get(&key) {
        return Ok(Outcome::Completed(cached.clone()));
    }
    let outcome = evaluate_text(label, &text, request.policy, request.tick_paise, cancel);
    if let Outcome::Completed(result) = &outcome {
        cache.insert(key, result.clone());
    }
    Ok(outcome)
}

/// Owns one bounded evaluation worker. The render thread never blocks: submit
/// uses `try_send` and replies are drained with `try_recv`.
pub struct EvaluationHandle {
    request_tx: Option<SyncSender<(u64, EvaluationRequest)>>,
    reply_rx: Receiver<EvaluationReply>,
    cancel: Arc<AtomicBool>,
    next_id: u64,
    in_flight_id: Option<u64>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl EvaluationHandle {
    pub fn open() -> Self {
        let (request_tx, request_rx) = sync_channel::<(u64, EvaluationRequest)>(1);
        let (reply_tx, reply_rx) = sync_channel::<EvaluationReply>(4);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let worker = std::thread::spawn(move || {
            // Worker-local cache: owned by this thread, never shared.
            let mut cache = EvalCache::new();
            while let Ok((id, request)) = request_rx.recv() {
                let status = match run_request(&request, &worker_cancel, &mut cache) {
                    Ok(Outcome::Completed(result)) => EvaluationStatus::Completed(result),
                    Ok(Outcome::Cancelled) => EvaluationStatus::Cancelled,
                    Err(error) => EvaluationStatus::Failed(error),
                };
                if reply_tx.try_send(EvaluationReply { id, status }).is_err() {
                    break;
                }
            }
        });
        Self {
            request_tx: Some(request_tx),
            reply_rx,
            cancel,
            next_id: 0,
            in_flight_id: None,
            worker: Some(worker),
        }
    }

    /// Nonblocking submit. Returns the correlation id, or `None` while a run
    /// is still in flight or the single-slot queue is busy.
    pub fn submit(&mut self, request: EvaluationRequest) -> Option<u64> {
        if self.in_flight_id.is_some() {
            return None;
        }
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1)?;
        // Clear a stale cancel before enqueue: a Cancel after this point must
        // not be erased when the worker starts the run.
        self.cancel.store(false, Ordering::Relaxed);
        self.request_tx.as_ref()?.try_send((id, request)).ok()?;
        self.in_flight_id = Some(id);
        Some(id)
    }

    pub fn poll(&mut self) -> Vec<EvaluationReply> {
        let mut replies = Vec::new();
        loop {
            match self.reply_rx.try_recv() {
                Ok(reply) => replies.push(reply),
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
        if let Some(id) = self.in_flight_id {
            if replies.iter().any(|reply| reply.id == id) {
                self.in_flight_id = None;
            }
        }
        replies
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for EvaluationHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.request_tx.take();
        let _ = self.worker.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paper() -> EvaluationRequest {
        EvaluationRequest {
            policy: LabPolicyChoice::Paper,
            tick_paise: 1,
            dataset: DatasetChoice::Bundled,
        }
    }

    fn run(request: &EvaluationRequest) -> EvaluationResult {
        let cancel = AtomicBool::new(false);
        let mut cache = EvalCache::new();
        match run_request(request, &cancel, &mut cache).unwrap() {
            Outcome::Completed(result) => result,
            Outcome::Cancelled => panic!("unexpected cancellation"),
        }
    }

    #[test]
    fn bundled_fixture_paper_matches_lab_oracle() {
        let r = run(&paper());
        assert_eq!(r.entries, 2);
        assert_eq!(r.closed_net_paise, -2533);
        assert_eq!(r.final_state, "FLAT");
        assert!(!r.locked);
        assert_eq!(r.buy_fills, 2);
        assert_eq!(r.sell_fills, 2);
        assert_eq!(r.exit_target, 1);
        assert_eq!(r.exit_stop, 1);
        assert_eq!(r.dataset_rows, 13);
        assert_eq!(r.engine_version, format!("tide-lab {}", tide_lab::ENGINE_VERSION));
    }

    #[test]
    fn certainty_policy_abstains() {
        let r = run(&EvaluationRequest {
            policy: LabPolicyChoice::Certainty,
            ..paper()
        });
        assert_eq!(r.entries, 0);
        assert_eq!(r.closed_net_paise, 0);
        assert_eq!(r.final_state, "FLAT");
    }

    #[test]
    fn deterministic_results_for_identical_inputs() {
        let a = run(&paper());
        let b = run(&paper());
        assert_eq!(a.dataset_fingerprint_sha256, b.dataset_fingerprint_sha256);
        assert_eq!(a.entries, b.entries);
        assert_eq!(a.closed_net_paise, b.closed_net_paise);
        assert_eq!(a.buy_fills, b.buy_fills);
        assert_eq!(a.exit_target, b.exit_target);
    }

    #[test]
    fn invalid_tick_is_rejected() {
        let cancel = AtomicBool::new(false);
        let mut cache = EvalCache::new();
        let err = run_request(
            &EvaluationRequest {
                tick_paise: 0,
                ..paper()
            },
            &cancel,
            &mut cache,
        )
        .unwrap_err();
        assert!(err.contains("tick"), "{err}");
    }

    #[test]
    fn missing_dataset_is_rejected() {
        let cancel = AtomicBool::new(false);
        let mut cache = EvalCache::new();
        let err = run_request(
            &EvaluationRequest {
                dataset: DatasetChoice::File("Z:\\definitely-missing\\tide.csv".to_string()),
                ..paper()
            },
            &cancel,
            &mut cache,
        )
        .unwrap_err();
        assert!(err.contains("Dataset unavailable"), "{err}");
    }

    #[test]
    fn bad_header_and_empty_data_are_rejected() {
        let cancel = AtomicBool::new(false);
        let err = evaluate_text("x".into(), "a,b,c\n1,2,3\n", LabPolicyChoice::Paper, 1, &cancel)
            .unwrap_err();
        assert!(err.contains("invalid CSV header"), "{err}");
        let err = evaluate_text(
            "x".into(),
            &format!("{}\n", tide_lab::HEADER),
            LabPolicyChoice::Paper,
            1,
            &cancel,
        )
        .unwrap_err();
        assert!(err.contains("no data rows"), "{err}");
    }

    #[test]
    fn cancellation_is_honoured_before_any_row() {
        let cancel = AtomicBool::new(true);
        let mut cache = EvalCache::new();
        match run_request(&paper(), &cancel, &mut cache).unwrap() {
            Outcome::Cancelled => {}
            Outcome::Completed(_) => panic!("cancellation ignored"),
        }
    }

    #[test]
    fn duplicate_submit_is_rejected_until_the_reply_is_polled() {
        let mut handle = EvaluationHandle::open();
        assert!(handle.submit(paper()).is_some());
        assert!(
            handle.submit(paper()).is_none(),
            "a second run must be refused while one is in flight"
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut replies = Vec::new();
        while replies.is_empty() && Instant::now() < deadline {
            replies = handle.poll();
            if replies.is_empty() {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        assert_eq!(replies.len(), 1);
        assert!(matches!(&replies[0].status, EvaluationStatus::Completed(_)));
        assert!(
            handle.submit(paper()).is_some(),
            "a new run is allowed after the reply"
        );
    }

    #[test]
    fn oversized_dataset_is_rejected_before_parsing() {
        let path = std::env::temp_dir().join(format!("tide-oversize-{}.csv", std::process::id()));
        std::fs::write(&path, vec![b'a'; MAX_DATASET_BYTES + 1]).unwrap();
        let cancel = AtomicBool::new(false);
        let mut cache = EvalCache::new();
        let err = run_request(
            &EvaluationRequest {
                dataset: DatasetChoice::File(path.to_string_lossy().to_string()),
                ..paper()
            },
            &cancel,
            &mut cache,
        )
        .unwrap_err();
        let _ = std::fs::remove_file(&path);
        assert!(err.contains("exceeds"), "{err}");
    }

    #[test]
    fn open_exposure_is_reported_not_hidden() {
        // Truncate the fixture before the closing exit: the lab must report
        // UNRESOLVED rather than pretending the session finished flat.
        let text: String = BUNDLED_FIXTURE.lines().take(7).collect::<Vec<_>>().join("\n");
        let outcome = evaluate_text(
            "truncated".into(),
            &text,
            LabPolicyChoice::Paper,
            1,
            &AtomicBool::new(false),
        )
        .unwrap();
        match outcome {
            Outcome::Completed(r) => assert_eq!(r.final_state, "UNRESOLVED"),
            Outcome::Cancelled => panic!("unexpected cancellation"),
        }
    }

    fn key_from_digest(digest: u8) -> EvalKey {
        EvalKey {
            raw_bytes_sha256_hex: hex_encode_stack(&[digest; 32]),
            policy: LabPolicyChoice::Paper,
            tick_paise: 1,
            engine_version: tide_lab::ENGINE_VERSION,
        }
    }

    fn sample_result(closed_net_paise: i64) -> EvaluationResult {
        EvaluationResult {
            policy_label: LabPolicyChoice::Paper.label().to_string(),
            tick_paise: 1,
            dataset_label: "sample".to_string(),
            dataset_rows: 1,
            dataset_fingerprint_sha256: String::new(),
            engine_version: format!("tide-lab {}", tide_lab::ENGINE_VERSION),
            final_state: "FLAT".to_string(),
            entries: 0,
            closed_net_paise,
            locked: false,
            buy_fills: 0,
            sell_fills: 0,
            exit_target: 0,
            exit_stop: 0,
            exit_time: 0,
            exit_loss: 0,
            elapsed: Duration::ZERO,
        }
    }

    #[test]
    fn cache_hit_returns_cached_completion() {
        let cancel = AtomicBool::new(false);
        let mut cache = EvalCache::new();
        let request = paper();

        let first = match run_request(&request, &cancel, &mut cache).unwrap() {
            Outcome::Completed(result) => result,
            Outcome::Cancelled => panic!("unexpected cancellation"),
        };
        assert_eq!(first.closed_net_paise, -2533);
        assert_eq!(cache.len(), 1);

        let second = match run_request(&request, &cancel, &mut cache).unwrap() {
            Outcome::Completed(result) => result,
            Outcome::Cancelled => panic!("unexpected cancellation"),
        };
        assert_eq!(cache.len(), 1, "a hit must not add a duplicate entry");
        assert_eq!(first, second, "a hit must return the cached completion");
    }

    #[test]
    fn cache_misses_on_different_key_components() {
        let cancel = AtomicBool::new(false);
        let mut cache = EvalCache::new();

        let base = paper();
        let base_result = match run_request(&base, &cancel, &mut cache).unwrap() {
            Outcome::Completed(result) => result,
            Outcome::Cancelled => panic!("unexpected cancellation"),
        };
        assert_eq!(cache.len(), 1);

        let certainty = EvaluationRequest {
            policy: LabPolicyChoice::Certainty,
            ..base.clone()
        };
        let certainty_result = match run_request(&certainty, &cancel, &mut cache).unwrap() {
            Outcome::Completed(result) => result,
            Outcome::Cancelled => panic!("unexpected cancellation"),
        };
        assert_eq!(cache.len(), 2, "a different policy is a cache miss");
        assert_eq!(base_result.entries, 2);
        assert_eq!(certainty_result.entries, 0);

        let tick_path =
            std::env::temp_dir().join(format!("tide-cache-tick-{}.csv", std::process::id()));
        std::fs::write(
            &tick_path,
            format!("{}\n0,0,9998,10000,300,100\n", tide_lab::HEADER),
        )
        .unwrap();
        let tick_one = EvaluationRequest {
            tick_paise: 1,
            dataset: DatasetChoice::File(tick_path.to_string_lossy().to_string()),
            ..paper()
        };
        let tick_two = EvaluationRequest {
            tick_paise: 2,
            ..tick_one.clone()
        };
        let tick_one_result = match run_request(&tick_one, &cancel, &mut cache).unwrap() {
            Outcome::Completed(result) => result,
            Outcome::Cancelled => panic!("unexpected cancellation"),
        };
        let tick_two_result = match run_request(&tick_two, &cancel, &mut cache).unwrap() {
            Outcome::Completed(result) => result,
            Outcome::Cancelled => panic!("unexpected cancellation"),
        };
        let _ = std::fs::remove_file(&tick_path);
        assert_eq!(cache.len(), 4, "a different tick is a cache miss");
        assert_eq!(tick_one_result.tick_paise, 1);
        assert_eq!(tick_two_result.tick_paise, 2);
    }

    #[test]
    fn cache_evicts_oldest_entry_at_capacity() {
        let mut cache = EvalCache::new();
        for digest in 0..EVAL_CACHE_CAPACITY as u8 {
            cache.insert(key_from_digest(digest), sample_result(i64::from(digest)));
        }
        assert_eq!(cache.len(), EVAL_CACHE_CAPACITY);
        assert_eq!(
            cache.get(&key_from_digest(0)).map(|r| r.closed_net_paise),
            Some(0)
        );

        cache.insert(
            key_from_digest(EVAL_CACHE_CAPACITY as u8),
            sample_result(EVAL_CACHE_CAPACITY as i64),
        );
        assert_eq!(
            cache.len(),
            EVAL_CACHE_CAPACITY,
            "capacity stays bounded at 32"
        );
        assert_eq!(
            cache.get(&key_from_digest(0)),
            None,
            "the oldest entry must be evicted first"
        );
        assert_eq!(
            cache.get(&key_from_digest(1)).map(|r| r.closed_net_paise),
            Some(1)
        );
        assert_eq!(
            cache
                .get(&key_from_digest(EVAL_CACHE_CAPACITY as u8))
                .map(|r| r.closed_net_paise),
            Some(EVAL_CACHE_CAPACITY as i64)
        );
    }

    #[test]
    fn cache_hit_does_not_promote_for_fifo_eviction() {
        let mut cache = EvalCache::new();
        for digest in 0..EVAL_CACHE_CAPACITY as u8 {
            cache.insert(key_from_digest(digest), sample_result(i64::from(digest)));
        }

        // A hit on the oldest entry must not promote it: FIFO evicts by insertion.
        assert!(cache.get(&key_from_digest(0)).is_some());
        cache.insert(
            key_from_digest(EVAL_CACHE_CAPACITY as u8),
            sample_result(EVAL_CACHE_CAPACITY as i64),
        );
        assert_eq!(
            cache.get(&key_from_digest(0)),
            None,
            "FIFO must evict the oldest entry despite the hit"
        );
        assert_eq!(
            cache.get(&key_from_digest(1)).map(|r| r.closed_net_paise),
            Some(1)
        );
    }

    #[test]
    fn cancellation_wins_over_a_cached_completion() {
        let cancel = AtomicBool::new(false);
        let mut cache = EvalCache::new();
        let request = paper();
        assert!(run_request(&request, &cancel, &mut cache).is_ok());
        assert_eq!(cache.len(), 1);

        cancel.store(true, Ordering::Relaxed);
        match run_request(&request, &cancel, &mut cache).unwrap() {
            Outcome::Cancelled => {}
            Outcome::Completed(_) => panic!("cached completion returned despite cancel"),
        }
        assert_eq!(cache.len(), 1, "a cancelled run must not disturb the cache");
    }

    #[test]
    fn errors_are_never_cached() {
        let cancel = AtomicBool::new(false);
        let mut cache = EvalCache::new();

        let invalid_tick = EvaluationRequest {
            tick_paise: 0,
            ..paper()
        };
        assert!(run_request(&invalid_tick, &cancel, &mut cache).is_err());

        let missing = EvaluationRequest {
            dataset: DatasetChoice::File("Z:\\definitely-missing\\tide.csv".to_string()),
            ..paper()
        };
        assert!(run_request(&missing, &cancel, &mut cache).is_err());

        let path = std::env::temp_dir().join(format!("tide-cache-bad-{}.csv", std::process::id()));
        std::fs::write(&path, "a,b,c\n1,2,3\n").unwrap();
        let bad_header = EvaluationRequest {
            dataset: DatasetChoice::File(path.to_string_lossy().to_string()),
            ..paper()
        };
        assert!(run_request(&bad_header, &cancel, &mut cache).is_err());
        assert!(run_request(&bad_header, &cancel, &mut cache).is_err());
        let _ = std::fs::remove_file(&path);

        assert_eq!(cache.len(), 0, "errors must never be cached");
    }

    #[test]
    fn cache_key_includes_engine_version() {
        let mut cache = EvalCache::new();
        let key = EvalKey::new(BUNDLED_FIXTURE, LabPolicyChoice::Paper, 1);
        cache.insert(key, sample_result(-2533));
        let upgraded = EvalKey {
            engine_version: "0.0.0",
            ..key
        };
        assert_eq!(cache.get(&key).map(|r| r.closed_net_paise), Some(-2533));
        assert_eq!(
            cache.get(&upgraded),
            None,
            "engine version must invalidate the entry"
        );
    }

    #[test]
    fn stack_hex_round_trip() {
        let text = "0,0,9998,10000,300,100\n";
        let hex = sha256_hex_stack(text.as_bytes());
        assert_eq!(hex.len(), 64);
        assert!(hex.iter().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(
            hex_decode_stack(&hex),
            Some(sha256_digest_stack(text.as_bytes()))
        );
        assert_eq!(
            fingerprint(text),
            String::from_utf8_lossy(&hex).into_owned()
        );

        // Known SHA-256 of the empty input.
        assert_eq!(
            sha256_hex_stack(b""),
            *b"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let mut invalid = hex;
        invalid[0] = b'z';
        assert_eq!(hex_decode_stack(&invalid), None);
    }
}
