#![forbid(unsafe_code)]

//! QH-10L adversarial integration suite for the offline strategy evaluation
//! public API.
//!
//! Everything here is offline and SIMULATION_ONLY: no network, no GUI, no
//! external commands. Only `desktop_ui::evaluation` public items are used;
//! private helpers (`load_dataset`, `evaluate_text`, `run_request`,
//! `LabPolicyChoice::to_lab`) are unreachable from an integration test, so all
//! behaviour is exercised through `EvaluationHandle` and the public types.

use desktop_ui::evaluation::{
    DatasetChoice, EvaluationHandle, EvaluationReply, EvaluationRequest, EvaluationResult,
    EvaluationStatus, LabPolicyChoice, BUNDLED_FIXTURE, BUNDLED_FIXTURE_NAME, MAX_DATASET_BYTES,
    MAX_DATASET_ROWS,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Exact CSV header expected by `tide_lab::Quote` parsing (`lab/src/lib.rs:12`).
const HEADER: &str = "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty";
const REPLY_TIMEOUT: Duration = Duration::from_secs(15);

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn unique_temp_path(label: &str) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "tide-qh10l-{}-{label}-{seq}.csv",
        std::process::id()
    ))
}

/// Cleanup guard: removes the temp file/dir even when a test fails, and never
/// writes inside the repository.
struct TempArtifact {
    path: PathBuf,
}

impl TempArtifact {
    fn write(label: &str, contents: &[u8]) -> Self {
        let path = unique_temp_path(label);
        std::fs::write(&path, contents).expect("write temp dataset");
        Self { path }
    }

    fn reserved_missing(label: &str) -> Self {
        let path = unique_temp_path(label);
        assert!(!path.exists(), "reserved missing path must not exist");
        Self { path }
    }

    fn path_string(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

impl Drop for TempArtifact {
    fn drop(&mut self) {
        if self.path.is_dir() {
            let _ = std::fs::remove_dir_all(&self.path);
        } else {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn request(policy: LabPolicyChoice, tick_paise: i64, dataset: DatasetChoice) -> EvaluationRequest {
    EvaluationRequest {
        policy,
        tick_paise,
        dataset,
    }
}

fn bundled_request(policy: LabPolicyChoice) -> EvaluationRequest {
    request(policy, 1, DatasetChoice::Bundled)
}

fn wait_for_reply(handle: &mut EvaluationHandle) -> EvaluationReply {
    let deadline = Instant::now() + REPLY_TIMEOUT;
    loop {
        let mut replies = handle.poll();
        if !replies.is_empty() {
            assert_eq!(replies.len(), 1, "expected exactly one reply per run");
            return replies.remove(0);
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {REPLY_TIMEOUT:?} waiting for an evaluation reply"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn run_to_status(request: EvaluationRequest) -> EvaluationStatus {
    let mut handle = EvaluationHandle::open();
    let id = handle
        .submit(request)
        .expect("fresh worker accepts the first submit");
    assert_eq!(id, 0, "first run id starts at zero");
    let reply = wait_for_reply(&mut handle);
    assert_eq!(reply.id, id, "reply id must correlate with request id");
    assert!(
        handle.poll().is_empty(),
        "poll after draining must return no replies"
    );
    reply.status
}

fn run_ok(request: EvaluationRequest) -> EvaluationResult {
    match run_to_status(request) {
        EvaluationStatus::Completed(result) => result,
        other => panic!("expected Completed, got {other:?}"),
    }
}

fn run_err(request: EvaluationRequest) -> String {
    match run_to_status(request) {
        EvaluationStatus::Failed(error) => error,
        other => panic!("expected Failed, got {other:?}"),
    }
}

fn run_file_text(
    label: &str,
    contents: &[u8],
    policy: LabPolicyChoice,
    tick_paise: i64,
) -> EvaluationStatus {
    let artifact = TempArtifact::write(label, contents);
    run_to_status(request(
        policy,
        tick_paise,
        DatasetChoice::File(artifact.path_string()),
    ))
}

fn run_file_ok(
    label: &str,
    contents: &[u8],
    policy: LabPolicyChoice,
    tick_paise: i64,
) -> EvaluationResult {
    match run_file_text(label, contents, policy, tick_paise) {
        EvaluationStatus::Completed(result) => result,
        other => panic!("expected Completed, got {other:?}"),
    }
}

fn run_text_ok(label: &str, contents: &[u8]) -> EvaluationResult {
    run_file_ok(label, contents, LabPolicyChoice::Paper, 1)
}

fn run_text_err(label: &str, contents: &[u8]) -> String {
    match run_file_text(label, contents, LabPolicyChoice::Paper, 1) {
        EvaluationStatus::Failed(error) => error,
        other => panic!("expected Failed, got {other:?}"),
    }
}

fn assert_sha256_hex(value: &str) {
    assert_eq!(value.len(), 64, "fingerprint must be 64 hex chars: {value}");
    assert!(
        value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "fingerprint must be lowercase hex: {value}"
    );
}

fn single_row_dataset() -> String {
    format!("{HEADER}\n0,0,1,2,1,1\n")
}

fn repeated_rows_dataset(rows: usize) -> String {
    let row = "0,0,1,2,1,1\n";
    let mut text = String::with_capacity(HEADER.len() + 1 + rows * row.len());
    text.push_str(HEADER);
    text.push('\n');
    for _ in 0..rows {
        text.push_str(row);
    }
    assert_eq!(text.len(), HEADER.len() + 1 + rows * row.len());
    text
}

fn sample_result() -> EvaluationResult {
    EvaluationResult {
        policy_label: "Paper research".to_string(),
        tick_paise: 1,
        dataset_label: BUNDLED_FIXTURE_NAME.to_string(),
        dataset_rows: 1,
        dataset_fingerprint_sha256: "0".repeat(64),
        engine_version: "tide-lab 0.0.0".to_string(),
        final_state: "FLAT".to_string(),
        entries: 0,
        closed_net_paise: 0,
        locked: false,
        buy_fills: 0,
        sell_fills: 0,
        exit_target: 0,
        exit_stop: 0,
        exit_time: 0,
        exit_loss: 0,
        elapsed: Duration::from_millis(0),
    }
}

#[test]
fn constants_match_the_evaluation_contract() {
    assert!(!BUNDLED_FIXTURE.is_empty());
    assert_eq!(
        BUNDLED_FIXTURE.lines().next().expect("fixture has header"),
        HEADER
    );
    let non_empty_lines = BUNDLED_FIXTURE
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    assert_eq!(non_empty_lines, 1 + 13, "header plus 13 fixture rows");
    assert_eq!(BUNDLED_FIXTURE_NAME, "lab/fixtures/rounds.csv (bundled)");
    assert_eq!(MAX_DATASET_BYTES, 2 * 1024 * 1024);
    assert_eq!(MAX_DATASET_BYTES, 2_097_152);
    assert_eq!(MAX_DATASET_ROWS, 100_000);
    assert_eq!(HEADER.len(), 44);
}

#[test]
fn policy_choice_all_labels_and_copy_clone_semantics() {
    assert_eq!(
        LabPolicyChoice::ALL,
        [LabPolicyChoice::Certainty, LabPolicyChoice::Paper]
    );
    assert_eq!(LabPolicyChoice::Certainty.label(), "Certainty (abstains)");
    assert_eq!(LabPolicyChoice::Paper.label(), "Paper research");
    let original = LabPolicyChoice::Paper;
    let copied = original;
    let cloned = original.clone();
    assert_eq!(original, copied, "Copy must keep the source usable");
    assert_eq!(copied, cloned, "Clone must equal the original");
    assert_ne!(LabPolicyChoice::Certainty, LabPolicyChoice::Paper);
    assert_eq!(format!("{:?}", LabPolicyChoice::Certainty), "Certainty");
    let labels: Vec<&str> = LabPolicyChoice::ALL.iter().map(|p| p.label()).collect();
    assert_eq!(labels, vec!["Certainty (abstains)", "Paper research"]);
}

#[test]
fn dataset_choice_labels_and_equality() {
    assert_eq!(DatasetChoice::Bundled.label(), BUNDLED_FIXTURE_NAME);
    let raw = "  C:/data/rounds.csv  ".to_string();
    let file = DatasetChoice::File(raw.clone());
    assert_eq!(
        file.label(),
        raw,
        "File::label must return the raw, untrimmed path"
    );
    assert_eq!(file, DatasetChoice::File(raw.clone()));
    assert_ne!(file, DatasetChoice::File(raw.trim().to_string()));
    assert_ne!(file, DatasetChoice::Bundled);
    assert_ne!(
        DatasetChoice::Bundled,
        DatasetChoice::File(BUNDLED_FIXTURE_NAME.to_string())
    );
    let bundled = DatasetChoice::Bundled;
    assert_eq!(bundled, bundled.clone(), "Clone must equal the original");
}

#[test]
fn status_labels_and_failed_message_preservation() {
    assert_eq!(EvaluationStatus::Idle.label(), "Ready");
    assert_eq!(EvaluationStatus::Running.label(), "Running");
    assert_eq!(
        EvaluationStatus::Completed(sample_result()).label(),
        "Completed"
    );
    let failed = EvaluationStatus::Failed("worker exploded".to_string());
    assert_eq!(failed.label(), "Failed");
    match &failed {
        EvaluationStatus::Failed(message) => assert_eq!(message, "worker exploded"),
        other => panic!("unexpected status: {other:?}"),
    }
    assert_eq!(EvaluationStatus::Cancelled.label(), "Cancelled");
    assert_eq!(
        failed,
        EvaluationStatus::Failed("worker exploded".to_string())
    );
    assert_ne!(failed, EvaluationStatus::Failed("other".to_string()));
    assert_ne!(EvaluationStatus::Idle, EvaluationStatus::Running);
    let cancelled = EvaluationStatus::Cancelled;
    assert_eq!(cancelled.clone(), EvaluationStatus::Cancelled);
}

#[test]
fn request_result_and_reply_derives_round_trip() {
    let req = EvaluationRequest {
        policy: LabPolicyChoice::Paper,
        tick_paise: 1,
        dataset: DatasetChoice::Bundled,
    };
    assert_eq!(req, req.clone());
    let mut changed = req.clone();
    changed.tick_paise = 2;
    assert_ne!(req, changed);
    let debug_req = format!("{req:?}");
    assert!(debug_req.contains("Paper"), "{debug_req}");
    assert!(debug_req.contains("Bundled"), "{debug_req}");

    let result = sample_result();
    assert_eq!(result, result.clone());
    let mut changed_result = result.clone();
    changed_result.closed_net_paise = -1;
    assert_ne!(result, changed_result);
    let debug_result = format!("{result:?}");
    assert!(debug_result.contains("FLAT"), "{debug_result}");
    assert!(debug_result.contains("rounds.csv"), "{debug_result}");

    let reply = EvaluationReply {
        id: 7,
        status: EvaluationStatus::Completed(result.clone()),
    };
    assert_eq!(reply, reply.clone());
    assert_eq!(reply.id, 7);
    assert_eq!(reply.status, EvaluationStatus::Completed(result));
    let changed_reply = EvaluationReply {
        id: 8,
        status: reply.status.clone(),
    };
    assert_ne!(reply, changed_reply);
    let debug_reply = format!("{reply:?}");
    assert!(debug_reply.contains("id: 7"), "{debug_reply}");
}

#[test]
fn worker_open_is_usable_and_first_id_is_zero() {
    let mut handle = EvaluationHandle::open();
    assert!(
        handle.poll().is_empty(),
        "fresh worker has no pending reply"
    );
    let id = handle
        .submit(bundled_request(LabPolicyChoice::Paper))
        .expect("first submit accepted");
    assert_eq!(id, 0);
    let reply = wait_for_reply(&mut handle);
    assert_eq!(reply.id, 0);
    match reply.status {
        EvaluationStatus::Completed(result) => {
            assert_eq!(result.dataset_rows, 13);
            assert_eq!(result.entries, 2);
            assert_eq!(result.closed_net_paise, -2533);
            assert_eq!(result.final_state, "FLAT");
        }
        other => panic!("expected Completed, got {other:?}"),
    }
    assert!(handle.poll().is_empty(), "no extra replies after draining");
}

#[test]
fn worker_rejects_second_submit_until_reply_is_polled() {
    let mut handle = EvaluationHandle::open();
    let first = handle
        .submit(bundled_request(LabPolicyChoice::Paper))
        .expect("first submit accepted");
    assert_eq!(first, 0);
    assert!(
        handle
            .submit(bundled_request(LabPolicyChoice::Paper))
            .is_none(),
        "a second run must be refused while one is in flight"
    );
    assert!(
        handle
            .submit(bundled_request(LabPolicyChoice::Certainty))
            .is_none(),
        "a different request is also refused while in flight"
    );
    let reply = wait_for_reply(&mut handle);
    assert_eq!(reply.id, first);
    assert!(matches!(reply.status, EvaluationStatus::Completed(_)));
    let second = handle
        .submit(bundled_request(LabPolicyChoice::Certainty))
        .expect("submit succeeds after the reply is polled");
    assert_eq!(second, 1, "polling the reply advances the id counter");
    let reply = wait_for_reply(&mut handle);
    assert_eq!(reply.id, second);
    assert!(matches!(reply.status, EvaluationStatus::Completed(_)));
}

#[test]
fn worker_ids_increase_monotonically_across_sequential_runs() {
    let mut handle = EvaluationHandle::open();
    let mut seen = Vec::new();
    for expected in 0..3u64 {
        let id = handle
            .submit(bundled_request(LabPolicyChoice::Paper))
            .expect("sequential submit accepted");
        assert_eq!(id, expected);
        let reply = wait_for_reply(&mut handle);
        assert_eq!(reply.id, id, "reply id must correlate with request id");
        assert!(matches!(reply.status, EvaluationStatus::Completed(_)));
        seen.push(id);
        assert!(handle.poll().is_empty(), "drained worker must stay empty");
    }
    assert_eq!(seen, vec![0, 1, 2]);
    assert!(seen.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn failed_run_preserves_error_and_releases_in_flight_slot() {
    let mut handle = EvaluationHandle::open();
    let id = handle
        .submit(request(
            LabPolicyChoice::Paper,
            1,
            DatasetChoice::File("   ".to_string()),
        ))
        .expect("submit accepted");
    assert_eq!(id, 0);
    let reply = wait_for_reply(&mut handle);
    assert_eq!(reply.id, 0);
    assert_eq!(
        reply.status,
        EvaluationStatus::Failed("Dataset unavailable: choose a CSV file.".to_string())
    );
    assert_eq!(reply.status.label(), "Failed");
    let next = handle
        .submit(bundled_request(LabPolicyChoice::Paper))
        .expect("failed run must release the in-flight slot");
    assert_eq!(next, 1);
    let reply = wait_for_reply(&mut handle);
    assert_eq!(reply.id, 1);
    assert!(matches!(reply.status, EvaluationStatus::Completed(_)));
}

#[test]
fn cancel_before_any_submit_is_cleared_by_next_submit() {
    let mut handle = EvaluationHandle::open();
    handle.cancel();
    handle.cancel();
    // No timing assertion: submit resets the stale cancel flag before enqueue,
    // so the next run must reach Completed deterministically.
    let id = handle
        .submit(bundled_request(LabPolicyChoice::Paper))
        .expect("submit accepted after cancel");
    assert_eq!(id, 0);
    let reply = wait_for_reply(&mut handle);
    assert_eq!(reply.id, 0);
    match reply.status {
        EvaluationStatus::Completed(result) => {
            assert_eq!(result.dataset_rows, 13);
            assert_eq!(result.closed_net_paise, -2533);
        }
        other => panic!("stale cancel must not leak into the next run: {other:?}"),
    }
    let reply = wait_for_reply_after_submit(&mut handle);
    assert_eq!(reply.id, 1);
    assert!(matches!(reply.status, EvaluationStatus::Completed(_)));
}

fn wait_for_reply_after_submit(handle: &mut EvaluationHandle) -> EvaluationReply {
    handle
        .submit(bundled_request(LabPolicyChoice::Paper))
        .expect("follow-up submit accepted");
    wait_for_reply(handle)
}

#[test]
fn dropping_handle_with_run_in_flight_does_not_panic_or_hang() {
    let text = repeated_rows_dataset(MAX_DATASET_ROWS);
    let artifact = TempArtifact::write("drop-in-flight", text.as_bytes());
    let mut handle = EvaluationHandle::open();
    let id = handle.submit(request(
        LabPolicyChoice::Paper,
        1,
        DatasetChoice::File(artifact.path_string()),
    ));
    assert_eq!(id, Some(0));
    drop(handle);
    // Bounded wait for the detached worker to observe cancellation and close
    // the temp file before cleanup. No outcome or duration is asserted.
    let deadline = Instant::now() + REPLY_TIMEOUT;
    while artifact.path.exists() && Instant::now() < deadline {
        if std::fs::remove_file(&artifact.path).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(artifact);
}

#[test]
fn bundled_paper_matches_the_lab_oracle_exactly() {
    let result = run_ok(bundled_request(LabPolicyChoice::Paper));
    assert_eq!(result.policy_label, LabPolicyChoice::Paper.label());
    assert_eq!(result.policy_label, "Paper research");
    assert_eq!(result.tick_paise, 1);
    assert_eq!(result.dataset_label, BUNDLED_FIXTURE_NAME);
    assert_eq!(result.dataset_rows, 13);
    assert_eq!(result.entries, 2);
    assert_eq!(result.closed_net_paise, -2533);
    assert_eq!(result.final_state, "FLAT");
    assert!(!result.locked);
    assert_eq!(result.buy_fills, 2);
    assert_eq!(result.sell_fills, 2);
    assert_eq!(result.exit_target, 1);
    assert_eq!(result.exit_stop, 1);
    assert_eq!(result.exit_time, 0);
    assert_eq!(result.exit_loss, 0);
    assert!(result.engine_version.starts_with("tide-lab "));
    let version = result
        .engine_version
        .strip_prefix("tide-lab ")
        .expect("engine_version carries the tide-lab prefix");
    assert!(!version.is_empty());
    assert!(
        version.chars().all(|c| c.is_ascii_digit() || c == '.'),
        "unexpected engine version: {version}"
    );
    assert_sha256_hex(&result.dataset_fingerprint_sha256);
    assert!(
        result.elapsed <= Duration::from_secs(60),
        "elapsed field should be accessible and sane: {:?}",
        result.elapsed
    );
}

#[test]
fn bundled_runs_are_deterministic() {
    let first = run_ok(bundled_request(LabPolicyChoice::Paper));
    let second = run_ok(bundled_request(LabPolicyChoice::Paper));
    assert_sha256_hex(&first.dataset_fingerprint_sha256);
    assert_eq!(
        first.dataset_fingerprint_sha256,
        second.dataset_fingerprint_sha256
    );
    assert_eq!(first.policy_label, second.policy_label);
    assert_eq!(first.tick_paise, second.tick_paise);
    assert_eq!(first.dataset_label, second.dataset_label);
    assert_eq!(first.dataset_rows, second.dataset_rows);
    assert_eq!(first.engine_version, second.engine_version);
    assert_eq!(first.final_state, second.final_state);
    assert_eq!(first.entries, second.entries);
    assert_eq!(first.closed_net_paise, second.closed_net_paise);
    assert_eq!(first.locked, second.locked);
    assert_eq!(first.buy_fills, second.buy_fills);
    assert_eq!(first.sell_fills, second.sell_fills);
    assert_eq!(first.exit_target, second.exit_target);
    assert_eq!(first.exit_stop, second.exit_stop);
    assert_eq!(first.exit_time, second.exit_time);
    assert_eq!(first.exit_loss, second.exit_loss);
}

#[test]
fn bundled_certainty_policy_abstains_with_zero_activity() {
    let certainty = run_ok(bundled_request(LabPolicyChoice::Certainty));
    assert_eq!(certainty.policy_label, LabPolicyChoice::Certainty.label());
    assert_eq!(certainty.policy_label, "Certainty (abstains)");
    assert_eq!(certainty.dataset_label, BUNDLED_FIXTURE_NAME);
    assert_eq!(certainty.dataset_rows, 13);
    assert_eq!(certainty.entries, 0);
    assert_eq!(certainty.closed_net_paise, 0);
    assert_eq!(certainty.final_state, "FLAT");
    assert!(!certainty.locked);
    assert_eq!(certainty.buy_fills, 0);
    assert_eq!(certainty.sell_fills, 0);
    assert_eq!(certainty.exit_target, 0);
    assert_eq!(certainty.exit_stop, 0);
    assert_eq!(certainty.exit_time, 0);
    assert_eq!(certainty.exit_loss, 0);
    assert_eq!(certainty.tick_paise, 1);
    assert_sha256_hex(&certainty.dataset_fingerprint_sha256);
    let paper = run_ok(bundled_request(LabPolicyChoice::Paper));
    assert_eq!(
        certainty.dataset_fingerprint_sha256, paper.dataset_fingerprint_sha256,
        "fingerprint depends only on dataset bytes, not policy"
    );
}

#[test]
fn file_dataset_with_bundled_fixture_matches_bundled_oracle() {
    let artifact = TempArtifact::write("bundled-copy", BUNDLED_FIXTURE.as_bytes());
    let path = artifact.path_string();
    let bundled = run_ok(bundled_request(LabPolicyChoice::Paper));
    let from_file = run_ok(request(
        LabPolicyChoice::Paper,
        1,
        DatasetChoice::File(path.clone()),
    ));
    assert_eq!(from_file.dataset_label, path);
    assert_ne!(from_file.dataset_label, BUNDLED_FIXTURE_NAME);
    assert_eq!(
        from_file.dataset_fingerprint_sha256,
        bundled.dataset_fingerprint_sha256
    );
    assert_eq!(from_file.dataset_rows, 13);
    assert_eq!(from_file.dataset_rows, bundled.dataset_rows);
    assert_eq!(from_file.entries, 2);
    assert_eq!(from_file.entries, bundled.entries);
    assert_eq!(from_file.closed_net_paise, -2533);
    assert_eq!(from_file.closed_net_paise, bundled.closed_net_paise);
    assert_eq!(from_file.final_state, "FLAT");
    assert_eq!(from_file.final_state, bundled.final_state);
    assert_eq!(from_file.locked, bundled.locked);
    assert_eq!(from_file.buy_fills, bundled.buy_fills);
    assert_eq!(from_file.sell_fills, bundled.sell_fills);
    assert_eq!(from_file.exit_target, bundled.exit_target);
    assert_eq!(from_file.exit_stop, bundled.exit_stop);
    assert_eq!(from_file.exit_time, bundled.exit_time);
    assert_eq!(from_file.exit_loss, bundled.exit_loss);
    assert_eq!(from_file.policy_label, bundled.policy_label);
    assert_eq!(from_file.tick_paise, bundled.tick_paise);
    assert_eq!(from_file.engine_version, bundled.engine_version);
}

#[test]
fn file_path_is_trimmed_for_io_and_label_but_choice_label_stays_raw() {
    let artifact = TempArtifact::write("trim-path", single_row_dataset().as_bytes());
    let trimmed_path = artifact.path_string();
    let raw = format!("  \t{}  ", trimmed_path);
    let choice = DatasetChoice::File(raw.clone());
    assert_eq!(choice.label(), raw);
    let result = run_ok(request(LabPolicyChoice::Paper, 1, choice));
    assert_eq!(result.dataset_label, trimmed_path);
    assert!(!result.dataset_label.starts_with(' '));
    assert!(!result.dataset_label.ends_with(' '));
    assert_eq!(result.dataset_rows, 1);
    assert_eq!(result.entries, 0);
    assert_eq!(result.final_state, "FLAT");
}

#[test]
fn empty_and_whitespace_paths_are_rejected() {
    for raw in ["", " ", "   ", "\t", "\n", " \t \n "] {
        let status = run_to_status(request(
            LabPolicyChoice::Paper,
            1,
            DatasetChoice::File(raw.to_string()),
        ));
        assert_eq!(
            status,
            EvaluationStatus::Failed("Dataset unavailable: choose a CSV file.".to_string()),
            "raw path {raw:?}"
        );
    }
}

#[test]
fn missing_path_is_rejected_as_dataset_unavailable() {
    let missing = TempArtifact::reserved_missing("missing-dataset");
    let path = missing.path_string();
    let err = run_err(request(
        LabPolicyChoice::Paper,
        1,
        DatasetChoice::File(path.clone()),
    ));
    assert!(err.contains("Dataset unavailable"), "{err}");
    assert!(
        err.contains(&path),
        "missing-path error should name the path: {err}"
    );
}

#[test]
fn invalid_utf8_file_is_rejected() {
    let artifact = TempArtifact::write("invalid-utf8", &[b'a', 0xff, 0xfe, b'\n']);
    let path = artifact.path_string();
    let err = run_err(request(
        LabPolicyChoice::Paper,
        1,
        DatasetChoice::File(path.clone()),
    ));
    assert!(err.contains("Dataset unreadable"), "{err}");
    assert!(err.contains("not valid UTF-8"), "{err}");
    assert!(err.contains(&path), "{err}");
}

#[test]
fn oversized_file_is_rejected_by_byte_bound() {
    let contents = vec![b'a'; MAX_DATASET_BYTES + 1];
    let artifact = TempArtifact::write("oversize", &contents);
    let err = run_err(request(
        LabPolicyChoice::Paper,
        1,
        DatasetChoice::File(artifact.path_string()),
    ));
    assert_eq!(
        err,
        format!("Dataset rejected: exceeds the {MAX_DATASET_BYTES} byte bound.")
    );
    assert!(err.contains("exceeds"), "{err}");
    assert!(err.contains("byte bound"), "{err}");
    assert_eq!(MAX_DATASET_BYTES + 1, 2_097_153);

    // Exactly at the byte bound is not rejected by the size check; parsing
    // fails later on the header instead.
    let at_bound = vec![b'a'; MAX_DATASET_BYTES];
    let artifact = TempArtifact::write("at-byte-bound", &at_bound);
    let err = run_err(request(
        LabPolicyChoice::Paper,
        1,
        DatasetChoice::File(artifact.path_string()),
    ));
    assert_eq!(err, "row 1: invalid CSV header");
    assert!(!err.contains("exceeds"), "{err}");
}

#[test]
fn invalid_ticks_are_rejected_and_dataset_errors_take_precedence() {
    for tick in [0i64, -1, 10_001] {
        let err = run_err(request(
            LabPolicyChoice::Paper,
            tick,
            DatasetChoice::Bundled,
        ));
        assert_eq!(err, "set tick size in paise", "tick {tick}");
        assert!(err.contains("tick"), "{err}");
    }
    // Dataset loading happens before tick validation inside the worker.
    let err = run_err(request(
        LabPolicyChoice::Paper,
        0,
        DatasetChoice::File("   ".to_string()),
    ));
    assert_eq!(err, "Dataset unavailable: choose a CSV file.");
}

#[test]
fn tick_boundary_values_one_and_ten_thousand_behave_as_designed() {
    let tick_one = run_ok(request(LabPolicyChoice::Paper, 1, DatasetChoice::Bundled));
    assert_eq!(tick_one.tick_paise, 1);
    assert_eq!(tick_one.entries, 2);
    assert_eq!(tick_one.closed_net_paise, -2533);

    // tick=10000 is the inclusive upper bound accepted by Lab::new, but the
    // bundled fixture prices are not multiples of 10000, so stepping rejects.
    let bundled_tick_max = run_err(request(
        LabPolicyChoice::Paper,
        10_000,
        DatasetChoice::Bundled,
    ));
    assert_eq!(bundled_tick_max, "row 2: off tick");
    assert!(bundled_tick_max.contains("tick"));

    // tick=10000 succeeds when both prices are aligned to the tick.
    let aligned = format!("{HEADER}\n0,0,10000,20000,300,100\n");
    let tick_max = run_file_ok(
        "tick-max-aligned",
        aligned.as_bytes(),
        LabPolicyChoice::Paper,
        10_000,
    );
    assert_eq!(tick_max.tick_paise, 10_000);
    assert_eq!(tick_max.dataset_rows, 1);
    assert_eq!(tick_max.entries, 0);
    assert_eq!(tick_max.closed_net_paise, 0);
    assert_eq!(tick_max.final_state, "FLAT");
    assert_eq!(tick_max.policy_label, "Paper research");
    assert_eq!(tick_max.buy_fills, 0);
    assert_eq!(tick_max.sell_fills, 0);
}

#[test]
fn bad_header_header_only_empty_and_blank_files_are_rejected() {
    assert_eq!(
        run_text_err("bad-header", b"a,b,c\n1,2,3\n"),
        "row 1: invalid CSV header"
    );
    assert_eq!(
        run_text_err("header-only", format!("{HEADER}\n").as_bytes()),
        "Dataset rejected: no data rows."
    );
    assert_eq!(
        run_text_err("header-no-newline", HEADER.as_bytes()),
        "Dataset rejected: no data rows."
    );
    assert_eq!(
        run_text_err(
            "header-blank-lines",
            format!("{HEADER}\n\n   \n").as_bytes()
        ),
        "Dataset rejected: no data rows."
    );
    assert_eq!(
        run_text_err("empty-file", b""),
        "Dataset rejected: missing CSV header."
    );
    assert_eq!(
        run_text_err("blank-lines-only", b"\n\n   \n\t\n"),
        "Dataset rejected: missing CSV header."
    );
}

#[test]
fn invalid_quote_error_reports_one_based_line_number() {
    let bad = format!("{HEADER}\n0,0,1,2,1,1\n0,0,1,2,1,bad\n");
    assert_eq!(
        run_text_err("bad-row-line3", bad.as_bytes()),
        "row 3: bad integer"
    );

    // Blank lines still advance the reported line index.
    let blank_then_bad = format!("{HEADER}\n\n0,0,1,2,1,bad\n");
    assert_eq!(
        run_text_err("blank-then-bad-line3", blank_then_bad.as_bytes()),
        "row 3: bad integer"
    );

    let short_row = format!("{HEADER}\n0,0,1,2,1\n");
    assert_eq!(
        run_text_err("short-row", short_row.as_bytes()),
        "row 2: bad integer"
    );

    let long_row = format!("{HEADER}\n0,0,1,2,1,1,9\n");
    assert_eq!(
        run_text_err("long-row", long_row.as_bytes()),
        "row 2: invalid book or future timestamp"
    );

    // Step-level rejection also carries the one-based row number.
    let regression = format!("{HEADER}\n100,100,1,2,1,1\n50,50,1,2,1,1\n");
    assert_eq!(
        run_text_err("clock-regression", regression.as_bytes()),
        "row 3: clock regression"
    );
}

#[test]
fn trailing_crlf_and_trailing_spaces_are_accepted_with_same_metrics() {
    let lf = run_text_ok("trailing-lf", format!("{HEADER}\n0,0,1,2,1,1\n").as_bytes());
    let crlf = run_text_ok(
        "trailing-crlf",
        format!("{HEADER}\r\n0,0,1,2,1,1\r\n").as_bytes(),
    );
    let spaces = run_text_ok(
        "trailing-spaces",
        format!("{HEADER}   \n0,0,1,2,1,1   \n").as_bytes(),
    );
    let tabs = run_text_ok(
        "trailing-tabs",
        format!("{HEADER}\t\n0,0,1,2,1,1\t\n").as_bytes(),
    );
    let mixed = run_text_ok(
        "trailing-mixed",
        format!("{HEADER} \t\r\n0,0,1,2,1,1 \t\r\n").as_bytes(),
    );
    let cases = [
        ("lf", &lf),
        ("crlf", &crlf),
        ("spaces", &spaces),
        ("tabs", &tabs),
        ("mixed", &mixed),
    ];
    for (name, result) in cases {
        assert_eq!(result.dataset_rows, 1, "{name}");
        assert_eq!(result.entries, 0, "{name}");
        assert_eq!(result.closed_net_paise, 0, "{name}");
        assert_eq!(result.buy_fills, 0, "{name}");
        assert_eq!(result.sell_fills, 0, "{name}");
        assert_eq!(result.exit_target, 0, "{name}");
        assert_eq!(result.final_state, "FLAT", "{name}");
        assert_sha256_hex(&result.dataset_fingerprint_sha256);
    }
}

#[test]
fn leading_whitespace_is_not_trimmed_from_header_or_rows() {
    let leading_header = format!(" {HEADER}\n0,0,1,2,1,1\n");
    assert_eq!(
        run_text_err("leading-header-space", leading_header.as_bytes()),
        "row 1: invalid CSV header"
    );
    let leading_tab_header = format!("\t{HEADER}\n0,0,1,2,1,1\n");
    assert_eq!(
        run_text_err("leading-header-tab", leading_tab_header.as_bytes()),
        "row 1: invalid CSV header"
    );
    let leading_row = format!("{HEADER}\n 0,0,1,2,1,1\n");
    assert_eq!(
        run_text_err("leading-row-space", leading_row.as_bytes()),
        "row 2: bad integer"
    );
}

#[test]
fn blank_lines_between_rows_are_ignored_and_not_counted() {
    let with_blanks = format!("{HEADER}\n\n0,0,1,2,1,1\n\n0,0,1,2,1,1\n\n   \n");
    let result = run_text_ok("blank-lines-between", with_blanks.as_bytes());
    assert_eq!(result.dataset_rows, 2);
    assert_eq!(result.entries, 0);
    assert_eq!(result.closed_net_paise, 0);
    assert_eq!(result.final_state, "FLAT");
    let no_blanks = run_text_ok(
        "no-blanks",
        format!("{HEADER}\n0,0,1,2,1,1\n0,0,1,2,1,1\n").as_bytes(),
    );
    assert_eq!(no_blanks.dataset_rows, 2);
    assert_ne!(
        result.dataset_fingerprint_sha256, no_blanks.dataset_fingerprint_sha256,
        "blank lines still hash as raw text even though metrics match"
    );
}

#[test]
fn fingerprint_hashes_raw_text_bytes_and_differs_for_equivalent_metrics() {
    let lf = run_text_ok("fp-lf", format!("{HEADER}\n0,0,1,2,1,1\n").as_bytes());
    let crlf = run_text_ok("fp-crlf", format!("{HEADER}\r\n0,0,1,2,1,1\r\n").as_bytes());
    let spaced = run_text_ok(
        "fp-spaced",
        format!("{HEADER}   \n0,0,1,2,1,1   \n").as_bytes(),
    );
    // SHA-256 of the exact raw byte strings constructed above.
    assert_eq!(
        lf.dataset_fingerprint_sha256,
        "6a6505e079d54e782aa88e854dbd76e356942423405682ae11d27b62950c0ae3"
    );
    assert_eq!(
        crlf.dataset_fingerprint_sha256,
        "dd17055f167d9689b4391ef113dc0961772f4e4704d8ec43e7d082545125436b"
    );
    assert_eq!(
        spaced.dataset_fingerprint_sha256,
        "78f2416589e7619d99d9d2bd460af287cc343c92aa0cc5f3d4e7c72dfc9c9b1d"
    );
    assert_ne!(
        lf.dataset_fingerprint_sha256, crlf.dataset_fingerprint_sha256,
        "CRLF vs LF must change the raw-text fingerprint"
    );
    assert_ne!(
        lf.dataset_fingerprint_sha256, spaced.dataset_fingerprint_sha256,
        "trailing spaces must change the raw-text fingerprint"
    );
    assert_ne!(
        crlf.dataset_fingerprint_sha256,
        spaced.dataset_fingerprint_sha256
    );
    for result in [&lf, &crlf, &spaced] {
        assert_eq!(result.dataset_rows, 1);
        assert_eq!(result.entries, 0);
        assert_eq!(result.closed_net_paise, 0);
        assert_eq!(result.final_state, "FLAT");
        assert_eq!(result.buy_fills, 0);
        assert_eq!(result.sell_fills, 0);
    }
}

#[test]
fn row_cap_allows_exactly_one_hundred_thousand_rows_under_the_byte_cap() {
    let text = repeated_rows_dataset(MAX_DATASET_ROWS);
    assert!(
        text.len() <= MAX_DATASET_BYTES,
        "generated dataset must stay under the byte cap: {} bytes",
        text.len()
    );
    assert_eq!(text.len(), 45 + MAX_DATASET_ROWS * 12);
    assert_eq!(text.len(), 1_200_045);
    let artifact = TempArtifact::write("row-cap-ok", text.as_bytes());
    let path = artifact.path_string();
    let result = run_ok(request(
        LabPolicyChoice::Paper,
        1,
        DatasetChoice::File(path.clone()),
    ));
    assert_eq!(result.dataset_label, path);
    assert_eq!(result.dataset_rows, MAX_DATASET_ROWS);
    assert_eq!(result.dataset_rows, 100_000);
    assert_eq!(result.entries, 0);
    assert_eq!(result.closed_net_paise, 0);
    assert_eq!(result.final_state, "FLAT");
    assert_eq!(result.buy_fills, 0);
    assert_eq!(result.sell_fills, 0);
    assert_sha256_hex(&result.dataset_fingerprint_sha256);
}

#[test]
fn row_cap_rejects_one_more_than_one_hundred_thousand_rows() {
    let text = repeated_rows_dataset(MAX_DATASET_ROWS + 1);
    assert!(
        text.len() <= MAX_DATASET_BYTES,
        "byte cap must not be the trigger for the row-cap failure: {} bytes",
        text.len()
    );
    assert_eq!(text.len(), 45 + (MAX_DATASET_ROWS + 1) * 12);
    assert_eq!(text.len(), 1_200_057);
    let artifact = TempArtifact::write("row-cap-over", text.as_bytes());
    let err = run_err(request(
        LabPolicyChoice::Paper,
        1,
        DatasetChoice::File(artifact.path_string()),
    ));
    assert_eq!(err, "Dataset rejected: more than 100000 rows.");
    assert!(err.contains("more than 100000 rows"), "{err}");
}
