#![forbid(unsafe_code)]

//! QH-10A: Adversarial event-journal recovery/replay integration tests.
//!
//! Every test drives the real production `EventJournal` API in isolated temp
//! directories. `rusqlite` is already a crate dependency and is used here only
//! for read-only inspection of persistent file properties (WAL flag, backup
//! snapshots); all writes go through production transactions.

use core_types::fees::FeePolicyVersion;
use event_journal::{
    AccountRecord, AccountSnapshot, CohortFillBundle, EventJournal, FillRecord, IdempotencyRecord,
    JournalError, LedgerEntry, LotRecord, MatcherCohortRecord, OrderRecord, OrderStateUpdate,
    PersistentEventIdentity, RiskStateRecord, SessionRecord, CLASSIFICATION_SIMULATION_ONLY,
};
use rusqlite::Connection;
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

macro_rules! assert_same_json {
    ($actual:expr, $expected:expr, $what:expr) => {{
        let actual_json = serde_json::to_string(&$actual).expect("serialize actual record");
        let expected_json = serde_json::to_string(&$expected).expect("serialize expected record");
        assert_eq!(
            actual_json, expected_json,
            "{} diverged from the committed record",
            $what
        );
    }};
}

/// SQLite zero-fills the truncated tail bytes of a torn page, so a damaged
/// text cell reads back as the committed prefix followed by NUL bytes of the
/// same total length.
fn text_matches_or_torn_zero_fill(actual: &str, expected: &str) -> bool {
    if actual == expected {
        return true;
    }
    let (actual_bytes, expected_bytes) = (actual.as_bytes(), expected.as_bytes());
    if actual_bytes.len() != expected_bytes.len() {
        return false;
    }
    for index in 0..actual_bytes.len() {
        if actual_bytes[index] != expected_bytes[index] {
            return actual_bytes[index..].iter().all(|byte| *byte == 0);
        }
    }
    true
}

/// A torn-page read is tolerated only as zero-fill degradation of a committed
/// record: every leaf equals the committed value or its type's zero value
/// (0 / false / committed prefix with NUL-filled tail). Any other divergence
/// is a fabricated or mutated row and fails the assertion.
fn json_matches_or_torn_zero_fill(
    actual: &serde_json::Value,
    expected: &serde_json::Value,
) -> bool {
    use serde_json::Value;
    if actual == expected {
        return true;
    }
    match (expected, actual) {
        (Value::String(expected_text), Value::String(actual_text)) => {
            text_matches_or_torn_zero_fill(actual_text, expected_text)
        }
        (Value::Number(_), Value::Number(actual_number)) => actual_number.as_i64() == Some(0),
        (Value::Bool(expected_bool), Value::Bool(actual_bool)) => *expected_bool && !*actual_bool,
        (Value::Array(expected_items), Value::Array(actual_items)) => {
            expected_items.len() == actual_items.len()
                && expected_items.iter().zip(actual_items.iter()).all(
                    |(expected_item, actual_item)| {
                        json_matches_or_torn_zero_fill(actual_item, expected_item)
                    },
                )
        }
        (Value::Object(expected_fields), Value::Object(actual_fields)) => {
            expected_fields.len() == actual_fields.len()
                && expected_fields.iter().all(|(name, expected_value)| {
                    actual_fields
                        .get(name)
                        .map(|actual_value| {
                            json_matches_or_torn_zero_fill(actual_value, expected_value)
                        })
                        .unwrap_or(false)
                })
        }
        _ => false,
    }
}

macro_rules! assert_same_or_torn_zero_fill {
    ($actual:expr, $expected:expr, $what:expr) => {{
        let actual_value = serde_json::to_value(&$actual).expect("serialize actual record");
        let expected_value = serde_json::to_value(&$expected).expect("serialize expected record");
        assert!(
            json_matches_or_torn_zero_fill(&actual_value, &expected_value),
            "{} diverged from the committed record beyond torn-page zero-fill: {} vs {}",
            $what,
            actual_value,
            expected_value
        );
    }};
}

fn unique_db_base(label: &str) -> (PathBuf, PathBuf) {
    let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tide_qh10a_{label}_{}_{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    let base = dir.join("journal");
    (dir, base)
}

fn db_path_for(base: &Path) -> PathBuf {
    base.with_extension("sqlite")
}

fn sidecar_path(db: &Path, suffix: &str) -> PathBuf {
    let mut os = db.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn copy_database_with_sidecars(source_db: &Path, dest_db: &Path) {
    std::fs::copy(source_db, dest_db).expect("copy sqlite database file");
    for suffix in ["-wal", "-shm"] {
        let src = sidecar_path(source_db, suffix);
        if src.is_file() {
            std::fs::copy(&src, sidecar_path(dest_db, suffix)).expect("copy sqlite sidecar");
        }
    }
}

// ---------------------------------------------------------------------------
// Deterministic committed seed records shared by the recovery tests
// ---------------------------------------------------------------------------

fn seed_account() -> AccountRecord {
    AccountRecord {
        id: 1,
        name: "paper-journal".to_owned(),
        starting_capital: 5_000_000,
        cash_balance: 5_000_000,
        realized_pnl: 0,
        cumulative_fees: 0,
        reserved_funds: 0,
    }
}

fn seed_account_final() -> AccountRecord {
    AccountRecord {
        cash_balance: 4_959_920,
        cumulative_fees: 80,
        reserved_funds: 60_120,
        ..seed_account()
    }
}

fn seed_session() -> SessionRecord {
    SessionRecord {
        id: 10,
        name: "session-journal".to_owned(),
        account_id: Some(1),
    }
}

fn seed_order_initial() -> OrderRecord {
    OrderRecord {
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
    }
}

fn seed_order_final() -> OrderRecord {
    OrderRecord {
        status: "PartiallyFilled".to_owned(),
        filled_qty: 4,
        reserved_amount: 60_120,
        updated_at_ns: 2_000,
        ..seed_order_initial()
    }
}

fn seed_fill(id: PersistentEventIdentity) -> FillRecord {
    FillRecord {
        id,
        order_id: 100,
        qty: 4,
        price: 10_000,
        classification: CLASSIFICATION_SIMULATION_ONLY.to_owned(),
        side: Some("Buy".to_owned()),
        fee_amount: Some(80),
        cumulative_qty: Some(4),
        fee_components: None,
    }
}

fn seed_ledger(fill_id: u64) -> LedgerEntry {
    LedgerEntry {
        id: 1001,
        fill_id,
        amount: -40_080,
        classification: CLASSIFICATION_SIMULATION_ONLY.to_owned(),
        fee_amount: Some(80),
        cash_delta: Some(-40_080),
        realized_pnl_delta: Some(0),
        entry_kind: "fill".to_owned(),
    }
}

fn seed_update() -> OrderStateUpdate {
    OrderStateUpdate {
        order_id: 100,
        status: "PartiallyFilled".to_owned(),
        filled_qty: 4,
        reserved_amount: 60_120,
        updated_at_ns: 2_000,
    }
}

fn seed_account_after() -> AccountSnapshot {
    AccountSnapshot {
        account_id: 1,
        cash_balance: 4_959_920,
        realized_pnl: 0,
        cumulative_fees: 80,
        reserved_funds: 60_120,
    }
}

fn seed_lot(fill_id: u64) -> LotRecord {
    LotRecord {
        fill_id,
        session_id: 10,
        account_id: 1,
        symbol: "RELIANCE".to_owned(),
        qty_remaining: 4,
        unit_cost: 10_000,
        extra_cost_qty: 0,
        sequence: 1,
    }
}

fn seed_risk() -> RiskStateRecord {
    RiskStateRecord {
        session_id: 10,
        emergency_locked: false,
        daily_realized_pnl: 0,
        realized_pnl: 0,
        max_peak_equity: 5_000_000,
        max_cost_basis_equity: 5_000_000,
        cash_balance: 4_959_920,
        reserved_funds: 60_120,
        cumulative_fees: 80,
    }
}

fn post_damage_order() -> OrderRecord {
    OrderRecord {
        id: 200,
        session_id: 10,
        symbol: "TCS".to_owned(),
        qty: 1,
        price: 3_000,
        status: "Accepted".to_owned(),
        side: Some("Buy".to_owned()),
        idempotency_key: Some("ord-post-damage".to_owned()),
        filled_qty: 0,
        reserved_amount: 3_006,
        created_at_ns: 9_000,
        updated_at_ns: 9_000,
        reduce_only: Some(false),
        fee_policy: FeePolicyVersion::LegacyShare20V1,
        bound_fee_model: None,
    }
}

fn seed_journal(journal: &mut EventJournal, fill_id: PersistentEventIdentity) {
    journal
        .record_account(&seed_account())
        .expect("record account");
    journal
        .record_session(seed_session())
        .expect("record session");
    journal
        .record_order(seed_order_initial())
        .expect("record order");
    let fill = seed_fill(fill_id);
    let ledger = seed_ledger(fill_id.0);
    let update = seed_update();
    let account = seed_account_after();
    let lots = [seed_lot(fill_id.0)];
    let risk = seed_risk();
    journal
        .record_fill_and_ledger_and_update_order(
            &fill,
            &ledger,
            &update,
            &account,
            "RELIANCE",
            &lots[..],
            Some(&risk),
        )
        .expect("record fill transaction");
}

fn snapshot_state(journal: &EventJournal) -> Vec<String> {
    let account = journal.load_account().expect("load_account");
    let mut sessions = journal.load_sessions().expect("load_sessions");
    sessions.sort_by_key(|session| session.id);
    let orders = journal.load_orders().expect("load_orders");
    let fills = journal.load_fills().expect("load_fills");
    let ledger = journal.load_ledger().expect("load_ledger");
    let lots = journal.load_lots().expect("load_lots");
    let mut idempotency = journal.load_idempotency().expect("load_idempotency");
    idempotency.sort_by(|a, b| a.scope.cmp(&b.scope).then_with(|| a.key.cmp(&b.key)));
    let cohorts = journal
        .load_matcher_cohorts()
        .expect("load_matcher_cohorts");
    let audit = journal.load_audit_events(1_000).expect("load_audit_events");
    let risk10 = journal.load_risk_state(10).expect("load_risk_state(10)");
    let risk11 = journal.load_risk_state(11).expect("load_risk_state(11)");
    let emergency = journal.load_emergency_lock().expect("load_emergency_lock");
    vec![
        serde_json::to_string(&account).expect("serialize account"),
        serde_json::to_string(&sessions).expect("serialize sessions"),
        serde_json::to_string(&orders).expect("serialize orders"),
        serde_json::to_string(&fills).expect("serialize fills"),
        serde_json::to_string(&ledger).expect("serialize ledger"),
        serde_json::to_string(&lots).expect("serialize lots"),
        serde_json::to_string(&idempotency).expect("serialize idempotency"),
        serde_json::to_string(&cohorts).expect("serialize cohorts"),
        serde_json::to_string(&audit).expect("serialize audit"),
        serde_json::to_string(&risk10).expect("serialize risk 10"),
        serde_json::to_string(&risk11).expect("serialize risk 11"),
        serde_json::to_string(&emergency).expect("serialize emergency lock"),
    ]
}

/// Every record that a damaged journal returns must be a committed record
/// (or the explicit post-damage order when its write is allowed). A damaged
/// file may fail closed at any read, and SQLite may zero-fill the truncated
/// tail bytes of a torn page; identity fields must survive intact and every
/// other field may only be the committed value or its zero value (0 / false /
/// NUL-filled text). The journal must never fabricate or invent new values.
fn assert_committed_reads_intact(
    journal: &EventJournal,
    expected_fill_id: u64,
    committed_audit: &HashSet<(String, String)>,
    allow_post_damage_order: bool,
) {
    let committed_account = seed_account_final();
    let committed_session = seed_session();
    let committed_order = seed_order_final();
    let committed_fill = seed_fill(PersistentEventIdentity(expected_fill_id));
    let committed_ledger = seed_ledger(expected_fill_id);
    let committed_lot = seed_lot(expected_fill_id);

    if let Ok(Some(account)) = journal.load_account() {
        assert_eq!(
            account.id, committed_account.id,
            "damaged journal fabricated an account id"
        );
        assert_same_or_torn_zero_fill!(account, committed_account, "account after tail damage");
    }
    if let Ok(sessions) = journal.load_sessions() {
        assert!(
            sessions.len() <= 1,
            "damaged journal fabricated sessions: {}",
            sessions.len()
        );
        for session in &sessions {
            assert_eq!(
                session.id, committed_session.id,
                "damaged journal fabricated a session id"
            );
            assert_same_or_torn_zero_fill!(session, committed_session, "session after tail damage");
        }
    }
    if let Ok(orders) = journal.load_orders() {
        let limit = if allow_post_damage_order { 2 } else { 1 };
        assert!(
            orders.len() <= limit,
            "damaged journal produced unexpected order count: {}",
            orders.len()
        );
        for order in &orders {
            if order.id == 100 {
                assert_same_or_torn_zero_fill!(
                    order,
                    committed_order,
                    "committed order after tail damage"
                );
            } else if allow_post_damage_order && order.id == 200 {
                assert_same_or_torn_zero_fill!(order, post_damage_order(), "post-damage order");
            } else {
                panic!(
                    "damaged journal fabricated or lost order id {} (post-damage write allowed={allow_post_damage_order})",
                    order.id
                );
            }
        }
    }
    if let Ok(fills) = journal.load_fills() {
        assert!(
            fills.len() <= 1,
            "damaged journal fabricated fills: {}",
            fills.len()
        );
        for fill in &fills {
            assert_eq!(
                fill.id, committed_fill.id,
                "damaged journal fabricated a fill identity"
            );
            assert_same_or_torn_zero_fill!(fill, committed_fill, "fill after tail damage");
        }
    }
    if let Ok(ledger) = journal.load_ledger() {
        assert!(
            ledger.len() <= 1,
            "damaged journal fabricated ledger rows: {}",
            ledger.len()
        );
        for entry in &ledger {
            assert_eq!(
                entry.id, committed_ledger.id,
                "damaged journal fabricated a ledger id"
            );
            assert_eq!(
                entry.fill_id, committed_ledger.fill_id,
                "damaged journal fabricated a ledger fill reference"
            );
            assert_same_or_torn_zero_fill!(
                entry,
                committed_ledger,
                "ledger entry after tail damage"
            );
        }
    }
    if let Ok(lots) = journal.load_lots() {
        assert!(
            lots.len() <= 1,
            "damaged journal fabricated position lots: {}",
            lots.len()
        );
        for lot in &lots {
            assert_eq!(
                lot.fill_id, committed_lot.fill_id,
                "damaged journal fabricated a lot fill reference"
            );
            assert_eq!(
                lot.sequence, committed_lot.sequence,
                "damaged journal fabricated a lot sequence"
            );
            assert_same_or_torn_zero_fill!(lot, committed_lot, "lot after tail damage");
        }
    }
    if let Ok(events) = journal.load_audit_events(1_000) {
        assert!(
            events.len() <= committed_audit.len(),
            "damaged journal fabricated audit rows: {}",
            events.len()
        );
        let canonical_classification = CLASSIFICATION_SIMULATION_ONLY;
        for event in &events {
            assert!(
                event.id > 0,
                "damaged journal fabricated an audit id: {}",
                event.id
            );
            assert!(
                text_matches_or_torn_zero_fill(&event.classification, canonical_classification),
                "damaged journal fabricated an audit classification: {:?}",
                event.classification
            );
            let matched = committed_audit.iter().any(|(event_type, payload)| {
                let event_type_ok = text_matches_or_torn_zero_fill(&event.event_type, event_type);
                let payload_ok = text_matches_or_torn_zero_fill(&event.payload, payload);
                event_type_ok && payload_ok
            });
            assert!(
                matched,
                "damaged journal fabricated audit event: ({:?}, {:?})",
                event.event_type, event.payload
            );
        }
    }
    if let Ok(locked) = journal.load_emergency_lock() {
        assert!(!locked, "damaged journal fabricated an emergency latch");
    }
}

fn check_damaged_journal(
    base: &Path,
    expected_fill_id: u64,
    committed_audit: &HashSet<(String, String)>,
) {
    match EventJournal::open(base) {
        // Fail closed: a torn header/schema is rejected outright.
        Err(_) => {}
        Ok(mut journal) => {
            assert_committed_reads_intact(&journal, expected_fill_id, committed_audit, false);

            // A write after tail damage must fail closed or persist exactly; it
            // must never silently corrupt the committed financial rows.
            let write_succeeded = journal.record_order(post_damage_order()).is_ok();
            drop(journal);

            if let Ok(reopened) = EventJournal::open(base) {
                assert_committed_reads_intact(
                    &reopened,
                    expected_fill_id,
                    committed_audit,
                    write_succeeded,
                );
            }
        }
    }
}

#[test]
fn torn_and_appended_database_tail_fail_closed_without_fabricated_rows() {
    let (dir, base) = unique_db_base("torn");
    let fill_id = PersistentEventIdentity::try_new().expect("reserve fill identity");
    let source_db = db_path_for(&base);
    let mut committed_audit: HashSet<(String, String)> = HashSet::new();

    {
        let mut journal = EventJournal::open(&base).expect("open source journal");
        seed_journal(&mut journal, fill_id);
        for index in 0..24u32 {
            let payload = format!("bulk-{index:02}-{}", "x".repeat(180));
            journal
                .record_audit("TORN_BULK", &payload)
                .expect("record bulk audit");
            committed_audit.insert(("TORN_BULK".to_owned(), payload));
        }
        journal
            .record_audit("TORN_CHECKPOINT", "committed-before-damage")
            .expect("record checkpoint audit");
        committed_audit.insert((
            "TORN_CHECKPOINT".to_owned(),
            "committed-before-damage".to_owned(),
        ));
    }

    assert!(source_db.is_file());
    let original_len = std::fs::metadata(&source_db)
        .expect("stat source journal")
        .len();
    assert!(
        original_len > 8_192,
        "seeded journal too small for torn-tail coverage: {original_len}"
    );

    // Truncating the tail cuts into the final database page(s); reopening must
    // fail closed or expose only intact committed rows.
    for tail in [64u64, 512, 4096] {
        let torn_base = dir.join(format!("torn_{tail}"));
        let torn_db = db_path_for(&torn_base);
        copy_database_with_sidecars(&source_db, &torn_db);
        assert_eq!(
            std::fs::metadata(&torn_db).expect("stat torn copy").len(),
            original_len
        );
        let torn_len = original_len - tail;
        assert!(torn_len > 0);
        {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(&torn_db)
                .expect("open torn copy for truncation");
            file.set_len(torn_len).expect("truncate torn tail");
            file.sync_all().expect("sync torn copy");
        }
        assert_eq!(
            std::fs::metadata(&torn_db)
                .expect("stat truncated copy")
                .len(),
            torn_len
        );
        check_damaged_journal(&torn_base, fill_id.0, &committed_audit);
    }

    // Appending garbage past the final page must likewise never fabricate or
    // mutate rows; SQLite may tolerate the trailing bytes.
    let garbage_base = dir.join("appended_garbage");
    let garbage_db = db_path_for(&garbage_base);
    copy_database_with_sidecars(&source_db, &garbage_db);
    {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&garbage_db)
            .expect("open copy for garbage append");
        file.write_all(&[0xA5u8; 4096])
            .expect("append garbage tail");
        file.sync_all().expect("sync garbage copy");
    }
    assert_eq!(
        std::fs::metadata(&garbage_db)
            .expect("stat garbage copy")
            .len(),
        original_len + 4096
    );
    check_damaged_journal(&garbage_base, fill_id.0, &committed_audit);

    // The untouched source journal remains fully readable and intact.
    let intact = EventJournal::open(&base).expect("reopen untouched source journal");
    let fills = intact.load_fills().expect("load source fills");
    assert_eq!(fills.len(), 1);
    assert_same_json!(fills[0], seed_fill(fill_id), "source fill");
    let orders = intact.load_orders().expect("load source orders");
    assert_eq!(orders.len(), 1);
    assert_same_json!(orders[0], seed_order_final(), "source order");
    let ledger = intact.load_ledger().expect("load source ledger");
    assert_eq!(ledger.len(), 1);
    assert_same_json!(ledger[0], seed_ledger(fill_id.0), "source ledger");
    drop(intact);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_reopen_state_is_identical_and_deterministic() {
    let (dir, base) = unique_db_base("determinism");
    let fill_id_1 = PersistentEventIdentity::try_new().expect("fill id 1");
    let fill_id_2 = PersistentEventIdentity::try_new().expect("fill id 2");
    assert!(fill_id_1.0 < fill_id_2.0);

    let order_100 = seed_order_initial();
    let order_101 = OrderRecord {
        id: 101,
        session_id: 11,
        symbol: "INFY".to_owned(),
        qty: 5,
        price: 50_000,
        status: "Accepted".to_owned(),
        side: Some("Buy".to_owned()),
        idempotency_key: Some("ord-101".to_owned()),
        filled_qty: 0,
        reserved_amount: 250_500,
        created_at_ns: 1_100,
        updated_at_ns: 1_100,
        reduce_only: Some(false),
        fee_policy: FeePolicyVersion::LegacyShare20V1,
        bound_fee_model: None,
    };
    let idem_100 = IdempotencyRecord {
        scope: "client".to_owned(),
        key: "k-100".to_owned(),
        order_id: Some(100),
        decision: "accepted".to_owned(),
    };
    let idem_101 = IdempotencyRecord {
        scope: "client".to_owned(),
        key: "k-101".to_owned(),
        order_id: Some(101),
        decision: "accepted".to_owned(),
    };
    let reserve_100 = AccountSnapshot {
        account_id: 1,
        cash_balance: 5_000_000,
        realized_pnl: 0,
        cumulative_fees: 0,
        reserved_funds: 100_200,
    };
    let reserve_101 = AccountSnapshot {
        account_id: 1,
        cash_balance: 5_000_000,
        realized_pnl: 0,
        cumulative_fees: 0,
        reserved_funds: 350_700,
    };

    let f1 = seed_fill(fill_id_1);
    let l1 = seed_ledger(fill_id_1.0);
    let u1 = seed_update();
    let snap1 = seed_account_after();
    let lots1 = vec![seed_lot(fill_id_1.0)];
    let risk1 = seed_risk();

    let f2 = FillRecord {
        id: fill_id_2,
        order_id: 101,
        qty: 2,
        price: 50_000,
        classification: CLASSIFICATION_SIMULATION_ONLY.to_owned(),
        side: Some("Buy".to_owned()),
        fee_amount: Some(100),
        cumulative_qty: Some(2),
        fee_components: None,
    };
    let l2 = LedgerEntry {
        id: 1002,
        fill_id: fill_id_2.0,
        amount: -100_100,
        classification: CLASSIFICATION_SIMULATION_ONLY.to_owned(),
        fee_amount: Some(100),
        cash_delta: Some(-100_100),
        realized_pnl_delta: Some(0),
        entry_kind: "fill".to_owned(),
    };
    let u2 = OrderStateUpdate {
        order_id: 101,
        status: "PartiallyFilled".to_owned(),
        filled_qty: 2,
        reserved_amount: 150_300,
        updated_at_ns: 3_000,
    };
    let snap2 = AccountSnapshot {
        account_id: 1,
        cash_balance: 4_859_820,
        realized_pnl: 0,
        cumulative_fees: 180,
        reserved_funds: 210_420,
    };
    let lots2 = vec![LotRecord {
        fill_id: fill_id_2.0,
        session_id: 11,
        account_id: 1,
        symbol: "INFY".to_owned(),
        qty_remaining: 2,
        unit_cost: 50_000,
        extra_cost_qty: 0,
        sequence: 2,
    }];
    let risk2 = RiskStateRecord {
        session_id: 11,
        emergency_locked: false,
        daily_realized_pnl: 0,
        realized_pnl: 0,
        max_peak_equity: 5_000_000,
        max_cost_basis_equity: 5_000_000,
        cash_balance: 4_859_820,
        reserved_funds: 150_300,
        cumulative_fees: 180,
    };
    let cancel_101 = OrderStateUpdate {
        order_id: 101,
        status: "Cancelled".to_owned(),
        filled_qty: 2,
        reserved_amount: 0,
        updated_at_ns: 4_000,
    };
    let final_account = AccountSnapshot {
        account_id: 1,
        cash_balance: 4_859_820,
        realized_pnl: 0,
        cumulative_fees: 180,
        reserved_funds: 60_120,
    };
    let risk2_final = RiskStateRecord {
        session_id: 11,
        emergency_locked: false,
        daily_realized_pnl: 0,
        realized_pnl: 0,
        max_peak_equity: 5_100_000,
        max_cost_basis_equity: 5_050_000,
        cash_balance: 4_859_820,
        reserved_funds: 60_120,
        cumulative_fees: 180,
    };
    let fill_id_1_raw = fill_id_1.0;
    let fill_id_2_raw = fill_id_2.0;

    let baseline = {
        let mut journal = EventJournal::open(&base).expect("open determinism journal");
        journal
            .record_account(&seed_account())
            .expect("record account");
        journal
            .record_session(seed_session())
            .expect("record session 10");
        journal
            .record_session(SessionRecord {
                id: 11,
                name: "session-beta".to_owned(),
                account_id: Some(1),
            })
            .expect("record session 11");
        journal
            .record_order_and_idempotency(&order_100, Some(&idem_100), Some(&reserve_100))
            .expect("record order 100");
        journal
            .record_order_and_idempotency(&order_101, Some(&idem_101), Some(&reserve_101))
            .expect("record order 101");
        journal
            .record_fill_and_ledger_and_update_order(
                &f1,
                &l1,
                &u1,
                &snap1,
                "RELIANCE",
                &lots1,
                Some(&risk1),
            )
            .expect("record fill 1");
        journal
            .record_fill_and_ledger_and_update_order(
                &f2,
                &l2,
                &u2,
                &snap2,
                "INFY",
                &lots2,
                Some(&risk2),
            )
            .expect("record fill 2");
        journal
            .update_order_state_and_account(&cancel_101, &final_account)
            .expect("cancel order 101");
        journal
            .save_account_snapshot(&final_account)
            .expect("save account snapshot");
        journal
            .save_risk_state(&risk2_final)
            .expect("save final risk state");
        journal
            .record_idempotency(&IdempotencyRecord {
                scope: "risk".to_owned(),
                key: "daily-reset".to_owned(),
                order_id: None,
                decision: "allow".to_owned(),
            })
            .expect("record idempotency");
        journal
            .record_audit("DET_CHECKPOINT", "cross-reopen")
            .expect("record audit");
        let baseline = snapshot_state(&journal);
        drop(journal);
        baseline
    };

    for reopen in 0..3u32 {
        let reopened = EventJournal::open(&base).expect("reopen determinism journal");
        let snapshot = snapshot_state(&reopened);
        assert_eq!(
            snapshot, baseline,
            "reopen #{reopen} state diverged from committed baseline"
        );

        let account = reopened
            .load_account()
            .expect("load_account")
            .expect("account present");
        assert_eq!(account.id, 1);
        assert_eq!(account.starting_capital, 5_000_000);
        assert_eq!(account.cash_balance, 4_859_820);
        assert_eq!(account.realized_pnl, 0);
        assert_eq!(account.cumulative_fees, 180);
        assert_eq!(account.reserved_funds, 60_120);

        let orders = reopened.load_orders().expect("load_orders");
        assert_eq!(
            orders.iter().map(|o| o.id).collect::<Vec<_>>(),
            vec![100, 101]
        );
        assert_eq!(orders[0].status, "PartiallyFilled");
        assert_eq!(orders[0].filled_qty, 4);
        assert_eq!(orders[0].reserved_amount, 60_120);
        assert_eq!(orders[0].updated_at_ns, 2_000);
        assert_eq!(orders[0].fee_policy, FeePolicyVersion::LegacyShare20V1);
        assert_eq!(orders[1].status, "Cancelled");
        assert_eq!(orders[1].filled_qty, 2);
        assert_eq!(orders[1].reserved_amount, 0);
        assert_eq!(orders[1].updated_at_ns, 4_000);

        let fills = reopened.load_fills().expect("load_fills");
        assert_eq!(
            fills.iter().map(|f| f.id.0).collect::<Vec<_>>(),
            vec![fill_id_1_raw, fill_id_2_raw]
        );
        assert_eq!(fills[0].qty, 4);
        assert_eq!(fills[1].qty, 2);
        assert!(fills
            .iter()
            .all(|f| f.classification == CLASSIFICATION_SIMULATION_ONLY));
        assert_same_json!(fills[0], f1, "fill 1 replay");
        assert_same_json!(fills[1], f2, "fill 2 replay");

        let ledger = reopened.load_ledger().expect("load_ledger");
        assert_eq!(
            ledger.iter().map(|l| l.id).collect::<Vec<_>>(),
            vec![1001, 1002]
        );
        assert_eq!(
            ledger.iter().map(|l| l.amount).collect::<Vec<_>>(),
            vec![-40_080, -100_100]
        );
        assert_eq!(ledger[0].fill_id, fill_id_1_raw);
        assert_eq!(ledger[1].fill_id, fill_id_2_raw);
        assert_same_json!(ledger[0], l1, "ledger 1 replay");
        assert_same_json!(ledger[1], l2, "ledger 2 replay");

        let lots = reopened.load_lots().expect("load_lots");
        assert_eq!(lots.len(), 2);
        assert_eq!(
            lots.iter().map(|l| l.sequence).collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(lots[0].fill_id, fill_id_1_raw);
        assert_eq!(lots[0].symbol, "RELIANCE");
        assert_eq!(lots[0].qty_remaining, 4);
        assert_eq!(lots[1].fill_id, fill_id_2_raw);
        assert_eq!(lots[1].symbol, "INFY");
        assert_eq!(lots[1].qty_remaining, 2);
        assert_eq!(lots[1].session_id, 11);

        let idem = reopened.load_idempotency().expect("load_idempotency");
        assert_eq!(idem.len(), 3);
        assert!(idem.iter().any(|r| r.scope == "client"
            && r.key == "k-100"
            && r.order_id == Some(100)
            && r.decision == "accepted"));
        assert!(idem.iter().any(|r| r.scope == "client"
            && r.key == "k-101"
            && r.order_id == Some(101)
            && r.decision == "accepted"));
        assert!(idem.iter().any(|r| r.scope == "risk"
            && r.key == "daily-reset"
            && r.order_id.is_none()
            && r.decision == "allow"));

        let risk10 = reopened
            .load_risk_state(10)
            .expect("load_risk_state(10)")
            .expect("risk 10 present");
        assert_eq!(risk10.reserved_funds, 60_120);
        assert_eq!(risk10.cumulative_fees, 80);
        assert_eq!(risk10.cash_balance, 4_959_920);
        assert_eq!(risk10.max_peak_equity, 5_000_000);

        let risk11 = reopened
            .load_risk_state(11)
            .expect("load_risk_state(11)")
            .expect("risk 11 present");
        assert_eq!(risk11.reserved_funds, 60_120);
        assert_eq!(risk11.cumulative_fees, 180);
        assert_eq!(risk11.cash_balance, 4_859_820);
        assert_eq!(risk11.max_peak_equity, 5_100_000);
        assert_eq!(risk11.max_cost_basis_equity, 5_050_000);

        assert!(!reopened.load_emergency_lock().expect("emergency lock"));

        let audit = reopened.load_audit_events(100).expect("load_audit_events");
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].event_type, "DET_CHECKPOINT");
        assert_eq!(audit[0].payload, "cross-reopen");
        drop(reopened);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cohort_and_fill_replay_is_idempotent_and_never_doubles_financial_effects() {
    let (dir, base) = unique_db_base("cohort_replay");
    let fill_id_1 = PersistentEventIdentity::try_new().expect("fill id 1");
    let fill_id_2 = PersistentEventIdentity::try_new().expect("fill id 2");
    assert!(fill_id_1.0 < fill_id_2.0);

    let sha_committed = "0123456789abcdef".repeat(4);
    let sha_second = "fedcba9876543210".repeat(4);

    let cohort1 = MatcherCohortRecord {
        run_id: 7,
        cohort_seq: 1,
        dataset_sha256: sha_committed,
        receive_ms: 1_700_000_000_000,
        symbol: "RELIANCE".to_owned(),
        fills_committed: 1,
    };
    let cohort1_tampered = MatcherCohortRecord {
        dataset_sha256: "f".repeat(64),
        ..cohort1.clone()
    };
    let cohort2_duplicate_fill = MatcherCohortRecord {
        run_id: 7,
        cohort_seq: 2,
        dataset_sha256: sha_second,
        receive_ms: 1_700_000_001_000,
        symbol: "RELIANCE".to_owned(),
        fills_committed: 1,
    };
    let cohort2 = cohort2_duplicate_fill.clone();

    let f1 = seed_fill(fill_id_1);
    let l1 = seed_ledger(fill_id_1.0);
    let u1 = seed_update();
    let snap1 = seed_account_after();
    let lots1 = vec![seed_lot(fill_id_1.0)];
    let bundle1 = [CohortFillBundle {
        fill: &f1,
        ledger: &l1,
        order_update: &u1,
        account: &snap1,
        lots_symbol: "RELIANCE",
        lots_for_symbol: lots1.as_slice(),
        risk: None,
    }];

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
        id: 1002,
        fill_id: fill_id_2.0,
        amount: -60_120,
        classification: CLASSIFICATION_SIMULATION_ONLY.to_owned(),
        fee_amount: Some(120),
        cash_delta: Some(-60_120),
        realized_pnl_delta: Some(0),
        entry_kind: "fill".to_owned(),
    };
    let u2 = OrderStateUpdate {
        order_id: 100,
        status: "Filled".to_owned(),
        filled_qty: 10,
        reserved_amount: 0,
        updated_at_ns: 5_000,
    };
    let snap2 = AccountSnapshot {
        account_id: 1,
        cash_balance: 4_899_800,
        realized_pnl: 0,
        cumulative_fees: 200,
        reserved_funds: 0,
    };
    let lot2 = LotRecord {
        fill_id: fill_id_2.0,
        session_id: 10,
        account_id: 1,
        symbol: "RELIANCE".to_owned(),
        qty_remaining: 6,
        unit_cost: 10_000,
        extra_cost_qty: 0,
        sequence: 2,
    };
    let lots2 = vec![seed_lot(fill_id_1.0), lot2.clone()];
    let bundle2 = [CohortFillBundle {
        fill: &f2,
        ledger: &l2,
        order_update: &u2,
        account: &snap2,
        lots_symbol: "RELIANCE",
        lots_for_symbol: lots2.as_slice(),
        risk: None,
    }];

    {
        let mut journal = EventJournal::open(&base).expect("open cohort journal");
        journal
            .record_account(&seed_account())
            .expect("record account");
        journal
            .record_session(seed_session())
            .expect("record session");
        journal
            .record_order(seed_order_initial())
            .expect("record order");

        assert!(journal
            .record_matcher_cohort_and_fills(&cohort1, &bundle1[..])
            .expect("commit cohort 1"));
        // Identical replay of the same cursor is an idempotent no-op.
        assert!(!journal
            .record_matcher_cohort_and_fills(&cohort1, &bundle1[..])
            .expect("replay cohort 1"));
        // Mutated cohort identity for an existing cursor fails closed.
        assert!(matches!(
            journal.record_matcher_cohort_and_fills(&cohort1_tampered, &bundle1[..]),
            Err(JournalError::Constraint(_))
        ));
        // Replaying the same fill id under a fresh cursor must fail closed with
        // Duplicate and roll back the entire cohort transaction.
        assert!(matches!(
            journal.record_matcher_cohort_and_fills(&cohort2_duplicate_fill, &bundle1[..]),
            Err(JournalError::Duplicate(id)) if id == fill_id_1.0
        ));

        assert_eq!(
            journal.load_matcher_cohorts().expect("load cohorts").len(),
            1
        );
        assert_eq!(journal.load_fills().expect("load fills").len(), 1);
        assert_eq!(journal.load_ledger().expect("load ledger").len(), 1);
        assert_eq!(journal.load_lots().expect("load lots").len(), 1);
        let account = journal
            .load_account()
            .expect("load account")
            .expect("account present");
        assert_eq!(account.cash_balance, 4_959_920);
        assert_eq!(account.cumulative_fees, 80);
        assert_eq!(account.reserved_funds, 60_120);
        drop(journal);
    }

    {
        let mut reopened = EventJournal::open(&base).expect("reopen cohort journal");
        assert!(!reopened
            .record_matcher_cohort_and_fills(&cohort1, &bundle1[..])
            .expect("replay cohort 1 after reopen"));
        assert_eq!(reopened.load_fills().expect("load fills").len(), 1);
        assert_eq!(reopened.load_ledger().expect("load ledger").len(), 1);
        assert_eq!(reopened.load_lots().expect("load lots").len(), 1);
        assert_eq!(
            reopened.load_matcher_cohorts().expect("load cohorts").len(),
            1
        );

        // The rolled-back cursor 2 is still free for a genuinely new fill.
        assert!(reopened
            .record_matcher_cohort_and_fills(&cohort2, &bundle2[..])
            .expect("commit cohort 2"));
        assert!(!reopened
            .record_matcher_cohort_and_fills(&cohort2, &bundle2[..])
            .expect("replay cohort 2"));
        drop(reopened);
    }

    let final_journal = EventJournal::open(&base).expect("final cohort reopen");
    let cohorts = final_journal.load_matcher_cohorts().expect("load cohorts");
    assert_eq!(cohorts.len(), 2);
    assert_eq!(cohorts[0], cohort1);
    assert_eq!(cohorts[1], cohort2);
    assert_eq!(final_journal.max_matcher_run_id().expect("max run id"), 7);

    let fills = final_journal.load_fills().expect("load fills");
    assert_eq!(fills.len(), 2);
    assert_same_json!(fills[0], f1, "cohort fill 1");
    assert_same_json!(fills[1], f2, "cohort fill 2");

    let ledger = final_journal.load_ledger().expect("load ledger");
    assert_eq!(ledger.len(), 2);
    assert_eq!(
        ledger.iter().map(|l| l.id).collect::<Vec<_>>(),
        vec![1001, 1002]
    );
    assert_same_json!(ledger[0], l1, "cohort ledger 1");
    assert_same_json!(ledger[1], l2, "cohort ledger 2");
    assert_eq!(
        ledger.iter().filter(|l| l.id == 1002).count(),
        1,
        "replayed fill must not duplicate the ledger row"
    );

    let lots = final_journal.load_lots().expect("load lots");
    assert_eq!(lots.len(), 2);
    assert_same_json!(lots[0], seed_lot(fill_id_1.0), "cohort lot 1");
    assert_same_json!(lots[1], lot2, "cohort lot 2");

    let account = final_journal
        .load_account()
        .expect("load account")
        .expect("account present");
    let expected_account = AccountRecord {
        cash_balance: 4_899_800,
        cumulative_fees: 200,
        reserved_funds: 0,
        ..seed_account()
    };
    assert_same_json!(account, expected_account, "cohort final account");

    let orders = final_journal.load_orders().expect("load orders");
    assert_eq!(orders.len(), 1);
    let expected_order = OrderRecord {
        status: "Filled".to_owned(),
        filled_qty: 10,
        reserved_amount: 0,
        updated_at_ns: 5_000,
        ..seed_order_initial()
    };
    assert_same_json!(orders[0], expected_order, "cohort final order");
    assert!(final_journal
        .load_risk_state(10)
        .expect("load_risk_state")
        .is_none());
    assert!(!final_journal.load_emergency_lock().expect("emergency lock"));
    drop(final_journal);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn journal_open_enforces_wal_and_foreign_keys_pragmas() {
    let (dir, base) = unique_db_base("pragmas");
    let db_path = db_path_for(&base);
    let mut journal = EventJournal::open(&base).expect("open journal");
    assert!(db_path.is_file());

    // journal_mode=wal persists in the database file and is observable from an
    // independent read-only inspection connection.
    {
        let conn = Connection::open(&db_path).expect("inspect journal file");
        let journal_mode: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("read journal_mode");
        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
        let integrity: String = conn
            .query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))
            .expect("integrity_check");
        assert_eq!(integrity, "ok");
    }

    // foreign_keys=ON on the production connection: an order for a missing
    // session must fail closed at the FK constraint and leave no row behind.
    let orphan = OrderRecord {
        id: 501,
        session_id: 987_654,
        symbol: "RELIANCE".to_owned(),
        qty: 1,
        price: 10_000,
        status: "Accepted".to_owned(),
        side: Some("Buy".to_owned()),
        idempotency_key: Some("orphan-qh10a".to_owned()),
        filled_qty: 0,
        reserved_amount: 10_020,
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
    assert!(journal.load_orders().expect("load_orders").is_empty());

    // Default durable state: unlatched emergency lock, no fabricated account.
    assert!(!journal.load_emergency_lock().expect("emergency lock"));
    assert!(journal.load_account().expect("load_account").is_none());

    // Per-connection `synchronous=FULL` and `busy_timeout=5000` live on the
    // private production connection and cannot be observed from an external
    // handle; they stay covered by the crate's in-crate unit tests. The durable
    // write path is still exercised end-to-end through the public API below.
    journal
        .record_account(&seed_account())
        .expect("record account");
    drop(journal);

    let reopened = EventJournal::open(&base).expect("reopen journal");
    let account = reopened
        .load_account()
        .expect("load_account")
        .expect("account present");
    assert_eq!(account.id, 1);
    assert_eq!(account.cash_balance, 5_000_000);
    assert!(reopened.load_orders().expect("load_orders").is_empty());
    drop(reopened);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn backup_vacuum_and_restore_snapshots_are_self_contained_and_consistent() {
    let (dir, base) = unique_db_base("backup");
    let fill_id = PersistentEventIdentity::try_new().expect("fill id");
    let source_db = db_path_for(&base);

    let (baseline, backup_sqlite, vacuum_sqlite) = {
        let mut journal = EventJournal::open(&base).expect("open source journal");
        seed_journal(&mut journal, fill_id);

        let account = journal
            .load_account()
            .expect("load_account")
            .expect("account present");
        assert_eq!(account.cash_balance, 4_959_920);
        assert_eq!(account.cumulative_fees, 80);
        assert_eq!(account.reserved_funds, 60_120);
        let baseline = snapshot_state(&journal);

        let backup_dir = dir.join("backup");
        std::fs::create_dir_all(&backup_dir).expect("create backup dir");
        let backup_sqlite = backup_dir.join("snapshot.sqlite");
        journal
            .backup_to(&backup_sqlite)
            .expect("backup_to production snapshot");
        assert!(backup_sqlite.is_file());
        // Never overwrite an existing snapshot.
        assert!(journal.backup_to(&backup_sqlite).is_err());

        let vacuum_dir = dir.join("vacuum");
        std::fs::create_dir_all(&vacuum_dir).expect("create vacuum dir");
        let vacuum_sqlite = vacuum_dir.join("snapshot.sqlite");
        journal
            .vacuum_into_backup(&vacuum_sqlite)
            .expect("vacuum_into_backup snapshot");
        assert!(vacuum_sqlite.is_file());
        assert!(journal.vacuum_into_backup(&vacuum_sqlite).is_err());

        drop(journal);
        (baseline, backup_sqlite, vacuum_sqlite)
    };

    // Snapshots must be index-integrity clean, FK-clean, rollback-journal files.
    for path in [&backup_sqlite, &vacuum_sqlite] {
        let conn = Connection::open(path).expect("inspect backup snapshot");
        let journal_mode: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("read backup journal_mode");
        assert_eq!(journal_mode.to_ascii_lowercase(), "delete");
        let integrity: String = conn
            .query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))
            .expect("backup integrity_check");
        assert_eq!(integrity, "ok");
        let mut check = conn
            .prepare("PRAGMA foreign_key_check")
            .expect("prepare foreign_key_check");
        let mut rows = check.query([]).expect("run foreign_key_check");
        assert!(
            rows.next().expect("read foreign_key_check").is_none(),
            "backup snapshot violates foreign keys"
        );
        drop(rows);
        drop(check);
        drop(conn);
    }

    // Restore from the pristine DELETE-mode snapshots before any production
    // open converts a snapshot file to WAL.
    let restore_dir = dir.join("restore");
    std::fs::create_dir_all(&restore_dir).expect("create restore dir");
    let restored_sqlite = restore_dir.join("restored.sqlite");
    EventJournal::restore_to_new(&backup_sqlite, &restored_sqlite).expect("restore_to_new");
    assert!(restored_sqlite.is_file());
    // Restore never overwrites an existing destination.
    assert!(EventJournal::restore_to_new(&backup_sqlite, &restored_sqlite).is_err());

    // Remove the operational journal and its sidecars: snapshots must remain
    // independently reopenable through the production API.
    std::fs::remove_file(&source_db).expect("remove operational journal");
    for suffix in ["-wal", "-shm"] {
        let sidecar = sidecar_path(&source_db, suffix);
        if sidecar.exists() {
            let _ = std::fs::remove_file(sidecar);
        }
    }

    let backup_journal =
        EventJournal::open(dir.join("backup").join("snapshot")).expect("reopen backup_to snapshot");
    assert_eq!(
        snapshot_state(&backup_journal),
        baseline,
        "backup_to snapshot diverged from committed state"
    );
    drop(backup_journal);

    let vacuum_journal = EventJournal::open(dir.join("vacuum").join("snapshot"))
        .expect("reopen vacuum_into_backup snapshot");
    assert_eq!(
        snapshot_state(&vacuum_journal),
        baseline,
        "vacuum_into_backup snapshot diverged from committed state"
    );
    drop(vacuum_journal);

    let restored_journal =
        EventJournal::open(restore_dir.join("restored")).expect("reopen restored journal");
    assert_eq!(
        snapshot_state(&restored_journal),
        baseline,
        "restored snapshot diverged from committed state"
    );
    drop(restored_journal);

    let _ = std::fs::remove_dir_all(&dir);
}
