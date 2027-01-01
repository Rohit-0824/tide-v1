#![forbid(unsafe_code)]
//! QH-10K adversarial public-API contract tests for `tide_lab::agents::Committee`.
//!
//! Every expectation below is derived from base commit
//! 62494a85cf71dae96f65e257a3a14699cd2f82f3 (`lab/src/agents.rs`, `lab/src/lib.rs`,
//! `lab/src/agents/tests.rs`, `lab/fixtures/rounds.csv`). Only `Committee::train` and
//! `Committee::evaluate` are exercised. All filesystem writes stay in unique temporary
//! directories under `std::env::temp_dir()` and are removed on drop; the repository tree is
//! read-only, including the checked-in fixture.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use tide_lab::agents::Committee;

const HEADER_LINE: &str = "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty";
const DAY_MS: i64 = 86_400_000;
const IST_OFFSET_MS: i64 = 19_800_000;
const FIXTURE_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/rounds.csv");

const ZERO_VOTE: &str = r#"{"n":0,"wins":0,"score_bp":null,"stress_sum_p":0,"extra_loss_p":0}"#;
const RUN_SAMPLES_0: &str =
    r#"{"type":"run","mode":"SIMULATION_ONLY","samples":0,"tick_p":1,"shares":100}"#;
const END_COMPLETE: &str = r#"{"type":"end","status":"COMPLETE"}"#;
const BASELINE_FIXTURE: &str = r#"{"type":"summary","policy":"baseline","flat":true,"locked":false,"candidates":2,"approved":2,"closed":2,"wins":1,"losses":1,"win_rate_bp":5000,"net_p":-2533,"return_pct":-0.050660,"closed_drawdown_p":3613,"loss_pause":false}"#;
const AGENTS_FIXTURE_FULL: &str = r#"{"type":"summary","policy":"agents","flat":true,"locked":false,"candidates":2,"approved":2,"closed":2,"wins":1,"losses":1,"win_rate_bp":5000,"net_p":-2533,"return_pct":-0.050660,"closed_drawdown_p":3613,"loss_pause":false}"#;
const AGENTS_FIXTURE_UNTRAINED: &str = r#"{"type":"summary","policy":"agents","flat":true,"locked":false,"candidates":3,"approved":0,"closed":0,"wins":0,"losses":0,"win_rate_bp":null,"net_p":0,"return_pct":0.000000,"closed_drawdown_p":0,"loss_pause":false}"#;

static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let mut path = std::env::temp_dir();
        path.push(format!(
            "tide-qh10k-{}-{}-{}",
            std::process::id(),
            label,
            id
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create unique temp directory");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, name: &str, contents: &str) {
        std::fs::write(self.path.join(name), contents).expect("write temp file");
    }

    fn write_bytes(&self, name: &str, contents: &[u8]) {
        std::fs::write(self.path.join(name), contents).expect("write temp bytes");
    }

    fn remove(&self, name: &str) {
        std::fs::remove_file(self.path.join(name)).expect("remove temp file");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn fixture_csv() -> String {
    std::fs::read_to_string(FIXTURE_PATH).expect("read lab fixture")
}

fn fixture_rows() -> Vec<String> {
    let text = fixture_csv();
    let rows: Vec<String> = text.lines().skip(1).map(str::to_owned).collect();
    assert_eq!(rows.len(), 13, "fixture data row count");
    rows
}

fn shifted_row(row: &str, delta: i64) -> String {
    let fields: Vec<&str> = row.split(',').collect();
    assert_eq!(fields.len(), 6, "expected six fields in {row}");
    let now: i64 = fields[0].parse().expect("now_ms integer");
    let source: i64 = fields[1].parse().expect("source_ms integer");
    format!(
        "{},{},{},{},{},{}",
        now + delta,
        source + delta,
        fields[2],
        fields[3],
        fields[4],
        fields[5]
    )
}

fn rows_csv(rows: &[String], delta: i64) -> String {
    let mut out = String::from(HEADER_LINE);
    out.push('\n');
    for row in rows {
        out.push_str(&shifted_row(row, delta));
        out.push('\n');
    }
    out
}

/// First fixture trade (rows q1..q7): completes flat with a single +1080 net outcome.
fn winning_day_csv(day: i64) -> String {
    let rows = fixture_rows();
    rows_csv(&rows[..7], day * DAY_MS)
}

/// Whole fixture shifted by whole IST days; all timestamp differences are unchanged.
fn shifted_fixture_csv(day: i64) -> String {
    let rows = fixture_rows();
    rows_csv(&rows, day * DAY_MS)
}

fn flat_session_csv(now_ms: i64) -> String {
    format!("{HEADER_LINE}\n{now_ms},{now_ms},9999,10000,300,100\n")
}

fn write_winning_days(dir: &TempDir, days: i64) {
    for day in 0..days {
        dir.write(&format!("day-{day:03}.csv"), &winning_day_csv(day));
    }
}

fn decision_line(
    now_ms: i64,
    ask_p: i64,
    rise_ticks: i64,
    span_ms: i64,
    imbalance_pct: i64,
    spread_ticks: i64,
    vote: &str,
    reason: &str,
) -> String {
    format!(
        r#"{{"type":"decision","now_ms":{now_ms},"ask_p":{ask_p},"rise_ticks":{rise_ticks},"span_ms":{span_ms},"imbalance_pct":{imbalance_pct},"spread_ticks":{spread_ticks},"momentum":{vote},"depth":{vote},"cost":{vote},"reason":"{reason}"}}"#
    )
}

fn event_line(now_ms: i64, action: &str) -> String {
    format!(r#"{{"type":"event","now_ms":{now_ms},"action":"{action}"}}"#)
}

fn eval_bytes(committee: &Committee, input: &[u8]) -> (Result<(), String>, Vec<String>) {
    let mut lines = Vec::new();
    let result = committee.evaluate(input, |line| lines.push(line));
    (result, lines)
}

fn eval_str(committee: &Committee, input: &str) -> (Result<(), String>, Vec<String>) {
    eval_bytes(committee, input.as_bytes())
}

fn eval_ok(committee: &Committee, input: &str) -> Vec<String> {
    let (result, lines) = eval_str(committee, input);
    match result {
        Ok(()) => lines,
        Err(err) => panic!("expected evaluation Ok, got Err({err}) with lines {lines:?}"),
    }
}

fn eval_err(committee: &Committee, input: &str) -> (String, Vec<String>) {
    let (result, lines) = eval_str(committee, input);
    match result {
        Ok(()) => panic!("expected evaluation Err, got Ok with lines {lines:?}"),
        Err(err) => (err, lines),
    }
}

fn line_starting<'a>(lines: &'a [String], prefix: &str) -> &'a str {
    lines
        .iter()
        .find(|line| line.starts_with(prefix))
        .map(String::as_str)
        .unwrap_or_else(|| panic!("missing line starting {prefix:?} in {lines:?}"))
}

fn train_at_err(path: &Path, tick: i64) -> String {
    match Committee::train(path, tick) {
        Ok(_) => panic!("expected training Err for {path:?}"),
        Err(err) => err,
    }
}

fn train_err(dir: &TempDir, tick: i64) -> String {
    train_at_err(dir.path(), tick)
}

fn train_ok(dir: &TempDir, tick: i64) -> Committee {
    match Committee::train(dir.path(), tick) {
        Ok(committee) => committee,
        Err(err) => panic!("expected training Ok, got Err({err})"),
    }
}

fn assert_train_case(dir: &TempDir, content: &str, expected: &str) {
    dir.write("case.csv", content);
    assert_eq!(
        train_err(dir, 1),
        expected,
        "unexpected training result for {content:?}"
    );
}

#[test]
fn untrained_committee_evaluates_fixture_with_exact_oracle_lines() {
    let dir = TempDir::new("untrained-fixture");
    let committee = train_ok(&dir, 1);
    let lines = eval_ok(&committee, &fixture_csv());

    let expected = vec![
        RUN_SAMPLES_0.to_string(),
        // Row 4 (q3): baseline guard first passes; filtered session asks the empty model.
        decision_line(
            200,
            10_000,
            2,
            200,
            50,
            1,
            ZERO_VOTE,
            "INSUFFICIENT_HISTORY",
        ),
        // Row 7 (q6): baseline is holding, filtered never entered, so it asks again.
        decision_line(
            500,
            10_039,
            39,
            200,
            50,
            1,
            ZERO_VOTE,
            "INSUFFICIENT_HISTORY",
        ),
        // Row 11 (q10): fresh window after the 4000ms gap.
        decision_line(
            4200,
            10_000,
            2,
            200,
            50,
            1,
            ZERO_VOTE,
            "INSUFFICIENT_HISTORY",
        ),
        BASELINE_FIXTURE.to_string(),
        AGENTS_FIXTURE_UNTRAINED.to_string(),
        END_COMPLETE.to_string(),
    ];
    assert_eq!(lines, expected);
    assert!(lines.iter().all(|line| !line.contains('\n')));
    assert!(lines[0].contains("SIMULATION_ONLY"));
    assert!(lines[4].contains(r#""net_p":-2533"#));
    assert!(lines[5].contains(r#""win_rate_bp":null"#));
    assert!(!lines.concat().contains("PAPER_ACCEPT"));
}

#[test]
fn empty_folder_train_bypasses_tick_validation() {
    let dir = TempDir::new("tick-bypass");
    // Sharp edge (agents.rs:335-357, 359-363; lib.rs:150-153): tick is validated only when
    // learn() constructs Session::new, so an empty or non-CSV-only folder returns Ok even
    // for tick 0 or 10001.
    let zero_tick = train_ok(&dir, 0);
    let _ = train_ok(&dir, 10_001);

    // evaluate() builds both Sessions before emitting anything (agents.rs:378-385), so an
    // invalid tick yields an error with zero emitted lines.
    let (result, lines) = eval_str(&zero_tick, &flat_session_csv(0));
    assert_eq!(result.unwrap_err(), "set tick size in paise");
    assert!(lines.is_empty());

    let csv_dir = TempDir::new("tick-bypass-csv");
    csv_dir.write("a.csv", &winning_day_csv(0));
    assert_eq!(
        train_err(&csv_dir, 0),
        "history file 1: set tick size in paise"
    );
    assert_eq!(
        train_err(&csv_dir, 10_001),
        "history file 1: set tick size in paise"
    );
}

#[test]
fn missing_or_non_directory_folder_is_rejected() {
    let dir = TempDir::new("missing-folder");
    let missing = dir.path().join("absent");
    assert_eq!(train_at_err(&missing, 1), "cannot read history directory");
    dir.write("plain.txt", "not a directory");
    assert_eq!(
        train_at_err(&dir.path().join("plain.txt"), 1),
        "cannot read history directory"
    );
}

#[test]
fn non_csv_entries_are_ignored_and_extension_is_exact_lowercase() {
    let dir = TempDir::new("extension-filter");
    // Only `p.extension() == Some("csv")` is selected (agents.rs:339). Uppercase,
    // dotfiles, no-extension, and double-extension files must never be opened.
    dir.write("notes.txt", "not valid csv\n");
    dir.write("UPPER.CSV", "not valid csv\n");
    dir.write("data.csv.bak", "not valid csv\n");
    dir.write("x.csv.txt", "not valid csv\n");
    dir.write("csv", "not valid csv\n");
    dir.write(".csv", "not valid csv\n");
    std::fs::create_dir(dir.path().join("plain-dir")).expect("create plain dir");
    let nested = dir.path().join("nested");
    std::fs::create_dir(&nested).expect("create nested dir");
    std::fs::write(nested.join("bad.csv"), "not valid csv\n").expect("write nested csv");

    let committee = train_ok(&dir, 1);
    let lines = eval_ok(&committee, &fixture_csv());
    assert_eq!(lines[0].as_str(), RUN_SAMPLES_0);
    assert_eq!(lines.last().unwrap().as_str(), END_COMPLETE);
    assert!(!lines.concat().contains("PAPER_ACCEPT"));

    // A directory whose name ends in `.csv` hits the symlink/regular-file guard
    // (agents.rs:339-342). The same branch rejects symlinked `.csv` entries; symlinks are
    // not created here because unprivileged symlink creation is platform-dependent.
    let trap = TempDir::new("csv-directory-trap");
    std::fs::create_dir(trap.path().join("trap.csv")).expect("create .csv directory");
    assert_eq!(train_err(&trap, 1), "regular CSV files only");
}

#[test]
fn filenames_sort_lexicographically_and_dates_come_from_records() {
    // files.sort() at agents.rs:346 orders by filename; read_session then requires strictly
    // increasing record days via after_day (agents.rs:316-321).
    let bad = TempDir::new("sort-bad");
    bad.write("01-later.csv", &winning_day_csv(1));
    bad.write("02-earlier.csv", &winning_day_csv(0));
    assert_eq!(
        train_err(&bad, 1),
        "history file 2: each file must be one strictly later IST day"
    );

    let good = TempDir::new("sort-good");
    good.write("02-later.csv", &winning_day_csv(1));
    good.write("01-earlier.csv", &winning_day_csv(0));
    let committee = train_ok(&good, 1);
    let lines = eval_ok(&committee, &shifted_fixture_csv(2));
    assert_eq!(
        lines[0].as_str(),
        r#"{"type":"run","mode":"SIMULATION_ONLY","samples":2,"tick_p":1,"shares":100}"#
    );
    assert_eq!(lines.last().unwrap().as_str(), END_COMPLETE);
    let baseline = line_starting(&lines, r#"{"type":"summary","policy":"baseline""#);
    assert!(baseline.contains(r#""net_p":-2533"#));
}

#[test]
fn ist_day_boundary_duplicate_and_out_of_order_days_rejected() {
    // day(ms) = (ms + 19_800_000) / 86_400_000 (agents.rs:12-14), so 66_599_999 is still
    // day 0 and 66_600_000 is day 1.
    let boundary_ms = DAY_MS - IST_OFFSET_MS;
    assert_eq!(boundary_ms, 66_600_000);

    let dir = TempDir::new("day-boundary");
    dir.write("a.csv", &flat_session_csv(0));
    dir.write("b.csv", &flat_session_csv(boundary_ms - 1));
    assert_eq!(
        train_err(&dir, 1),
        "history file 2: each file must be one strictly later IST day"
    );

    dir.write("b.csv", &flat_session_csv(boundary_ms));
    let committee = train_ok(&dir, 1);
    let (err, lines) = eval_err(&committee, &flat_session_csv(DAY_MS));
    assert_eq!(err, "each file must be one strictly later IST day");
    assert_eq!(lines, vec![RUN_SAMPLES_0.to_string()]);
    let ok_lines = eval_ok(&committee, &flat_session_csv(2 * DAY_MS));
    assert_eq!(ok_lines.last().unwrap().as_str(), END_COMPLETE);

    // now and source must share the same IST day (agents.rs:315-316).
    let mismatch = TempDir::new("day-source-mismatch");
    mismatch.write(
        "a.csv",
        &format!(
            "{HEADER_LINE}\n{boundary_ms},{},9999,10000,300,100\n",
            boundary_ms - 1
        ),
    );
    assert_eq!(
        train_err(&mismatch, 1),
        "history file 1: each file must be one strictly later IST day"
    );

    // Out-of-order days inside a single file fail session_day (agents.rs:318-319).
    let mixed = TempDir::new("day-mixed-file");
    mixed.write(
        "a.csv",
        &format!("{HEADER_LINE}\n{DAY_MS},{DAY_MS},9999,10000,300,100\n0,0,9999,10000,300,100\n"),
    );
    assert_eq!(
        train_err(&mixed, 1),
        "history file 1: each file must be one strictly later IST day"
    );
}

#[test]
fn malformed_headers_rows_and_fields_are_rejected_with_exact_messages() {
    let dir = TempDir::new("malformed-train");

    // Empty file, header-only file, and header without trailing newline are "empty session".
    assert_train_case(&dir, "", "history file 1: empty session");
    assert_train_case(
        &dir,
        &format!("{HEADER_LINE}\n"),
        "history file 1: empty session",
    );
    assert_train_case(&dir, HEADER_LINE, "history file 1: empty session");

    // Header handling: row 1 must equal HEADER after trim_end (agents.rs:306-312).
    assert_train_case(&dir, "\n", "history file 1: invalid header");
    assert_train_case(
        &dir,
        "0,0,9999,10000,300,100\n",
        "history file 1: invalid header",
    );
    assert_train_case(
        &dir,
        &format!(" {HEADER_LINE}\n0,0,9999,10000,300,100\n"),
        "history file 1: invalid header",
    );
    assert_train_case(
        &dir,
        "NOW_MS,source_ms,bid_p,ask_p,bid_qty,ask_qty\n0,0,9999,10000,300,100\n",
        "history file 1: invalid header",
    );

    // Data rows: parse errors are wrapped as `row {row}: ...` with the header counted as row 1.
    let bad_int = "history file 1: row 2: bad integer";
    let bad_book = "history file 1: row 2: invalid book or future timestamp";
    assert_train_case(&dir, &format!("{HEADER_LINE}\n\n"), bad_int);
    assert_train_case(&dir, &format!("{HEADER_LINE}\n{HEADER_LINE}\n"), bad_int);
    assert_train_case(
        &dir,
        &format!("{HEADER_LINE}\nabc,0,9999,10000,300,100\n"),
        bad_int,
    );
    assert_train_case(
        &dir,
        &format!("{HEADER_LINE}\n0,0,9999.0,10000,300,100\n"),
        bad_int,
    );
    assert_train_case(
        &dir,
        &format!("{HEADER_LINE}\n0,0,9999,10000,300\n"),
        bad_int,
    );
    assert_train_case(
        &dir,
        &format!("{HEADER_LINE}\n0,0,9999,10000,300,100,1\n"),
        bad_book,
    );
    assert_train_case(
        &dir,
        &format!("{HEADER_LINE}\n0,0,10000,9999,300,100\n"),
        bad_book,
    );
    assert_train_case(
        &dir,
        &format!("{HEADER_LINE}\n10,11,9999,10000,300,100\n"),
        bad_book,
    );
    assert_train_case(
        &dir,
        &format!("{HEADER_LINE}\n-1,-1,9999,10000,300,100\n"),
        bad_book,
    );
    assert_train_case(
        &dir,
        &format!("{HEADER_LINE}\n0,0,9999,10000,0,100\n"),
        bad_book,
    );
    assert_train_case(
        &dir,
        &format!("{HEADER_LINE}\n0,0,9999,100000001,300,100\n"),
        bad_book,
    );
    assert_train_case(
        &dir,
        &format!("{HEADER_LINE}\n4000000000001,0,9999,10000,300,100\n"),
        bad_book,
    );
}

#[test]
fn line_length_boundary_and_trailing_whitespace_are_exact() {
    let dir = TempDir::new("line-length");
    let row = "0,0,9999,10000,300,100";
    assert_eq!(row.len(), 22);

    // 256 bytes including the newline is accepted (agents.rs:301-303).
    let mut line = row.to_string();
    line.push_str(&" ".repeat(255 - row.len()));
    dir.write("a.csv", &format!("{HEADER_LINE}\n{line}\n"));
    let _ = train_ok(&dir, 1);

    // One more byte trips `line too long` before row numbering.
    line.push(' ');
    dir.write("a.csv", &format!("{HEADER_LINE}\n{line}\n"));
    assert_eq!(train_err(&dir, 1), "history file 1: line too long");

    // trim_end (agents.rs:306) tolerates trailing whitespace and CRLF on header and rows.
    dir.write("a.csv", &format!("{HEADER_LINE}   \r\n{row}  \r\n"));
    let _ = train_ok(&dir, 1);
}

#[test]
fn invalid_utf8_is_rejected_on_train_and_evaluate() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(HEADER_LINE.as_bytes());
    bytes.push(b'\n');
    bytes.extend_from_slice(&[0xff, 0xfe, b'\n']);

    let dir = TempDir::new("bad-utf8-train");
    dir.write_bytes("a.csv", &bytes);
    assert_eq!(train_err(&dir, 1), "history file 1: invalid UTF8");

    let eval_dir = TempDir::new("bad-utf8-eval");
    let committee = train_ok(&eval_dir, 1);
    let (result, lines) = eval_bytes(&committee, &bytes);
    assert_eq!(result.unwrap_err(), "invalid UTF8");
    assert_eq!(lines, vec![RUN_SAMPLES_0.to_string()]);
}

#[test]
fn unresolved_training_sessions_fail_whole_train_without_partial_state() {
    let rows = fixture_rows();

    // q1..q3 ends with a pending buy; q1..q4 ends holding a position.
    for prefix in [&rows[..3], &rows[..4]] {
        let dir = TempDir::new("unresolved-short");
        dir.write("a.csv", &format!("{HEADER_LINE}\n{}\n", prefix.join("\n")));
        assert_eq!(
            train_err(&dir, 1),
            "history file 1: unresolved training session"
        );
    }

    // q1..q11 already staged a closed +1080 outcome at q7, then holds a position at q11.
    // learn() only commits `baseline.outcomes` after complete() (agents.rs:359-371), so this
    // file must fail as a whole and `train` returns no Committee at all.
    let staged = TempDir::new("unresolved-staged");
    staged.write(
        "a.csv",
        &format!("{HEADER_LINE}\n{}\n", rows[..11].join("\n")),
    );
    assert_eq!(
        train_err(&staged, 1),
        "history file 1: unresolved training session"
    );

    // File index is 1-based and a failure in file 2 leaves nothing usable from file 1.
    let dir = TempDir::new("unresolved-second");
    dir.write("a_ok.csv", &winning_day_csv(0));
    dir.write("b_bad.csv", &rows_csv(&rows[..11], DAY_MS));
    assert_eq!(
        train_err(&dir, 1),
        "history file 2: unresolved training session"
    );
    dir.remove("b_bad.csv");
    let committee = train_ok(&dir, 1);
    let lines = eval_ok(&committee, &shifted_fixture_csv(1));
    assert_eq!(
        lines[0].as_str(),
        r#"{"type":"run","mode":"SIMULATION_ONLY","samples":1,"tick_p":1,"shares":100}"#
    );
}

#[test]
fn tick_is_propagated_and_off_tick_input_is_rejected() {
    let dir = TempDir::new("tick-off");
    let committee = train_ok(&dir, 5);
    let (err, lines) = eval_err(&committee, &fixture_csv());
    assert_eq!(err, "row 2: off tick");
    assert_eq!(
        lines,
        vec![
            r#"{"type":"run","mode":"SIMULATION_ONLY","samples":0,"tick_p":5,"shares":100}"#
                .to_string()
        ]
    );

    // Upper tick bound from lib.rs:150-153 (1..=10000) is accepted and propagated.
    let dir_max = TempDir::new("tick-max");
    let committee = train_ok(&dir_max, 10_000);
    let session = format!("{HEADER_LINE}\n0,0,10000,20000,300,100\n");
    let lines = eval_ok(&committee, &session);
    assert_eq!(
        lines[0].as_str(),
        r#"{"type":"run","mode":"SIMULATION_ONLY","samples":0,"tick_p":10000,"shares":100}"#
    );
    assert_eq!(lines.last().unwrap().as_str(), END_COMPLETE);
}

#[test]
fn empty_inputs_and_flat_sessions_never_fabricate_win_rates() {
    let dir = TempDir::new("flat-rates");
    let committee = train_ok(&dir, 1);
    let flat_line = r#"{"type":"summary","policy":"baseline","flat":true,"locked":false,"candidates":0,"approved":0,"closed":0,"wins":0,"losses":0,"win_rate_bp":null,"net_p":0,"return_pct":0.000000,"closed_drawdown_p":0,"loss_pause":false}"#;
    let agents_line = flat_line.replace(r#""policy":"baseline""#, r#""policy":"agents""#);
    let lines = eval_ok(&committee, &flat_session_csv(0));
    assert_eq!(
        lines,
        vec![
            RUN_SAMPLES_0.to_string(),
            flat_line.to_string(),
            agents_line,
            END_COMPLETE.to_string(),
        ]
    );
    assert!(!lines.concat().contains("PAPER_ACCEPT"));

    // Empty input and header-only input emit only the run record (agents.rs:380-389).
    let header_only = format!("{HEADER_LINE}\n");
    for input in ["", HEADER_LINE, header_only.as_str()] {
        let (err, lines) = eval_err(&committee, input);
        assert_eq!(err, "empty session");
        assert_eq!(lines, vec![RUN_SAMPLES_0.to_string()]);
    }

    let (err, lines) = eval_err(&committee, "garbage\n");
    assert_eq!(err, "invalid header");
    assert_eq!(lines, vec![RUN_SAMPLES_0.to_string()]);
}

#[test]
fn training_fixture_once_locks_out_same_day_and_duplicate_days() {
    let dir = TempDir::new("fixture-trained-once");
    dir.write("rounds.csv", &fixture_csv());
    let committee = train_ok(&dir, 1);

    // Public API sharp edge: every successfully trained file has IST day >= 0 because
    // Quote validation rejects negative now_ms (lib.rs:77-86), so `latest` is always >= 0
    // and the day-0 fixture can never be evaluated by a committee trained from a real file.
    // Internal tests fabricate `latest: Some(-1)` (agents/tests.rs:28); only an untrained
    // committee (latest None) can evaluate day 0 directly.
    let (err, lines) = eval_err(&committee, &fixture_csv());
    assert_eq!(err, "each file must be one strictly later IST day");
    assert_eq!(
        lines,
        vec![
            r#"{"type":"run","mode":"SIMULATION_ONLY","samples":2,"tick_p":1,"shares":100}"#
                .to_string()
        ]
    );

    // Shifting the fixture by exactly one IST day preserves every timestamp difference;
    // day 1 > latest (0), so evaluation is reachable through the public API.
    let lines = eval_ok(&committee, &shifted_fixture_csv(1));
    assert_eq!(
        lines[0].as_str(),
        r#"{"type":"run","mode":"SIMULATION_ONLY","samples":2,"tick_p":1,"shares":100}"#
    );
    // The two fixture training samples are both day 0 with net +1080 and -3613
    // (agents/tests.rs:99-108): one win, summed stressed -2933, worst stressed -3813.
    let decision = line_starting(&lines, r#"{"type":"decision""#);
    assert!(decision.contains(r#""now_ms":86400200"#));
    let expected_vote =
        r#"{"n":2,"wins":1,"score_bp":null,"stress_sum_p":-2933,"extra_loss_p":-3813}"#;
    assert!(decision.contains(&format!(
        r#""momentum":{expected_vote},"depth":{expected_vote},"cost":{expected_vote},"reason":"INSUFFICIENT_HISTORY""#
    )));
    let baseline = line_starting(&lines, r#"{"type":"summary","policy":"baseline""#);
    assert!(baseline.contains(r#""net_p":-2533"#));
    assert_eq!(lines.last().unwrap().as_str(), END_COMPLETE);

    // Public equivalent of re-learning the same day: a second same-day file is rejected
    // (internal tests re-call learn on the same trace; agents/tests.rs:99-108).
    let duplicate = TempDir::new("fixture-duplicate-day");
    duplicate.write("a.csv", &fixture_csv());
    duplicate.write("b.csv", &fixture_csv());
    assert_eq!(
        train_err(&duplicate, 1),
        "history file 2: each file must be one strictly later IST day"
    );

    // Re-training the same folder is stateless and deterministic.
    let again = train_ok(&dir, 1);
    assert_eq!(eval_ok(&again, &shifted_fixture_csv(1)), lines);
}

#[test]
fn fixture_prefix_through_first_target_is_a_complete_winning_session() {
    let rows = fixture_rows();
    let dir = TempDir::new("fixture-prefix");
    let committee = train_ok(&dir, 1);
    let prefix = format!("{HEADER_LINE}\n{}\n", rows[..7].join("\n"));
    let lines = eval_ok(&committee, &prefix);
    let baseline = line_starting(&lines, r#"{"type":"summary","policy":"baseline""#);
    assert!(baseline.contains(
        r#""closed":1,"wins":1,"losses":0,"win_rate_bp":10000,"net_p":1080,"return_pct":0.021600,"closed_drawdown_p":0"#
    ));
    assert_eq!(lines.last().unwrap().as_str(), END_COMPLETE);
}

#[test]
fn history_threshold_is_40_and_trained_evaluation_matches_fixture_oracle() {
    // Vote requires exactly K=40 nearest samples (agents.rs:9, 74-80, 103-132). Each winning
    // day contributes one day-0-capped sample with identical features() (agents.rs:28-39).
    let sparse = TempDir::new("sparse-39");
    write_winning_days(&sparse, 39);
    let committee = train_ok(&sparse, 1);
    let lines = eval_ok(&committee, &shifted_fixture_csv(39));
    assert_eq!(
        lines[0].as_str(),
        r#"{"type":"run","mode":"SIMULATION_ONLY","samples":39,"tick_p":1,"shares":100}"#
    );
    assert_eq!(lines.len(), 7); // run + 3 decisions + 2 summaries + end
    let first_decision = line_starting(&lines, r#"{"type":"decision""#);
    let vote39 = r#"{"n":39,"wins":39,"score_bp":null,"stress_sum_p":34320,"extra_loss_p":0}"#;
    let expected_tail = format!(
        r#""momentum":{vote39},"depth":{vote39},"cost":{vote39},"reason":"INSUFFICIENT_HISTORY""#
    );
    assert!(first_decision.contains(&expected_tail));
    assert!(!lines.concat().contains("PAPER_ACCEPT"));
    assert!(!lines
        .iter()
        .any(|line| line.starts_with(r#"{"type":"event""#)));
    let baseline = line_starting(&lines, r#"{"type":"summary","policy":"baseline""#);
    let agents = line_starting(&lines, r#"{"type":"summary","policy":"agents""#);
    assert!(baseline.contains(r#""net_p":-2533"#));
    assert!(agents.contains(r#""approved":0"#));
    assert!(agents.contains(r#""win_rate_bp":null"#));
    assert_eq!(lines[6].as_str(), END_COMPLETE);

    // 40 winning days pass momentum/depth/cost and accept both fixture entries. Shifted by
    // 40 IST days the fixture keeps every difference intact, so it reproduces the exact
    // fixture oracle: +1080 then -3613, net -2533.
    let full = TempDir::new("full-40");
    write_winning_days(&full, 40);
    let committee = train_ok(&full, 1);
    let lines = eval_ok(&committee, &shifted_fixture_csv(40));
    let vote40 = r#"{"n":40,"wins":40,"score_bp":9761,"stress_sum_p":35200,"extra_loss_p":0}"#;
    let expected = vec![
        r#"{"type":"run","mode":"SIMULATION_ONLY","samples":40,"tick_p":1,"shares":100}"#
            .to_string(),
        decision_line(3_456_000_200, 10_000, 2, 200, 50, 1, vote40, "PAPER_ACCEPT"),
        event_line(3_456_000_200, "BUY_INTENT cap_p=10001"),
        event_line(3_456_000_300, "BUY qty=100 price_p=10000"),
        event_line(3_456_000_500, "EXIT_INTENT Target"),
        event_line(
            3_456_000_600,
            "SELL Target price_p=10038 gross_p=3800 fees_p=2720 net_p=1080",
        ),
        decision_line(3_456_004_200, 10_000, 2, 200, 50, 1, vote40, "PAPER_ACCEPT"),
        event_line(3_456_004_200, "BUY_INTENT cap_p=10001"),
        event_line(3_456_004_300, "BUY qty=100 price_p=10000"),
        event_line(3_456_004_400, "EXIT_INTENT Stop"),
        event_line(
            3_456_004_500,
            "SELL Stop price_p=9991 gross_p=-900 fees_p=2713 net_p=-3613",
        ),
        BASELINE_FIXTURE.to_string(),
        AGENTS_FIXTURE_FULL.to_string(),
        END_COMPLETE.to_string(),
    ];
    assert_eq!(lines, expected);
    let baseline = line_starting(&lines, r#"{"type":"summary","policy":"baseline""#);
    let agents = line_starting(&lines, r#"{"type":"summary","policy":"agents""#);
    let paired_agents = baseline.replace(r#""policy":"baseline""#, r#""policy":"agents""#);
    assert_eq!(agents, paired_agents.as_str());
}

#[test]
fn evaluation_is_byte_identical_across_repeats_and_independent_training_dirs() {
    let first = TempDir::new("determinism-a");
    write_winning_days(&first, 40);
    let committee_a = train_ok(&first, 1);
    let input = shifted_fixture_csv(40);
    let run_one = eval_ok(&committee_a, &input);
    let run_two = eval_ok(&committee_a, &input);
    assert_eq!(run_one, run_two);

    // Write files in reverse order to prove lexical filename sorting (agents.rs:346), not
    // directory enumeration order, drives training state.
    let second = TempDir::new("determinism-b");
    for day in (0..40).rev() {
        second.write(&format!("day-{day:03}.csv"), &winning_day_csv(day));
    }
    let committee_b = train_ok(&second, 1);
    let run_three = eval_ok(&committee_b, &input);
    assert_eq!(run_one, run_three);
    let agents = line_starting(&run_one, r#"{"type":"summary","policy":"agents""#);
    assert!(agents.contains(r#""net_p":-2533"#));
}

#[test]
fn unresolved_partial_pair_emits_summaries_then_error_without_end() {
    let dir = TempDir::new("unresolved-eval");
    let committee = train_ok(&dir, 1);
    let rows = fixture_rows();
    let partial = format!("{HEADER_LINE}\n{}\n", rows[..4].join("\n"));
    let (err, lines) = eval_err(&committee, &partial);
    assert_eq!(err, "UNRESOLVED: no paired performance comparison");

    let baseline = r#"{"type":"summary","policy":"baseline","flat":false,"locked":false,"candidates":1,"approved":1,"closed":0,"wins":0,"losses":0,"win_rate_bp":null,"net_p":0,"return_pct":null,"closed_drawdown_p":0,"loss_pause":false}"#;
    let agents = r#"{"type":"summary","policy":"agents","flat":true,"locked":false,"candidates":1,"approved":0,"closed":0,"wins":0,"losses":0,"win_rate_bp":null,"net_p":0,"return_pct":0.000000,"closed_drawdown_p":0,"loss_pause":false}"#;
    assert_eq!(
        lines,
        vec![
            RUN_SAMPLES_0.to_string(),
            decision_line(
                200,
                10_000,
                2,
                200,
                50,
                1,
                ZERO_VOTE,
                "INSUFFICIENT_HISTORY"
            ),
            baseline.to_string(),
            agents.to_string(),
        ]
    );
    assert!(!lines.iter().any(|line| line.contains(r#""type":"end""#)));
}

#[test]
fn evaluate_input_failures_emit_only_preceding_records_and_never_end() {
    let dir = TempDir::new("eval-failures");
    let committee = train_ok(&dir, 1);
    let rows = fixture_rows();

    // Malformed row 5 arrives after the row-4 decision was already emitted.
    let bad = format!(
        "{HEADER_LINE}\n{}\n200,200,9999,10000,300\n",
        rows[..3].join("\n")
    );
    let (err, lines) = eval_err(&committee, &bad);
    assert_eq!(err, "row 5: bad integer");
    assert_eq!(
        lines,
        vec![
            RUN_SAMPLES_0.to_string(),
            decision_line(
                200,
                10_000,
                2,
                200,
                50,
                1,
                ZERO_VOTE,
                "INSUFFICIENT_HISTORY"
            ),
        ]
    );

    // A later IST day appended to a complete day-0 fixture fails read_session at row 15,
    // after the three decisions but before either summary or end (agents.rs:386-395).
    let canonical = rows_csv(&rows, 0);
    let outside = format!(
        "{}\n86400000,86400000,9999,10000,300,100\n",
        canonical.trim_end()
    );
    let (err, lines) = eval_err(&committee, &outside);
    assert_eq!(err, "each file must be one strictly later IST day");
    assert_eq!(lines.len(), 4);
    assert!(!lines
        .iter()
        .any(|line| line.contains(r#""type":"summary""#)));
    assert!(!lines.iter().any(|line| line.contains(r#""type":"end""#)));

    // Clock regression within the same IST day surfaces from visit as a row-prefixed error.
    let regress = format!("{}\n0,0,9999,10000,300,100\n", canonical.trim_end());
    let (err, lines) = eval_err(&committee, &regress);
    assert_eq!(err, "row 15: clock regression");
    assert_eq!(lines.len(), 4);
    assert!(!lines
        .iter()
        .any(|line| line.contains(r#""type":"summary""#)));
}

#[test]
fn generated_flat_sessions_train_and_evaluate_next_day() {
    let dir = TempDir::new("flat-days");
    dir.write("day-0.csv", &flat_session_csv(0));
    dir.write("day-1.csv", &flat_session_csv(DAY_MS));
    let committee = train_ok(&dir, 1);

    let (err, _) = eval_err(&committee, &flat_session_csv(DAY_MS));
    assert_eq!(err, "each file must be one strictly later IST day");

    let lines = eval_ok(&committee, &flat_session_csv(2 * DAY_MS));
    assert_eq!(lines[0].as_str(), RUN_SAMPLES_0);
    let baseline = line_starting(&lines, r#"{"type":"summary","policy":"baseline""#);
    assert!(baseline.contains(r#""win_rate_bp":null"#));
    assert!(baseline.contains(r#""return_pct":0.000000"#));
    let agents = line_starting(&lines, r#"{"type":"summary","policy":"agents""#);
    assert!(agents.contains(r#""win_rate_bp":null"#));
    assert_eq!(lines.last().unwrap().as_str(), END_COMPLETE);
}

#[test]
fn crlf_missing_final_newline_and_trailing_spaces_are_equivalent_to_lf() {
    let dir = TempDir::new("line-endings");
    let committee = train_ok(&dir, 1);
    let rows = fixture_rows();
    let lf = format!("{HEADER_LINE}\n{}\n", rows.join("\n"));
    let crlf = format!("{HEADER_LINE}\r\n{}\r\n", rows.join("\r\n"));
    let no_final_newline = format!("{HEADER_LINE}\n{}", rows.join("\n"));
    let trailing_header_space = format!("{HEADER_LINE} \n{}\n", rows.join("\n"));

    let expected = eval_ok(&committee, &lf);
    assert_eq!(eval_ok(&committee, &crlf), expected);
    assert_eq!(eval_ok(&committee, &no_final_newline), expected);
    assert_eq!(eval_ok(&committee, &trailing_header_space), expected);
    assert_eq!(expected, eval_ok(&committee, &fixture_csv()));
    let baseline = line_starting(&expected, r#"{"type":"summary","policy":"baseline""#);
    assert!(baseline.contains(r#""net_p":-2533"#));
}
