#![forbid(unsafe_code)]

//! PT-14 / K-015: Real SQLite durability, restart recovery, path-safety,
//! duplicate-fill rejection, corrupt-file fail-closed, and deterministic replay
//! regression suite for `event-journal`.

use core_types::fees::FeePolicyVersion;
use event_journal::{
    reject_reparse_components, reject_unsafe_location, AccountRecord, EventJournal, FillRecord,
    JournalError, LedgerEntry, OrderRecord, PersistentEventIdentity, SessionRecord,
    CLASSIFICATION_SIMULATION_ONLY,
};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn unique_db_base(label: &str) -> (PathBuf, PathBuf) {
    let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "tide_pt14_{label}_{}_{id}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    let base = dir.join("journal");
    (dir, base)
}

#[test]
fn sqlite_enforces_wal_foreign_keys_and_rejects_orphan_order() {
    let (dir, base) = unique_db_base("pragmas");
    let mut journal = EventJournal::open(&base).expect("open journal");
    let db_path = base.with_extension("sqlite");
    assert!(db_path.is_file());

    // `journal_mode=wal` persists on disk across handles.
    let conn = Connection::open(&db_path).expect("inspect sqlite");
    let jm: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(jm.to_ascii_lowercase(), "wal");
    drop(conn);

    // Foreign-key enforcement is active on EventJournal's own connection:
    // inserting an order for a nonexistent session must fail closed.
    let orphan = OrderRecord {
        id: 500,
        session_id: 999_999,
        symbol: "RELIANCE".to_owned(),
        qty: 1,
        price: 100,
        status: "Accepted".to_owned(),
        side: Some("Buy".to_owned()),
        idempotency_key: Some("orphan-1".to_owned()),
        filled_qty: 0,
        reserved_amount: 0,
        created_at_ns: 1,
        updated_at_ns: 1,
        reduce_only: Some(false),
        fee_policy: FeePolicyVersion::LegacyShare20V1,
        bound_fee_model: None,
    };
    assert!(matches!(
        journal.record_order(orphan),
        Err(JournalError::Sqlite(_))
    ));
    drop(journal);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn durable_append_restart_recovery_duplicate_guard_and_deterministic_replay() {
    let (dir, base) = unique_db_base("recovery");
    let fill_id_1 = PersistentEventIdentity::try_new().unwrap();
    let fill_id_2 = PersistentEventIdentity::try_new().unwrap();
    assert_ne!(fill_id_1, fill_id_2);

    {
        let mut j = EventJournal::open(&base).expect("open initial");
        j.record_account(&AccountRecord {
            id: 1,
            name: "paper-main".to_owned(),
            starting_capital: 5_000_000,
            cash_balance: 5_000_000,
            realized_pnl: 0,
            cumulative_fees: 0,
            reserved_funds: 0,
        })
        .unwrap();
        j.record_session(SessionRecord {
            id: 10,
            name: "session-alpha".to_owned(),
            account_id: Some(1),
        })
        .unwrap();
        j.record_order(OrderRecord {
            id: 100,
            session_id: 10,
            symbol: "RELIANCE".to_owned(),
            qty: 10,
            price: 10_000,
            status: "Accepted".to_owned(),
            side: Some("Buy".to_owned()),
            idempotency_key: Some("ord-100".to_owned()),
            filled_qty: 0,
            reserved_amount: 100_200,
            created_at_ns: 1_000,
            updated_at_ns: 1_000,
            reduce_only: Some(false),
            fee_policy: FeePolicyVersion::LegacyShare20V1,
            bound_fee_model: None,
        })
        .unwrap();

        let f1 = FillRecord {
            id: fill_id_1,
            order_id: 100,
            qty: 4,
            price: 10_000,
            classification: CLASSIFICATION_SIMULATION_ONLY.to_owned(),
            side: Some("Buy".to_owned()),
            fee_amount: Some(80),
            cumulative_qty: Some(4),
            fee_components: None,
        };
        let l1 = LedgerEntry {
            id: 1001,
            fill_id: fill_id_1.0,
            amount: -40_080,
            classification: CLASSIFICATION_SIMULATION_ONLY.to_owned(),
            fee_amount: Some(80),
            cash_delta: Some(-40_080),
            realized_pnl_delta: Some(0),
            entry_kind: "fill".to_owned(),
        };
        j.record_fill_and_ledger(f1.clone(), l1.clone()).unwrap();

        // Duplicate fill identity must fail closed without adding a second ledger row.
        assert!(matches!(
            j.record_fill_and_ledger(f1, LedgerEntry { id: 1002, ..l1 }),
            Err(JournalError::Duplicate(id)) if id == fill_id_1.0
        ));

        let f2 = FillRecord {
            id: fill_id_2,
            order_id: 100,
            qty: 6,
            price: 10_000,
            classification: CLASSIFICATION_SIMULATION_ONLY.to_owned(),
            side: Some("Buy".to_owned()),
            fee_amount: Some(120),
            cumulative_qty: Some(10),
            fee_components: None,
        };
        let l2 = LedgerEntry {
            id: 1003,
            fill_id: fill_id_2.0,
            amount: -60_120,
            classification: CLASSIFICATION_SIMULATION_ONLY.to_owned(),
            fee_amount: Some(120),
            cash_delta: Some(-60_120),
            realized_pnl_delta: Some(0),
            entry_kind: "fill".to_owned(),
        };
        j.record_fill_and_ledger(f2, l2).unwrap();
        j.record_audit("PT14_CHECKPOINT", "durable-ok").unwrap();
    }

    // Reopen and verify deterministic replay order + full recovery.
    let reopened = EventJournal::open(&base).expect("reopen journal");
    let acct = reopened.load_account().unwrap().expect("account persisted");
    assert_eq!(acct.starting_capital, 5_000_000);
    assert_eq!(reopened.load_sessions().unwrap().len(), 1);
    assert_eq!(reopened.load_orders().unwrap().len(), 1);
    let fills = reopened.load_fills().unwrap();
    assert_eq!(fills.len(), 2);
    assert!(fills[0].id.0 < fills[1].id.0);
    assert_eq!(fills[0].qty, 4);
    assert_eq!(fills[1].qty, 6);
    assert!(fills
        .iter()
        .all(|f| f.classification == CLASSIFICATION_SIMULATION_ONLY));
    let ledger = reopened.load_ledger().unwrap();
    assert_eq!(ledger.len(), 2);
    assert_eq!(ledger[0].id, 1001);
    assert_eq!(ledger[1].id, 1003);
    assert_eq!(reopened.load_audit_events(10).unwrap().len(), 1);
    drop(reopened);

    // Durable emergency stop persists across reopen.
    let db_path = base.with_extension("sqlite");
    EventJournal::request_emergency_stop(&db_path).expect("emergency stop latched");
    let after_stop = EventJournal::open(&base).expect("reopen after emergency stop");
    assert!(after_stop.load_emergency_lock().unwrap());
    drop(after_stop);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unsafe_paths_parent_traversal_and_corrupt_database_fail_closed() {
    let (dir, base) = unique_db_base("unsafe");
    assert!(reject_reparse_components(&base.with_extension("sqlite")).is_ok());

    // Parent directory traversal (`..`) rejected fail-closed.
    let traversal = dir.join("nested").join("..").join("journal.sqlite");
    assert!(reject_reparse_components(&traversal).is_err());

    // Network/UNC and portable cloud-sync paths rejected fail-closed across platforms.
    assert!(reject_unsafe_location(Path::new(r"\\server\share\tide.sqlite")).is_err());
    assert!(reject_unsafe_location(Path::new("demo/OneDrive/tide.sqlite")).is_err());
    assert!(reject_unsafe_location(Path::new("demo/Dropbox/tide.sqlite")).is_err());

    // Corrupt non-SQLite file must fail closed on EventJournal::open.
    let corrupt_base = dir.join("corrupt");
    std::fs::write(
        corrupt_base.with_extension("sqlite"),
        b"THIS IS NOT A VALID SQLITE DATABASE HEADER - CORRUPTED TAIL",
    )
    .unwrap();
    assert!(EventJournal::open(&corrupt_base).is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v7_to_v8_migration_preserves_rows_as_null_bindings() {
    let (dir, base) = unique_db_base("v8migrate");
    {
        let mut j = EventJournal::open(&base).expect("open v8 initial");
        j.record_account(&AccountRecord {
            id: 1,
            name: "paper-migrate".to_owned(),
            starting_capital: 5_000_000,
            cash_balance: 5_000_000,
            realized_pnl: 0,
            cumulative_fees: 0,
            reserved_funds: 0,
        })
        .unwrap();
        j.record_session(SessionRecord {
            id: 10,
            name: "session-migrate".to_owned(),
            account_id: Some(1),
        })
        .unwrap();
        j.record_order(OrderRecord {
            id: 100,
            session_id: 10,
            symbol: "RELIANCE".to_owned(),
            qty: 10,
            price: 10_000,
            status: "Accepted".to_owned(),
            side: Some("Buy".to_owned()),
            idempotency_key: Some("ord-migrate".to_owned()),
            filled_qty: 0,
            reserved_amount: 100_200,
            created_at_ns: 1_000,
            updated_at_ns: 1_000,
            reduce_only: Some(false),
            fee_policy: FeePolicyVersion::LegacyShare20V1,
            bound_fee_model: None,
        })
        .unwrap();
    }
    // Force a v7 schema by rebuilding a genuine v7 orders table and resetting the meta version.
    {
        let conn = Connection::open(base.with_extension("sqlite")).unwrap();
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        conn.execute_batch(
            "CREATE TABLE orders_v7 (
                id INTEGER PRIMARY KEY,
                session_id INTEGER NOT NULL,
                symbol TEXT NOT NULL,
                qty INTEGER NOT NULL CHECK(qty >= 0),
                price INTEGER NOT NULL CHECK(price > 0),
                status TEXT NOT NULL,
                classification TEXT NOT NULL CHECK(classification='SIMULATION_ONLY'),
                side TEXT,
                idempotency_key TEXT,
                filled_qty INTEGER,
                reserved_amount INTEGER,
                created_at_ns INTEGER,
                updated_at_ns INTEGER,
                reduce_only INTEGER NOT NULL DEFAULT 0,
                fee_policy INTEGER NOT NULL DEFAULT 0 CHECK(fee_policy IN (0,1)),
                FOREIGN KEY(session_id) REFERENCES sessions(id)
            );
            INSERT INTO orders_v7 SELECT id, session_id, symbol, qty, price, status, classification, side, idempotency_key, filled_qty, reserved_amount, created_at_ns, updated_at_ns, reduce_only, fee_policy FROM orders;
            DROP TABLE orders;
            ALTER TABLE orders_v7 RENAME TO orders;
            UPDATE schema_meta SET version = 7;"
        ).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    }
    {
        let j = EventJournal::open(&base).expect("reopen v7 as v8");
        let orders = j.load_orders().expect("load orders after v8 migration");
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].id, 100);
        assert_eq!(orders[0].fee_policy, FeePolicyVersion::LegacyShare20V1);
        assert!(orders[0].bound_fee_model.is_none());
        let conn = Connection::open(base.with_extension("sqlite")).unwrap();
        let meta: i64 = conn
            .query_row("SELECT version FROM schema_meta ORDER BY version DESC LIMIT 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(meta, event_journal::SCHEMA_VERSION);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tampered_bound_fee_model_json_is_rejected_on_load() {
    let (dir, base) = unique_db_base("v8tamper");
    {
        let mut j = EventJournal::open(&base).expect("open v8");
        j.record_session(SessionRecord {
            id: 10,
            name: "session-tamper".to_owned(),
            account_id: None,
        })
        .unwrap();
        let conn = Connection::open(base.with_extension("sqlite")).unwrap();
        conn.execute(
            "INSERT INTO orders (id, session_id, symbol, qty, price, status, classification, side, idempotency_key, filled_qty, reserved_amount, created_at_ns, updated_at_ns, reduce_only, fee_policy, bound_fee_model_json) VALUES (1, 10, 'X', 1, 100, 'New', 'SIMULATION_ONLY', 'Buy', NULL, 0, 100, 1, 1, 0, 2, '0000000000000000')",
            [],
        ).unwrap();
    }
    {
        let j = EventJournal::open(&base).expect("reopen v8");
        assert!(j.load_orders().is_err(), "tampered bound_fee_model_json must be rejected");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
