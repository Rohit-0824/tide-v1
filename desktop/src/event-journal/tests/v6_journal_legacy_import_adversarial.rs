#![forbid(unsafe_code)]

//! QH-10B: adversarial integration tests for previously-untested `event-journal`
//! production paths: `import_legacy_jsonl`, `save_account_snapshot`,
//! `record_idempotency` / `load_idempotency`, and `ledger_delta`.
//!
//! Every expected value is derived from the production contract read in
//! `desktop/src/event-journal/src/lib.rs` and re-computed here with independent
//! integer (paise) oracles. Where the production code has a sharp edge (notably
//! the non-transactional prefix writes in `import_legacy_jsonl`) the test
//! asserts the current verified behavior and documents the edge in comments.

use core_types::fees::FeePolicyVersion;
use core_types::Money;
use event_journal::{
    ledger_delta, AccountRecord, AccountSnapshot, EventJournal, FillRecord, IdempotencyRecord,
    JournalEntry, JournalError, LedgerEntry, LotRecord, OrderRecord, OrderStateUpdate,
    PersistentEventIdentity, SessionRecord, CLASSIFICATION_SIMULATION_ONLY,
};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn unique_dir(label: &str) -> (PathBuf, PathBuf) {
    let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tide_qh10b_{label}_{}_{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    let base = dir.join("journal");
    (dir, base)
}

fn write_lines(path: &Path, lines: &[String]) {
    let mut content = String::new();
    for line in lines {
        content.push_str(line);
        content.push('\n');
    }
    std::fs::write(path, content).expect("write legacy jsonl");
}

fn append_line(path: &Path, line: &str) {
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("open legacy jsonl for append");
    writeln!(file, "{}", line).expect("append legacy jsonl line");
}

fn paper_account(id: u64, starting_capital: i64) -> AccountRecord {
    AccountRecord {
        id,
        name: format!("paper-legacy-{id}"),
        starting_capital,
        cash_balance: starting_capital,
        realized_pnl: 0,
        cumulative_fees: 0,
        reserved_funds: 0,
    }
}

fn legacy_order(id: u64, session_id: u64, symbol: &str, qty: i64, price: i64) -> OrderRecord {
    OrderRecord {
        id,
        session_id,
        symbol: symbol.to_owned(),
        qty,
        price,
        status: "Accepted".to_owned(),
        side: Some("Buy".to_owned()),
        idempotency_key: Some(format!("legacy-order-{id}")),
        filled_qty: 0,
        reserved_amount: price * qty,
        created_at_ns: 1_000,
        updated_at_ns: 1_000,
        reduce_only: Some(false),
        fee_policy: FeePolicyVersion::LegacyShare20V1,
        bound_fee_model: None,
    }
}

fn fill_ids(journal: &EventJournal) -> Vec<u64> {
    journal
        .load_fills()
        .expect("load fills")
        .iter()
        .map(|fill| fill.id.0)
        .collect()
}

fn constraint_message(err: &JournalError) -> Option<&str> {
    match err {
        JournalError::Constraint(message) => Some(message.as_str()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 1. Happy path against an independent oracle.
// ---------------------------------------------------------------------------
#[test]
fn import_legacy_jsonl_happy_path_matches_independent_oracle() {
    let (dir, base) = unique_dir("happy");
    let legacy_path = dir.join("legacy.jsonl");

    // Independent integer-paise oracle for the one native fill written before
    // the legacy import runs. No production arithmetic is reused.
    let starting_capital: i64 = 5_000_000;
    let native_qty: i64 = 6;
    let native_price: i64 = 10_000;
    let native_fee: i64 = 120;
    let order_a_qty: i64 = 10;
    let gross = native_price * native_qty;
    let debit = gross + native_fee;
    let cash_after = starting_capital - debit;
    let unit_cost = debit / native_qty;
    let reserved_remaining = native_price * (order_a_qty - native_qty);
    assert_eq!(debit % native_qty, 0, "oracle expects exact per-share cost");
    assert_eq!(gross, 60_000);
    assert_eq!(debit, 60_120);
    assert_eq!(cash_after, 4_939_880);
    assert_eq!(unit_cost, 10_020);
    assert_eq!(reserved_remaining, 40_000);

    let mut journal = EventJournal::open(&base).expect("open journal");
    journal
        .record_account(&paper_account(7, starting_capital))
        .expect("record account");
    journal
        .record_session(SessionRecord {
            id: 21,
            name: "session-legacy".to_owned(),
            account_id: Some(7),
        })
        .expect("record session");
    journal
        .record_order(legacy_order(101, 21, "RELIANCE", order_a_qty, native_price))
        .expect("record order 101");
    journal
        .record_order(legacy_order(102, 21, "INFY", 5, 20_000))
        .expect("record order 102");

    let native_fill = FillRecord {
        id: PersistentEventIdentity(800),
        order_id: 101,
        qty: native_qty,
        price: native_price,
        classification: CLASSIFICATION_SIMULATION_ONLY.to_owned(),
        side: Some("Buy".to_owned()),
        fee_amount: Some(native_fee),
        cumulative_qty: Some(native_qty),
        fee_components: None,
    };
    let native_ledger = LedgerEntry {
        id: 8001,
        fill_id: 800,
        amount: -debit,
        classification: CLASSIFICATION_SIMULATION_ONLY.to_owned(),
        fee_amount: Some(native_fee),
        cash_delta: Some(-debit),
        realized_pnl_delta: Some(0),
        entry_kind: "fill".to_owned(),
    };
    let order_a_update = OrderStateUpdate {
        order_id: 101,
        status: "PartiallyFilled".to_owned(),
        filled_qty: native_qty,
        reserved_amount: reserved_remaining,
        updated_at_ns: 2_000,
    };
    let snapshot = AccountSnapshot {
        account_id: 7,
        cash_balance: cash_after,
        realized_pnl: 0,
        cumulative_fees: native_fee,
        reserved_funds: reserved_remaining,
    };
    let lots = vec![LotRecord {
        fill_id: 800,
        session_id: 21,
        account_id: 7,
        symbol: "RELIANCE".to_owned(),
        qty_remaining: native_qty,
        unit_cost,
        extra_cost_qty: 0,
        sequence: 1,
    }];
    journal
        .record_fill_and_ledger_and_update_order(
            &native_fill,
            &native_ledger,
            &order_a_update,
            &snapshot,
            "RELIANCE",
            &lots,
            None,
        )
        .expect("record native fill bundle");

    // Legacy JSONL: production `JournalEntry::Fill` serialization (line for
    // fill 9002) mixed with hand-written lines. Non-Fill kinds, blank lines,
    // an in-file duplicate (conflicting payload), and an orphan fill whose
    // order does not exist must all be ignored without changing the count.
    let serialized_fill = serde_json::to_string(&JournalEntry::Fill(FillRecord {
        id: PersistentEventIdentity(9002),
        order_id: 102,
        qty: 5,
        price: 20_000,
        classification: CLASSIFICATION_SIMULATION_ONLY.to_owned(),
        side: Some("Buy".to_owned()),
        fee_amount: Some(100),
        cumulative_qty: Some(5),
        fee_components: None,
    }))
    .expect("serialize production JournalEntry::Fill");

    write_lines(
        &legacy_path,
        &[
            r#"{"kind":"Session","id":77,"name":"legacy-ignored-session"}"#.to_owned(),
            r#"{"kind":"Order","id":555,"session_id":21,"symbol":"TCS","qty":1,"price":100}"#
                .to_owned(),
            r#"{"kind":"Ledger","id":9001,"fill_id":9001,"amount":-1}"#.to_owned(),
            String::new(),
            "   ".to_owned(),
            r#"{"kind":"Fill","id":9001,"order_id":101,"qty":4,"price":10000,"side":"Buy","fee_amount":80,"cumulative_qty":10}"#
                .to_owned(),
            serialized_fill,
            // Duplicate id 9001 with conflicting qty: first occurrence wins.
            r#"{"kind":"Fill","id":9001,"order_id":101,"qty":9,"price":10000}"#.to_owned(),
            // Orphan fill: its order 999 was never recorded.
            r#"{"kind":"Fill","id":9003,"order_id":999,"qty":5,"price":20000}"#.to_owned(),
        ],
    );

    let imported = journal
        .import_legacy_jsonl(&legacy_path)
        .expect("legacy import succeeds");
    assert_eq!(imported, 2, "only fills 9001 and 9002 are imported");

    // --- Oracle checks on loaded state (no reopen yet). ---
    let account = journal.load_account().unwrap().expect("account loaded");
    assert_eq!(account.id, 7);
    assert_eq!(account.name, "paper-legacy-7");
    assert_eq!(account.starting_capital, starting_capital);
    assert_eq!(account.cash_balance, cash_after);
    assert_eq!(account.realized_pnl, 0);
    assert_eq!(account.cumulative_fees, native_fee);
    assert_eq!(account.reserved_funds, reserved_remaining);

    let sessions = journal.load_sessions().unwrap();
    assert_eq!(
        sessions.len(),
        1,
        "legacy Session line must not be imported"
    );
    assert_eq!(sessions[0].id, 21);
    assert_eq!(sessions[0].name, "session-legacy");
    assert_eq!(sessions[0].account_id, Some(7));

    let orders = journal.load_orders().unwrap();
    assert_eq!(orders.len(), 2, "legacy Order line must not be imported");
    assert_eq!(orders[0].id, 101);
    assert_eq!(orders[0].status, "PartiallyFilled");
    assert_eq!(orders[0].filled_qty, native_qty);
    assert_eq!(orders[0].reserved_amount, reserved_remaining);
    assert_eq!(orders[0].created_at_ns, 1_000);
    assert_eq!(orders[0].updated_at_ns, 2_000);
    assert_eq!(orders[0].reduce_only, Some(false));
    assert_eq!(orders[0].fee_policy, FeePolicyVersion::LegacyShare20V1);
    assert!(orders[0].bound_fee_model.is_none());
    assert_eq!(orders[1].id, 102);
    assert_eq!(orders[1].symbol, "INFY");
    assert_eq!(orders[1].status, "Accepted");
    assert_eq!(orders[1].filled_qty, 0);
    assert_eq!(orders[1].reserved_amount, 100_000);
    assert_eq!(orders[1].created_at_ns, 1_000);
    assert_eq!(orders[1].updated_at_ns, 1_000);
    assert_eq!(orders[1].reduce_only, Some(false));

    // Imported fills carry only id/order_id/qty/price; side/fee/cumulative from
    // the legacy line are dropped, and the classification is forced to
    // SIMULATION_ONLY by the INSERT (sharp edge documented in QH-10B report).
    let fills = journal.load_fills().unwrap();
    let actual_fills: Vec<(u64, u64, i64, i64, Option<String>, Option<i64>, Option<i64>)> = fills
        .iter()
        .map(|f| {
            (
                f.id.0,
                f.order_id,
                f.qty,
                f.price,
                f.side.clone(),
                f.fee_amount,
                f.cumulative_qty,
            )
        })
        .collect();
    let expected_fills = vec![
        (
            800u64,
            101u64,
            6i64,
            10_000i64,
            Some("Buy".to_owned()),
            Some(native_fee),
            Some(native_qty),
        ),
        (9001, 101, 4, 10_000, None, None, None),
        (9002, 102, 5, 20_000, None, None, None),
    ];
    assert_eq!(actual_fills, expected_fills);
    assert!(fills
        .iter()
        .all(|f| f.classification == CLASSIFICATION_SIMULATION_ONLY));
    assert!(fills.iter().all(|f| f.fee_components.is_none()));

    // Import fabricates no ledger rows: only the native fill's ledger exists.
    let ledger = journal.load_ledger().unwrap();
    assert_eq!(ledger.len(), 1, "legacy import must not create ledger rows");
    assert_eq!(ledger[0].id, 8001);
    assert_eq!(ledger[0].fill_id, 800);
    assert_eq!(ledger[0].amount, -debit);
    assert_eq!(ledger[0].fee_amount, Some(native_fee));
    assert_eq!(ledger[0].cash_delta, Some(-debit));
    assert_eq!(ledger[0].realized_pnl_delta, Some(0));
    assert_eq!(ledger[0].entry_kind, "fill");
    assert_eq!(ledger[0].classification, CLASSIFICATION_SIMULATION_ONLY);

    // Import fabricates no lots: only the native lot exists.
    let loaded_lots = journal.load_lots().unwrap();
    assert_eq!(
        loaded_lots.len(),
        1,
        "legacy import must not touch position_lots"
    );
    assert_eq!(loaded_lots[0].fill_id, 800);
    assert_eq!(loaded_lots[0].session_id, 21);
    assert_eq!(loaded_lots[0].account_id, 7);
    assert_eq!(loaded_lots[0].symbol, "RELIANCE");
    assert_eq!(loaded_lots[0].qty_remaining, native_qty);
    assert_eq!(loaded_lots[0].unit_cost, unit_cost);
    assert_eq!(loaded_lots[0].extra_cost_qty, 0);
    assert_eq!(loaded_lots[0].sequence, 1);
    drop(journal);

    // --- Reopen: every oracle value survives restart. ---
    let reopened = EventJournal::open(&base).expect("reopen journal");
    let account = reopened.load_account().unwrap().expect("account reloaded");
    assert_eq!(account.cash_balance, cash_after);
    assert_eq!(account.cumulative_fees, native_fee);
    assert_eq!(account.reserved_funds, reserved_remaining);
    assert_eq!(fill_ids(&reopened), vec![800, 9001, 9002]);
    assert_eq!(reopened.load_ledger().unwrap().len(), 1);
    assert_eq!(reopened.load_lots().unwrap().len(), 1);
    assert_eq!(reopened.load_orders().unwrap().len(), 2);
    assert_eq!(reopened.load_sessions().unwrap().len(), 1);
    drop(reopened);

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 2. Idempotency / restart behavior of the importer.
// ---------------------------------------------------------------------------
#[test]
fn import_legacy_jsonl_is_idempotent_across_calls_and_restart() {
    let (dir, base) = unique_dir("idem");
    let legacy_path = dir.join("legacy.jsonl");
    let starting_capital: i64 = 5_000_000;

    let mut journal = EventJournal::open(&base).expect("open journal");
    journal
        .record_account(&paper_account(1, starting_capital))
        .unwrap();
    journal
        .record_session(SessionRecord {
            id: 10,
            name: "session-idem".to_owned(),
            account_id: Some(1),
        })
        .unwrap();
    journal
        .record_order(legacy_order(201, 10, "RELIANCE", 20, 10_000))
        .unwrap();

    write_lines(
        &legacy_path,
        &[
            r#"{"kind":"Fill","id":9001,"order_id":201,"qty":4,"price":10000}"#.to_owned(),
            r#"{"kind":"Fill","id":9002,"order_id":201,"qty":3,"price":10000}"#.to_owned(),
            String::new(),
            "   ".to_owned(),
            r#"{"kind":"Fill","id":9003,"order_id":201,"qty":2,"price":10000}"#.to_owned(),
        ],
    );

    assert_eq!(journal.import_legacy_jsonl(&legacy_path).unwrap(), 3);
    // Re-importing the identical file on the same handle inserts nothing.
    assert_eq!(journal.import_legacy_jsonl(&legacy_path).unwrap(), 0);
    assert_eq!(fill_ids(&journal), vec![9001, 9002, 9003]);

    // Appending a conflicting duplicate id and one genuinely new fill:
    // the duplicate is skipped (first payload wins), the new id imports.
    append_line(
        &legacy_path,
        r#"{"kind":"Fill","id":9002,"order_id":201,"qty":99,"price":1}"#,
    );
    append_line(
        &legacy_path,
        r#"{"kind":"Fill","id":9004,"order_id":201,"qty":1,"price":10000}"#,
    );
    assert_eq!(journal.import_legacy_jsonl(&legacy_path).unwrap(), 1);
    assert_eq!(fill_ids(&journal), vec![9001, 9002, 9003, 9004]);

    let fills = journal.load_fills().unwrap();
    let fill_9002 = fills.iter().find(|f| f.id.0 == 9002).unwrap();
    assert_eq!(fill_9002.qty, 3, "first-seen payload for id 9002 wins");
    assert_eq!(fill_9002.price, 10_000);
    let fill_9004 = fills.iter().find(|f| f.id.0 == 9004).unwrap();
    assert_eq!(fill_9004.qty, 1);
    assert_eq!(fill_9004.price, 10_000);
    assert_eq!(fill_9004.order_id, 201);
    drop(journal);

    // Restart: identical state, and the importer stays idempotent.
    let mut reopened = EventJournal::open(&base).expect("reopen journal");
    assert_eq!(fill_ids(&reopened), vec![9001, 9002, 9003, 9004]);
    assert_eq!(reopened.import_legacy_jsonl(&legacy_path).unwrap(), 0);
    assert_eq!(fill_ids(&reopened), vec![9001, 9002, 9003, 9004]);

    // No financial side effects were fabricated by any import call.
    assert!(reopened.load_ledger().unwrap().is_empty());
    assert!(reopened.load_lots().unwrap().is_empty());
    let account = reopened.load_account().unwrap().expect("account");
    assert_eq!(account.starting_capital, starting_capital);
    assert_eq!(account.cash_balance, starting_capital);
    assert_eq!(account.realized_pnl, 0);
    assert_eq!(account.cumulative_fees, 0);
    assert_eq!(account.reserved_funds, 0);
    let orders = reopened.load_orders().unwrap();
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].filled_qty, 0);
    assert_eq!(orders[0].reserved_amount, 200_000);

    // Missing legacy file is a no-op, not an error.
    assert_eq!(
        reopened
            .import_legacy_jsonl(dir.join("does-not-exist.jsonl"))
            .unwrap(),
        0
    );
    assert_eq!(fill_ids(&reopened), vec![9001, 9002, 9003, 9004]);
    drop(reopened);

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 3. Malformed / truncated / hostile legacy input.
// ---------------------------------------------------------------------------
#[test]
fn import_legacy_jsonl_malformed_and_hostile_input_fails_closed() {
    let (dir, base) = unique_dir("hostile");

    let mut journal = EventJournal::open(&base).expect("open journal");
    journal
        .record_account(&paper_account(1, 5_000_000))
        .unwrap();
    journal
        .record_session(SessionRecord {
            id: 10,
            name: "session-hostile".to_owned(),
            account_id: Some(1),
        })
        .unwrap();
    journal
        .record_order(legacy_order(101, 10, "RELIANCE", 10, 10_000))
        .unwrap();

    // --- Part A: unreadable/malformed lines are silently skipped, no rows. ---
    let junk_path = dir.join("junk.jsonl");
    write_lines(
        &junk_path,
        &[
            "not json at all".to_owned(),
            "{".to_owned(),
            r#"{"kind":"Fill","id":1"#.to_owned(),
            r#"{"kind":"Fill","id":1}"#.to_owned(),
            r#"{"kind":"Fill","id":1,"order_id":101,"qty":"ten","price":100}"#.to_owned(),
            r#"{"kind":"Fill","id":1.5,"order_id":101,"qty":1,"price":100}"#.to_owned(),
            r#"{"kind":"Fill","id":-1,"order_id":101,"qty":1,"price":100}"#.to_owned(),
            r#"{"kind":"Fill","id":18446744073709551616,"order_id":101,"qty":1,"price":100}"#
                .to_owned(),
            r#"{"kind":"Fill","id":5,"order_id":101,"qty":9223372036854775808,"price":100}"#
                .to_owned(),
            r#"{"kind":"Fill","id":5,"order_id":101,"qty":1,"price":100,"side":123}"#.to_owned(),
            r#"{"kind":"Refund","id":5}"#.to_owned(),
            "[1,2,3]".to_owned(),
            "null".to_owned(),
            "\"Fill\"".to_owned(),
        ],
    );
    assert_eq!(
        journal
            .import_legacy_jsonl(&junk_path)
            .expect("malformed lines skipped"),
        0
    );
    assert!(fill_ids(&journal).is_empty());

    let empty_path = dir.join("empty.jsonl");
    std::fs::write(&empty_path, b"").unwrap();
    assert_eq!(journal.import_legacy_jsonl(&empty_path).unwrap(), 0);
    assert!(fill_ids(&journal).is_empty());

    // --- Part B: serde-valid but SQLite-domain-invalid values fail closed. ---

    // Fill id above i64::MAX: `sql_id` rejects it with a Constraint error.
    let bad_id_path = dir.join("bad_id.jsonl");
    write_lines(
        &bad_id_path,
        &[
            r#"{"kind":"Fill","id":9223372036854775808,"order_id":101,"qty":1,"price":100}"#
                .to_owned(),
        ],
    );
    let err = journal
        .import_legacy_jsonl(&bad_id_path)
        .expect_err("id > i64::MAX must fail closed");
    assert!(
        constraint_message(&err)
            .map(|m| m.contains("invalid persistent identity"))
            .unwrap_or(false),
        "unexpected error for oversized id: {err:?}"
    );
    assert!(fill_ids(&journal).is_empty());

    // Fill order_id above i64::MAX: rejected before any lookup.
    let bad_order_id_path = dir.join("bad_order_id.jsonl");
    write_lines(
        &bad_order_id_path,
        &[
            r#"{"kind":"Fill","id":9201,"order_id":9223372036854775808,"qty":1,"price":100}"#
                .to_owned(),
        ],
    );
    let err = journal
        .import_legacy_jsonl(&bad_order_id_path)
        .expect_err("order_id > i64::MAX must fail closed");
    assert!(
        constraint_message(&err)
            .map(|m| m.contains("invalid persistent identity"))
            .unwrap_or(false),
        "unexpected error for oversized order_id: {err:?}"
    );
    assert!(fill_ids(&journal).is_empty());

    // Zero fill id: rejected only when the order exists (order lookup runs
    // first). The valid prefix line is already committed because the importer
    // writes per-line with no surrounding transaction (sharp edge: partial
    // prefix import is observable on any mid-file error).
    let zero_id_path = dir.join("zero_id.jsonl");
    write_lines(
        &zero_id_path,
        &[
            r#"{"kind":"Fill","id":9202,"order_id":101,"qty":1,"price":10000}"#.to_owned(),
            r#"{"kind":"Fill","id":0,"order_id":101,"qty":1,"price":10000}"#.to_owned(),
        ],
    );
    let err = journal
        .import_legacy_jsonl(&zero_id_path)
        .expect_err("id 0 against an existing order must fail closed");
    assert_eq!(
        constraint_message(&err),
        Some("invalid persistent identity: 0")
    );
    assert_eq!(
        fill_ids(&journal),
        vec![9202],
        "prefix line committed (no transaction)"
    );

    // CHECK(price > 0) violation: Sqlite error mid-file, later valid lines not
    // processed, earlier lines persist (documented non-transactional prefix).
    let zero_price_path = dir.join("zero_price.jsonl");
    write_lines(
        &zero_price_path,
        &[
            r#"{"kind":"Fill","id":9203,"order_id":101,"qty":1,"price":10000}"#.to_owned(),
            r#"{"kind":"Fill","id":9204,"order_id":101,"qty":1,"price":0}"#.to_owned(),
            r#"{"kind":"Fill","id":9205,"order_id":101,"qty":1,"price":10000}"#.to_owned(),
        ],
    );
    let err = journal
        .import_legacy_jsonl(&zero_price_path)
        .expect_err("price 0 violates CHECK(price > 0)");
    assert!(
        matches!(err, JournalError::Sqlite(_)),
        "unexpected error: {err:?}"
    );
    assert_eq!(fill_ids(&journal), vec![9202, 9203]);

    // CHECK(qty >= 0) violation.
    let negative_qty_path = dir.join("negative_qty.jsonl");
    write_lines(
        &negative_qty_path,
        &[r#"{"kind":"Fill","id":9206,"order_id":101,"qty":-1,"price":10000}"#.to_owned()],
    );
    let err = journal
        .import_legacy_jsonl(&negative_qty_path)
        .expect_err("qty -1 violates CHECK(qty >= 0)");
    assert!(
        matches!(err, JournalError::Sqlite(_)),
        "unexpected error: {err:?}"
    );
    assert_eq!(fill_ids(&journal), vec![9202, 9203]);

    // Invalid UTF-8 byte sequence: `lines()` yields an IO error, propagated as
    // JournalError::Io; prefix line persists, trailing line is never reached.
    let invalid_utf8_path = dir.join("invalid_utf8.jsonl");
    let mut bytes: Vec<u8> = Vec::new();
    bytes.extend_from_slice(br#"{"kind":"Fill","id":9207,"order_id":101,"qty":1,"price":10000}"#);
    bytes.push(b'\n');
    bytes.extend_from_slice(&[0xFF, 0xFE, b'{', b'\n']);
    bytes.extend_from_slice(br#"{"kind":"Fill","id":9208,"order_id":101,"qty":1,"price":10000}"#);
    bytes.push(b'\n');
    std::fs::write(&invalid_utf8_path, &bytes).unwrap();
    let err = journal
        .import_legacy_jsonl(&invalid_utf8_path)
        .expect_err("invalid UTF-8 must fail closed");
    assert!(
        matches!(err, JournalError::Io(_)),
        "unexpected error: {err:?}"
    );
    assert_eq!(fill_ids(&journal), vec![9202, 9203, 9207]);

    // Zero fill id against a NON-existent order is skipped silently (order
    // lookup short-circuits before `sql_id(fill.id)` is evaluated).
    let zero_id_orphan_path = dir.join("zero_id_orphan.jsonl");
    write_lines(
        &zero_id_orphan_path,
        &[r#"{"kind":"Fill","id":0,"order_id":999,"qty":1,"price":10000}"#.to_owned()],
    );
    assert_eq!(
        journal.import_legacy_jsonl(&zero_id_orphan_path).unwrap(),
        0
    );
    assert_eq!(fill_ids(&journal), vec![9202, 9203, 9207]);

    // The database remains consistent and usable after every failure above:
    // only the documented prefix rows exist, and no ledger/lot rows were made.
    assert!(journal.load_ledger().unwrap().is_empty());
    assert!(journal.load_lots().unwrap().is_empty());
    assert_eq!(journal.load_orders().unwrap().len(), 1);
    assert_eq!(
        journal
            .load_account()
            .unwrap()
            .expect("account")
            .cash_balance,
        5_000_000
    );
    drop(journal);

    let reopened = EventJournal::open(&base).expect("reopen after hostile imports");
    assert_eq!(fill_ids(&reopened), vec![9202, 9203, 9207]);
    assert!(reopened.load_ledger().unwrap().is_empty());
    assert!(reopened.load_lots().unwrap().is_empty());
    drop(reopened);

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 4. record_idempotency / load_idempotency contract.
// ---------------------------------------------------------------------------
#[test]
fn record_idempotency_contract_is_fail_closed_and_persists() {
    let (dir, base) = unique_dir("idem_key");
    let mut journal = EventJournal::open(&base).expect("open journal");

    let accepted = IdempotencyRecord {
        scope: "intent".to_owned(),
        key: "k-a".to_owned(),
        order_id: Some(101),
        decision: "Accepted".to_owned(),
    };
    journal.record_idempotency(&accepted).expect("first record");
    // Identical re-record is idempotent.
    journal
        .record_idempotency(&accepted)
        .expect("identical record is ok");
    assert_eq!(journal.load_idempotency().unwrap().len(), 1);

    // Same (scope, key) with a conflicting decision fails closed.
    let conflicting_decision = IdempotencyRecord {
        decision: "Rejected".to_owned(),
        ..accepted.clone()
    };
    let err = journal
        .record_idempotency(&conflicting_decision)
        .expect_err("conflicting decision must fail closed");
    assert_eq!(
        constraint_message(&err),
        Some("idempotency record mismatch")
    );

    // Same (scope, key, decision) but different order mapping fails closed.
    let conflicting_order = IdempotencyRecord {
        order_id: Some(102),
        ..accepted.clone()
    };
    let err = journal
        .record_idempotency(&conflicting_order)
        .expect_err("conflicting order mapping must fail closed");
    assert_eq!(
        constraint_message(&err),
        Some("idempotency record mismatch")
    );

    // Mapping Some -> None also conflicts.
    let conflicting_none = IdempotencyRecord {
        order_id: None,
        ..accepted.clone()
    };
    let err = journal
        .record_idempotency(&conflicting_none)
        .expect_err("removing the order mapping must fail closed");
    assert_eq!(
        constraint_message(&err),
        Some("idempotency record mismatch")
    );

    // The failed attempts did not mutate the stored row.
    let loaded = journal.load_idempotency().unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].scope, "intent");
    assert_eq!(loaded[0].key, "k-a");
    assert_eq!(loaded[0].order_id, Some(101));
    assert_eq!(loaded[0].decision, "Accepted");

    // Same key under a different scope is a distinct row.
    journal
        .record_idempotency(&IdempotencyRecord {
            scope: "other-scope".to_owned(),
            key: "k-a".to_owned(),
            order_id: Some(102),
            decision: "Accepted".to_owned(),
        })
        .expect("different scope is independent");

    // A decision without an order mapping (None) is allowed and round-trips.
    journal
        .record_idempotency(&IdempotencyRecord {
            scope: "intent".to_owned(),
            key: "k-b".to_owned(),
            order_id: None,
            decision: "Rejected".to_owned(),
        })
        .expect("None order_id allowed");

    // order_id 0 is outside the positive i64 SQLite identity domain.
    let err = journal
        .record_idempotency(&IdempotencyRecord {
            scope: "intent".to_owned(),
            key: "k-zero".to_owned(),
            order_id: Some(0),
            decision: "Accepted".to_owned(),
        })
        .expect_err("order_id 0 must be rejected");
    assert_eq!(
        constraint_message(&err),
        Some("invalid persistent identity: 0")
    );
    // The rejected row must not have been inserted.
    assert!(journal
        .load_idempotency()
        .unwrap()
        .iter()
        .all(|r| r.key != "k-zero"));
    drop(journal);

    // Reopen: rows survive, and conflicting re-record still fails closed.
    let mut reopened = EventJournal::open(&base).expect("reopen journal");
    let mut reloaded = reopened.load_idempotency().unwrap();
    // load_idempotency has no ORDER BY clause, so sort before comparing.
    reloaded.sort_by(|a, b| {
        (a.scope.as_str(), a.key.as_str()).cmp(&(b.scope.as_str(), b.key.as_str()))
    });
    let actual: Vec<(&str, &str, Option<u64>, &str)> = reloaded
        .iter()
        .map(|r| {
            (
                r.scope.as_str(),
                r.key.as_str(),
                r.order_id,
                r.decision.as_str(),
            )
        })
        .collect();
    assert_eq!(
        actual,
        vec![
            ("intent", "k-a", Some(101), "Accepted"),
            ("intent", "k-b", None, "Rejected"),
            ("other-scope", "k-a", Some(102), "Accepted"),
        ]
    );

    let err = reopened
        .record_idempotency(&IdempotencyRecord {
            scope: "intent".to_owned(),
            key: "k-a".to_owned(),
            order_id: Some(101),
            decision: "Rejected".to_owned(),
        })
        .expect_err("conflict after reopen must still fail closed");
    assert_eq!(
        constraint_message(&err),
        Some("idempotency record mismatch")
    );
    assert_eq!(reopened.load_idempotency().unwrap().len(), 3);
    drop(reopened);

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 5. save_account_snapshot + load_account consistency across reopen.
// ---------------------------------------------------------------------------
#[test]
fn save_account_snapshot_persists_exact_scalars_across_reopen() {
    let (dir, base) = unique_dir("snapshot");
    let starting_capital: i64 = 5_000_000;

    // Independent oracle for the snapshot scalars.
    let gross = 10_000i64 * 6; // 60_000
    let buy_fee = 120i64;
    let snapshot_cash = starting_capital - (gross + buy_fee); // 4_939_880
    let snapshot_realized = -2_533i64;
    let snapshot_fees = 400i64;
    let snapshot_reserved = 40_080i64;
    assert_eq!(snapshot_cash, 4_939_880);

    let mut journal = EventJournal::open(&base).expect("open journal");
    // Fresh database has no account yet.
    assert!(journal.load_account().unwrap().is_none());

    // Snapshot without an account row fails closed with NotFound.
    let orphan_snapshot = AccountSnapshot {
        account_id: 1,
        cash_balance: snapshot_cash,
        realized_pnl: snapshot_realized,
        cumulative_fees: snapshot_fees,
        reserved_funds: snapshot_reserved,
    };
    let err = journal
        .save_account_snapshot(&orphan_snapshot)
        .expect_err("snapshot without account must fail");
    assert!(
        matches!(err, JournalError::NotFound),
        "unexpected error: {err:?}"
    );
    assert!(journal.load_account().unwrap().is_none());

    journal
        .record_account(&paper_account(1, starting_capital))
        .expect("record account");
    journal
        .save_account_snapshot(&orphan_snapshot)
        .expect("snapshot applies to account 1");

    let account = journal.load_account().unwrap().expect("account loaded");
    assert_eq!(account.id, 1);
    assert_eq!(account.name, "paper-legacy-1");
    assert_eq!(
        account.starting_capital, starting_capital,
        "snapshot never alters starting_capital"
    );
    assert_eq!(account.cash_balance, snapshot_cash);
    assert_eq!(account.realized_pnl, snapshot_realized);
    assert_eq!(account.cumulative_fees, snapshot_fees);
    assert_eq!(account.reserved_funds, snapshot_reserved);

    // Wrong account id: UPDATE affects zero rows -> NotFound, values untouched.
    let err = journal
        .save_account_snapshot(&AccountSnapshot {
            account_id: 2,
            cash_balance: -1,
            realized_pnl: -1,
            cumulative_fees: -1,
            reserved_funds: -1,
        })
        .expect_err("unknown account id must fail");
    assert!(
        matches!(err, JournalError::NotFound),
        "unexpected error: {err:?}"
    );
    // account_id 0 is outside the positive i64 identity domain -> Constraint.
    let err = journal
        .save_account_snapshot(&AccountSnapshot {
            account_id: 0,
            cash_balance: -1,
            realized_pnl: -1,
            cumulative_fees: -1,
            reserved_funds: -1,
        })
        .expect_err("account_id 0 must fail");
    assert_eq!(
        constraint_message(&err),
        Some("invalid persistent identity: 0")
    );

    let account = journal.load_account().unwrap().expect("account loaded");
    assert_eq!(account.cash_balance, snapshot_cash);
    assert_eq!(account.realized_pnl, snapshot_realized);
    assert_eq!(account.cumulative_fees, snapshot_fees);
    assert_eq!(account.reserved_funds, snapshot_reserved);

    // Sharp edge: record_account on an existing account with matching
    // starting_capital is a silent no-op and does NOT revert snapshot fields.
    journal
        .record_account(&paper_account(1, starting_capital))
        .expect("re-record with same starting capital is allowed");
    let account = journal.load_account().unwrap().expect("account loaded");
    assert_eq!(account.cash_balance, snapshot_cash);
    assert_eq!(account.realized_pnl, snapshot_realized);
    assert_eq!(account.cumulative_fees, snapshot_fees);
    assert_eq!(account.reserved_funds, snapshot_reserved);

    // A different starting_capital is rejected fail-closed (even with the same id).
    let err = journal
        .record_account(&paper_account(1, starting_capital + 1))
        .expect_err("starting capital mismatch must fail closed");
    assert_eq!(
        constraint_message(&err),
        Some("starting capital mismatch for existing account")
    );
    // A different account id is rejected fail-closed.
    let err = journal
        .record_account(&paper_account(2, starting_capital))
        .expect_err("database is bound to account 1");
    assert!(
        constraint_message(&err)
            .map(|m| m.contains("database already bound to simulation account 1"))
            .unwrap_or(false),
        "unexpected error: {err:?}"
    );
    drop(journal);

    // Reopen: exact snapshot scalars and immutable starting_capital persist.
    let reopened = EventJournal::open(&base).expect("reopen journal");
    let account = reopened.load_account().unwrap().expect("account reloaded");
    assert_eq!(account.id, 1);
    assert_eq!(account.name, "paper-legacy-1");
    assert_eq!(account.starting_capital, starting_capital);
    assert_eq!(account.cash_balance, snapshot_cash);
    assert_eq!(account.realized_pnl, snapshot_realized);
    assert_eq!(account.cumulative_fees, snapshot_fees);
    assert_eq!(account.reserved_funds, snapshot_reserved);
    assert_eq!(
        account.cash_balance + buy_fee,
        starting_capital - gross,
        "oracle identity: cash + buy_fee == starting_capital - gross notional"
    );
    drop(reopened);

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 6. ledger_delta: checked price*qty semantics.
// ---------------------------------------------------------------------------
#[test]
fn ledger_delta_is_checked_integer_multiplication() {
    // Independent oracle in i128: product must fit in i64.
    fn oracle_delta(price: i64, qty: i64) -> Option<Money> {
        let product = (price as i128) * (qty as i128);
        if product >= i64::MIN as i128 && product <= i64::MAX as i128 {
            Some(Money(product as i64))
        } else {
            None
        }
    }

    // Concrete anchors verified by hand.
    assert_eq!(ledger_delta(10_000, 10), Some(Money(100_000)));
    assert_eq!(ledger_delta(0, 10), Some(Money(0)));
    assert_eq!(ledger_delta(10_000, 0), Some(Money(0)));
    assert_eq!(ledger_delta(0, 0), Some(Money::ZERO));
    assert_eq!(ledger_delta(10_000, -3), Some(Money(-30_000)));
    assert_eq!(ledger_delta(-10_000, 3), Some(Money(-30_000)));
    assert_eq!(ledger_delta(-10_000, -3), Some(Money(30_000)));
    assert_eq!(ledger_delta(i64::MAX, 1), Some(Money(i64::MAX)));
    assert_eq!(ledger_delta(i64::MIN, 1), Some(Money(i64::MIN)));
    assert_eq!(ledger_delta(i64::MAX, -1), Some(Money(-i64::MAX)));
    // Overflow directions must return None instead of wrapping/panicking.
    assert_eq!(ledger_delta(i64::MAX, 2), None);
    assert_eq!(ledger_delta(i64::MAX, -2), None);
    assert_eq!(ledger_delta(i64::MIN, 2), None);
    assert_eq!(ledger_delta(i64::MIN, -1), None);
    assert_eq!(ledger_delta(i64::MIN, -2), None);
    // Zero quantity never overflows even at the extremes.
    assert_eq!(ledger_delta(i64::MAX, 0), Some(Money(0)));
    assert_eq!(ledger_delta(i64::MIN, 0), Some(Money(0)));
    // Integer square-root boundaries of i64::MAX: 3037000499^2 fits,
    // 3037000500^2 overflows.
    assert_eq!(
        3_037_000_499i64 * 3_037_000_499i64,
        9_223_372_030_926_249_001
    );
    assert_eq!(
        ledger_delta(3_037_000_499, 3_037_000_499),
        Some(Money(9_223_372_030_926_249_001))
    );
    assert_eq!(ledger_delta(3_037_000_500, 3_037_000_500), None);
    assert_eq!(ledger_delta(-3_037_000_500, -3_037_000_500), None);
    assert_eq!(
        ledger_delta(-3_037_000_499, 3_037_000_499),
        Some(Money(-9_223_372_030_926_249_001))
    );

    // Exhaustive cross-check over a deterministic matrix against the oracle.
    let operands: [i64; 13] = [
        0,
        1,
        -1,
        2,
        -2,
        10_000,
        -10_000,
        1_000_000_007,
        -1_000_000_007,
        i64::MAX,
        i64::MIN,
        3_037_000_499,
        -3_037_000_500,
    ];
    for &price in &operands {
        for &qty in &operands {
            assert_eq!(
                ledger_delta(price, qty),
                oracle_delta(price, qty),
                "ledger_delta({price}, {qty}) diverged from i128 oracle"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 7. UTF-8 / long symbol text and import field-sanitization edges.
// ---------------------------------------------------------------------------
#[test]
fn legacy_import_handles_utf8_symbols_and_sanitizes_hostile_fields() {
    let (dir, base) = unique_dir("utf8");
    let legacy_path = dir.join("legacy.jsonl");
    let long_symbol = format!("{}-EQ", "निफ़्टी🚀".repeat(40));
    assert!(
        long_symbol.len() > 256,
        "symbol must be genuinely long multi-byte UTF-8"
    );
    assert!(long_symbol.chars().count() > 40);

    let mut journal = EventJournal::open(&base).expect("open journal");
    journal
        .record_account(&paper_account(1, 5_000_000))
        .unwrap();
    journal
        .record_session(SessionRecord {
            id: 2,
            name: "सत्र-legacy-🚀".to_owned(),
            account_id: Some(1),
        })
        .unwrap();
    journal
        .record_order(legacy_order(301, 2, &long_symbol, 3, 9_999))
        .unwrap();
    journal
        .record_order(legacy_order(302, 2, "TCS", 2, 5_000))
        .unwrap();

    write_lines(
        &legacy_path,
        &[
            // Hostile classification in legacy input: deserializes (plain String)
            // but the INSERT hardcodes SIMULATION_ONLY.
            r#"{"kind":"Fill","id":9501,"order_id":301,"qty":3,"price":9999,"classification":"LIVE","side":"SELL","fee_amount":50,"cumulative_qty":3}"#
                .to_owned(),
            // qty 0 is permitted by CHECK(qty >= 0): zero-quantity legacy fill
            // is imported as-is (sharp edge: no positivity guard on import).
            r#"{"kind":"Fill","id":9502,"order_id":302,"qty":0,"price":5000}"#.to_owned(),
            r#"{"kind":"Fill","id":9503,"order_id":302,"qty":2,"price":5000,"side":"SELL","fee_amount":50,"cumulative_qty":2}"#
                .to_owned(),
        ],
    );
    assert_eq!(journal.import_legacy_jsonl(&legacy_path).unwrap(), 3);

    let orders = journal.load_orders().unwrap();
    assert_eq!(orders.len(), 2);
    assert_eq!(orders[0].id, 301);
    assert_eq!(
        orders[0].symbol, long_symbol,
        "long UTF-8 symbol round-trips exactly"
    );
    assert_eq!(orders[1].id, 302);
    assert_eq!(orders[1].symbol, "TCS");
    let sessions = journal.load_sessions().unwrap();
    assert_eq!(sessions[0].name, "सत्र-legacy-🚀");

    let fills = journal.load_fills().unwrap();
    assert_eq!(fill_ids(&journal), vec![9501, 9502, 9503]);
    // Hostile classification is sanitized; side/fee/cumulative are dropped.
    assert_eq!(fills[0].order_id, 301);
    assert_eq!(fills[0].qty, 3);
    assert_eq!(fills[0].price, 9_999);
    assert_eq!(fills[0].classification, CLASSIFICATION_SIMULATION_ONLY);
    assert_eq!(fills[0].side, None);
    assert_eq!(fills[0].fee_amount, None);
    assert_eq!(fills[0].cumulative_qty, None);
    // Zero-qty legacy fill is stored verbatim.
    assert_eq!(fills[1].order_id, 302);
    assert_eq!(fills[1].qty, 0);
    assert_eq!(fills[1].price, 5_000);
    assert_eq!(fills[2].order_id, 302);
    assert_eq!(fills[2].qty, 2);
    assert_eq!(fills[2].price, 5_000);
    assert_eq!(fills[2].side, None);
    assert_eq!(fills[2].fee_amount, None);
    assert_eq!(fills[2].cumulative_qty, None);
    assert!(fills
        .iter()
        .all(|f| f.classification == CLASSIFICATION_SIMULATION_ONLY));
    // Import fabricates no ledger or lot side effects even for hostile input.
    assert!(journal.load_ledger().unwrap().is_empty());
    assert!(journal.load_lots().unwrap().is_empty());
    drop(journal);

    // Reopen: UTF-8 symbol and session name persist byte-for-byte.
    let reopened = EventJournal::open(&base).expect("reopen journal");
    let orders = reopened.load_orders().unwrap();
    assert_eq!(orders[0].symbol, long_symbol);
    let sessions = reopened.load_sessions().unwrap();
    assert_eq!(sessions[0].name, "सत्र-legacy-🚀");
    assert_eq!(fill_ids(&reopened), vec![9501, 9502, 9503]);
    assert!(reopened.load_ledger().unwrap().is_empty());
    assert!(reopened.load_lots().unwrap().is_empty());
    drop(reopened);

    let _ = std::fs::remove_dir_all(&dir);
}
