#![forbid(unsafe_code)]

mod backup;
mod ownership;
pub use ownership::{
    checked_u128_to_u64, reject_reparse_components, reject_unsafe_location, OwnershipError,
    OwnershipGuard,
};
use core_types::Money;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static CTR: AtomicU64 = AtomicU64::new(1);

fn sql_id(id: u64) -> Result<i64> {
    i64::try_from(id)
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| JournalError::Constraint(format!("invalid persistent identity: {id}")))
}

fn sql_id_from(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<u64> {
    checked_read_id(row.get(column)?)
}

fn checked_read_id(id: i64) -> rusqlite::Result<u64> {
    u64::try_from(id).ok().filter(|id| *id > 0)
        .ok_or(rusqlite::Error::IntegralValueOutOfRange(0, id))
}

use core_types::fees::{BoundFeeModel, FeeBreakdown, FeePolicyVersion};

pub const SCHEMA_VERSION: i64 = 9;
pub const MONEY_SCALE: i64 = 100;
pub const PRICE_SCALE: i64 = 100;
pub const CLASSIFICATION_SIMULATION_ONLY: &str = "SIMULATION_ONLY";

fn default_classification() -> String {
    CLASSIFICATION_SIMULATION_ONLY.to_string()
}

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("journal ownership error: {0}")]
    Ownership(#[from] OwnershipError),
    #[error("duplicate event id: {0}")]
    Duplicate(u64),
    #[error("not found")]
    NotFound,
    #[error("emergency lock engaged")]
    EmergencyLocked,
    #[error("insufficient funds")]
    InsufficientFunds,
    #[error("invalid schema version: {0}")]
    BadSchema(i64),
    #[error("constraint violation: {0}")]
    Constraint(String),
    #[error("test-barrier: stdin EOF (parent terminated / pipe closed); transaction rolled back")]
    BarrierEof,
    #[error("test-barrier: invalid directive {0:?}; transaction rolled back")]
    BarrierInvalidInput(String),
    #[error("test-barrier: timeout waiting for parent directive ({0}s); transaction rolled back")]
    BarrierTimeout(u64),
}

pub type Result<T> = std::result::Result<T, JournalError>;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PersistentEventIdentity(pub u64);

impl PersistentEventIdentity {
    pub fn new() -> Self {
        Self::try_new().expect("persistent event identity exhausted")
    }

    pub fn try_new() -> Result<Self> {
        CTR.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| {
            sql_id(id).ok()?;
            id.checked_add(1)
        })
        .map(Self)
        .map_err(|_| JournalError::Constraint("persistent event identity exhausted".into()))
    }
}

impl Default for PersistentEventIdentity {
    fn default() -> Self {
        Self(0)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub account_id: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccountRecord {
    pub id: u64,
    pub name: String,
    pub starting_capital: i64,
    pub cash_balance: i64,
    pub realized_pnl: i64,
    pub cumulative_fees: i64,
    pub reserved_funds: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrderRecord {
    pub id: u64,
    pub session_id: u64,
    pub symbol: String,
    pub qty: i64,
    pub price: i64,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub filled_qty: i64,
    #[serde(default)]
    pub reserved_amount: i64,
    #[serde(default)]
    pub created_at_ns: i64,
    #[serde(default)]
    pub updated_at_ns: i64,
    /// Durable marker for an authorized reduce-only exit. Only such an
    /// order may be recorded as `Accepted` while the emergency latch is set.
    #[serde(default)]
    pub reduce_only: Option<bool>,
    #[serde(default)]
    pub fee_policy: FeePolicyVersion,
    /// Immutable bound fee model for code-2 orders. NULL for legacy (0/1)
    /// policies. Populated in the same transaction as the order insert.
    #[serde(default)]
    pub bound_fee_model: Option<BoundFeeModel>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FillRecord {
    pub id: PersistentEventIdentity,
    pub order_id: u64,
    pub qty: i64,
    pub price: i64,
    #[serde(default = "default_classification")]
    pub classification: String,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub fee_amount: Option<i64>,
    #[serde(default)]
    pub cumulative_qty: Option<i64>,
    #[serde(default)]
    pub fee_components: Option<FeeBreakdown>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub id: u64,
    pub fill_id: u64,
    pub amount: i64,
    #[serde(default = "default_classification")]
    pub classification: String,
    #[serde(default)]
    pub fee_amount: Option<i64>,
    #[serde(default)]
    pub cash_delta: Option<i64>,
    #[serde(default)]
    pub realized_pnl_delta: Option<i64>,
    #[serde(default)]
    pub entry_kind: String,
}

#[derive(Clone, Debug)]
pub struct OrderStateUpdate {
    pub order_id: u64,
    pub status: String,
    pub filled_qty: i64,
    pub reserved_amount: i64,
    pub updated_at_ns: i64,
}

#[derive(Clone, Debug)]
pub struct AccountSnapshot {
    pub account_id: u64,
    pub cash_balance: i64,
    pub realized_pnl: i64,
    pub cumulative_fees: i64,
    pub reserved_funds: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IdempotencyRecord {
    pub scope: String,
    pub key: String,
    pub order_id: Option<u64>,
    pub decision: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LotRecord {
    pub fill_id: u64,
    pub session_id: u64,
    pub account_id: u64,
    pub symbol: String,
    pub qty_remaining: i64,
    pub unit_cost: i64,
    #[serde(default)]
    pub extra_cost_qty: i64,
    pub sequence: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuditEventRecord {
    pub id: i64,
    pub event_type: String,
    pub payload: String,
    pub classification: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RiskStateRecord {
    pub session_id: u64,
    pub emergency_locked: bool,
    pub daily_realized_pnl: i64,
    pub realized_pnl: i64,
    pub max_peak_equity: i64,
    pub max_cost_basis_equity: i64,
    pub cash_balance: i64,
    pub reserved_funds: i64,
    pub cumulative_fees: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatcherCohortRecord {
    pub run_id: u64,
    pub cohort_seq: u64,
    pub dataset_sha256: String,
    pub receive_ms: u64,
    pub symbol: String,
    pub fills_committed: u64,
}

pub struct CohortFillBundle<'a> {
    pub fill: &'a FillRecord,
    pub ledger: &'a LedgerEntry,
    pub order_update: &'a OrderStateUpdate,
    pub account: &'a AccountSnapshot,
    pub lots_symbol: &'a str,
    pub lots_for_symbol: &'a [LotRecord],
    pub risk: Option<&'a RiskStateRecord>,
}

pub struct EventJournal {
    conn: Connection,
    _owner: OwnershipGuard,
}

impl EventJournal {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let db_path = path.with_extension("sqlite");
        reject_reparse_components(&db_path)?;
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(&db_path)?;
        let canonical = std::fs::canonicalize(&db_path)?;
        let owner = OwnershipGuard::acquire(&canonical)?;
        let mut conn = Connection::open(owner.canonical_db())?;
        conn.pragma_update(None, "journal_mode", "wal")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "cache_size", -2000)?;
        let jm: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        if jm.to_lowercase() != "wal" {
            return Err(JournalError::Constraint(format!("wal not enabled: {}", jm)));
        }
        let fk: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
        if fk != 1 {
            return Err(JournalError::Constraint("foreign_keys not enabled".into()));
        }
        conn.execute_batch("CREATE TABLE IF NOT EXISTS schema_meta (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL)")?;
        let current: Option<i64> = conn
            .query_row(
                "SELECT version FROM schema_meta ORDER BY version DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(prev_version) = current {
            if (1..SCHEMA_VERSION).contains(&prev_version) {
                backup::pre_migration_vacuum_backup(&conn, owner.canonical_db(), prev_version)?;
            }
        }
        match current {
            None | Some(2) => Self::create_schema_v2(&conn)?,
            Some(1) => Self::migrate_v1_to_v2(&conn)?,
            // v3 is a supported prior schema: the versioned block below upgrades it.
            Some(3..=8) => {}
            Some(SCHEMA_VERSION) => {}
            Some(v) => return Err(JournalError::BadSchema(v)),
        }
        if current != Some(SCHEMA_VERSION) {
            conn.pragma_update(None, "foreign_keys", "OFF")?;
            let res: Result<()> = (|| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let column_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('risk_state') WHERE name='max_cost_basis_equity')",
                [],
                |row| row.get(0),
            )?;
            if !column_exists {
                tx.execute_batch(
                    "ALTER TABLE risk_state ADD COLUMN max_cost_basis_equity INTEGER NOT NULL DEFAULT 0;
                     UPDATE risk_state SET max_cost_basis_equity=max_peak_equity;",
                )?;
            }
            let reduce_only_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('orders') WHERE name='reduce_only')",
                [], |row| row.get(0))?;
            if !reduce_only_exists {
                tx.execute_batch("ALTER TABLE orders ADD COLUMN reduce_only INTEGER NOT NULL DEFAULT 0")?;
            }
            let lot_extra_cost_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('position_lots') WHERE name='extra_cost_qty')",
                [], |row| row.get(0))?;
            if !lot_extra_cost_exists {
                tx.execute_batch(
                    "ALTER TABLE position_lots ADD COLUMN extra_cost_qty INTEGER NOT NULL DEFAULT 0
                     CHECK(extra_cost_qty >= 0 AND extra_cost_qty <= qty_remaining);",
                )?;
            }
            Self::add_column_if_missing(
                &tx,
                "orders",
                "fee_policy",
                "INTEGER NOT NULL DEFAULT 0",
            )?;
            let bound_fee_model_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('orders') WHERE name='bound_fee_model_json')",
                [], |row| row.get(0))?;
            if !bound_fee_model_exists {
                tx.execute_batch("ALTER TABLE orders ADD COLUMN bound_fee_model_json TEXT")?;
            }
            let fee_policy_check: Option<String> = tx
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type='table' AND name='orders'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .ok();
            let needs_fee_policy_check = fee_policy_check
                .as_deref()
                .map(|sql| {
                    !sql.contains("fee_policy IN (0,1,2)")
                        || !sql.contains("bound_fee_model_json IS NOT NULL")
                })
                .unwrap_or(true);
            if needs_fee_policy_check {
                tx.execute_batch(
                    "CREATE TABLE orders_v8 (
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
                        fee_policy INTEGER NOT NULL DEFAULT 0 CHECK(fee_policy IN (0,1,2)),
                        bound_fee_model_json TEXT,
                        FOREIGN KEY(session_id) REFERENCES sessions(id),
                        CHECK((fee_policy = 2 AND bound_fee_model_json IS NOT NULL)
                            OR (fee_policy IN (0,1) AND bound_fee_model_json IS NULL))
                    );
                     INSERT INTO orders_v8 (id, session_id, symbol, qty, price, status, classification, side, idempotency_key, filled_qty, reserved_amount, created_at_ns, updated_at_ns, reduce_only, fee_policy, bound_fee_model_json)
                     SELECT id, session_id, symbol, qty, price, status, classification, side, idempotency_key, filled_qty, reserved_amount, created_at_ns, updated_at_ns, COALESCE(reduce_only,0), COALESCE(fee_policy,0), bound_fee_model_json FROM orders;
                     DROP TABLE orders;
                     ALTER TABLE orders_v8 RENAME TO orders;
                     CREATE INDEX IF NOT EXISTS idx_orders_session_id ON orders(session_id);",
                )?;
                let fk_violated = tx.prepare("PRAGMA foreign_key_check")?.exists([])?;
                if fk_violated {
                    return Err(JournalError::Constraint("orders v8 rebuild violated foreign keys".into()));
                }
            }
            Self::add_column_if_missing(&tx, "fills", "fee_components", "TEXT")?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS matcher_cohorts (
                    run_id INTEGER NOT NULL CHECK(run_id > 0),
                    cohort_seq INTEGER NOT NULL CHECK(cohort_seq > 0),
                    dataset_sha256 TEXT NOT NULL CHECK(length(dataset_sha256) = 64),
                    receive_ms INTEGER NOT NULL CHECK(receive_ms >= 0),
                    symbol TEXT NOT NULL,
                    fills_committed INTEGER NOT NULL CHECK(fills_committed >= 0),
                    classification TEXT NOT NULL CHECK(classification='SIMULATION_ONLY'),
                    PRIMARY KEY (run_id, cohort_seq)
                );",
            )?;
            tx.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_position_lots_symbol_account ON position_lots (symbol, account_id);",
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO schema_meta (version, applied_at) VALUES (?1, datetime('now'))",
                params![SCHEMA_VERSION],
            )?;
            tx.commit()?;
                Ok(())
            })();
            let restore = conn.pragma_update(None, "foreign_keys", "ON");
            res?;
            restore?;
        }
        conn.set_prepared_statement_cache_capacity(64);
        conn.execute(
            "INSERT OR IGNORE INTO emergency_lock (id, locked, reason, classification)
             SELECT 1, COALESCE(MAX(emergency_locked), 0), 'initialized from risk state', 'SIMULATION_ONLY' FROM risk_state",
            [],
        )?;
        let max_fill: i64 = conn
            .query_row("SELECT COALESCE(MAX(id),0) FROM fills", [], |r| r.get(0))?;
        if max_fill > 0 {
            CTR.fetch_max((max_fill as u64).saturating_add(1), Ordering::Relaxed);
        }
        Ok(Self { conn, _owner: owner })
    }

    fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>> {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({})", table))?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        let mut out = HashSet::new();
        for r in rows {
            out.insert(r?);
        }
        Ok(out)
    }

    fn add_column_if_missing(
        conn: &Connection,
        table: &str,
        column: &str,
        decl: &str,
    ) -> Result<()> {
        if !Self::table_columns(conn, table)?.contains(column) {
            conn.execute_batch(&format!(
                "ALTER TABLE {} ADD COLUMN {} {}",
                table, column, decl
            ))?;
        }
        Ok(())
    }

    fn create_aux_tables(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            r#"
        CREATE TABLE IF NOT EXISTS risk_state (
            session_id INTEGER PRIMARY KEY,
            emergency_locked INTEGER NOT NULL CHECK(emergency_locked IN (0,1)),
            daily_realized_pnl INTEGER NOT NULL,
            realized_pnl INTEGER NOT NULL,
            max_peak_equity INTEGER NOT NULL,
            cash_balance INTEGER NOT NULL,
            reserved_funds INTEGER NOT NULL,
            cumulative_fees INTEGER NOT NULL,
            classification TEXT NOT NULL CHECK(classification='SIMULATION_ONLY'),
            FOREIGN KEY(session_id) REFERENCES sessions(id)
        );
        CREATE TABLE IF NOT EXISTS position_lots (
            fill_id INTEGER PRIMARY KEY,
            session_id INTEGER NOT NULL,
            account_id INTEGER NOT NULL,
            symbol TEXT NOT NULL,
            qty_remaining INTEGER NOT NULL CHECK(qty_remaining >= 0),
            unit_cost INTEGER NOT NULL CHECK(unit_cost > 0),
            sequence INTEGER NOT NULL,
            classification TEXT NOT NULL CHECK(classification='SIMULATION_ONLY'),
            FOREIGN KEY(session_id) REFERENCES sessions(id),
            FOREIGN KEY(fill_id) REFERENCES fills(id)
        );
        CREATE TABLE IF NOT EXISTS matcher_cohorts (
            run_id INTEGER NOT NULL CHECK(run_id > 0),
            cohort_seq INTEGER NOT NULL CHECK(cohort_seq > 0),
            dataset_sha256 TEXT NOT NULL CHECK(length(dataset_sha256) = 64),
            receive_ms INTEGER NOT NULL CHECK(receive_ms >= 0),
            symbol TEXT NOT NULL,
            fills_committed INTEGER NOT NULL CHECK(fills_committed >= 0),
            classification TEXT NOT NULL CHECK(classification='SIMULATION_ONLY'),
            PRIMARY KEY (run_id, cohort_seq)
        );
        "#,
        )?;
        Ok(())
    }

    fn migrate_v1_to_v2(conn: &Connection) -> Result<()> {
        Self::add_column_if_missing(conn, "simulation_accounts", "starting_capital", "INTEGER")?;
        Self::add_column_if_missing(conn, "simulation_accounts", "cash_balance", "INTEGER")?;
        Self::add_column_if_missing(conn, "simulation_accounts", "realized_pnl", "INTEGER")?;
        Self::add_column_if_missing(conn, "simulation_accounts", "cumulative_fees", "INTEGER")?;
        Self::add_column_if_missing(conn, "simulation_accounts", "reserved_funds", "INTEGER")?;
        Self::add_column_if_missing(conn, "orders", "side", "TEXT")?;
        Self::add_column_if_missing(conn, "orders", "idempotency_key", "TEXT")?;
        Self::add_column_if_missing(conn, "orders", "filled_qty", "INTEGER")?;
        Self::add_column_if_missing(conn, "orders", "reserved_amount", "INTEGER")?;
        Self::add_column_if_missing(conn, "orders", "created_at_ns", "INTEGER")?;
        Self::add_column_if_missing(conn, "orders", "updated_at_ns", "INTEGER")?;
        Self::add_column_if_missing(conn, "fills", "side", "TEXT")?;
        Self::add_column_if_missing(conn, "fills", "fee_amount", "INTEGER")?;
        Self::add_column_if_missing(conn, "fills", "cumulative_qty", "INTEGER")?;
        Self::add_column_if_missing(conn, "ledger_entries", "fee_amount", "INTEGER")?;
        Self::add_column_if_missing(conn, "ledger_entries", "cash_delta", "INTEGER")?;
        Self::add_column_if_missing(conn, "ledger_entries", "realized_pnl_delta", "INTEGER")?;
        Self::add_column_if_missing(conn, "ledger_entries", "entry_kind", "TEXT")?;
        Self::add_column_if_missing(conn, "idempotency_keys", "order_id", "INTEGER")?;
        Self::add_column_if_missing(conn, "idempotency_keys", "decision", "TEXT")?;
        Self::create_aux_tables(conn)?;
        Ok(())
    }

    fn create_schema_v2(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            r#"
        CREATE TABLE IF NOT EXISTS simulation_accounts (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            classification TEXT NOT NULL CHECK(classification='SIMULATION_ONLY'),
            starting_capital INTEGER,
            cash_balance INTEGER,
            realized_pnl INTEGER,
            cumulative_fees INTEGER,
            reserved_funds INTEGER
        );
        CREATE TABLE IF NOT EXISTS sessions (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            account_id INTEGER,
            classification TEXT NOT NULL CHECK(classification='SIMULATION_ONLY'),
            FOREIGN KEY(account_id) REFERENCES simulation_accounts(id)
        );
        CREATE TABLE IF NOT EXISTS orders (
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
            FOREIGN KEY(session_id) REFERENCES sessions(id)
        );
        CREATE TABLE IF NOT EXISTS fills (
            id INTEGER PRIMARY KEY,
            order_id INTEGER NOT NULL,
            qty INTEGER NOT NULL CHECK(qty >= 0),
            price INTEGER NOT NULL CHECK(price > 0),
            classification TEXT NOT NULL CHECK(classification='SIMULATION_ONLY'),
            side TEXT,
            fee_amount INTEGER,
            cumulative_qty INTEGER,
            FOREIGN KEY(order_id) REFERENCES orders(id)
        );
        CREATE TABLE IF NOT EXISTS positions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id INTEGER NOT NULL,
            symbol TEXT NOT NULL,
            qty INTEGER NOT NULL,
            classification TEXT NOT NULL CHECK(classification='SIMULATION_ONLY'),
            FOREIGN KEY(session_id) REFERENCES sessions(id)
        );
        CREATE TABLE IF NOT EXISTS ledger_entries (
            id INTEGER PRIMARY KEY,
            fill_id INTEGER NOT NULL UNIQUE,
            amount INTEGER NOT NULL,
            classification TEXT NOT NULL CHECK(classification='SIMULATION_ONLY'),
            fee_amount INTEGER,
            cash_delta INTEGER,
            realized_pnl_delta INTEGER,
            entry_kind TEXT,
            FOREIGN KEY(fill_id) REFERENCES fills(id)
        );
        CREATE TABLE IF NOT EXISTS risk_events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id INTEGER,
            description TEXT NOT NULL,
            classification TEXT NOT NULL CHECK(classification='SIMULATION_ONLY'),
            FOREIGN KEY(session_id) REFERENCES sessions(id)
        );
        CREATE TABLE IF NOT EXISTS emergency_lock (
            id INTEGER PRIMARY KEY CHECK(id=1),
            locked INTEGER NOT NULL CHECK(locked IN (0,1)),
            reason TEXT,
            classification TEXT NOT NULL CHECK(classification='SIMULATION_ONLY')
        );
        CREATE TABLE IF NOT EXISTS audit_events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            event_type TEXT NOT NULL,
            payload TEXT NOT NULL,
            classification TEXT NOT NULL CHECK(classification='SIMULATION_ONLY')
        );
        CREATE TABLE IF NOT EXISTS idempotency_keys (
            scope TEXT NOT NULL,
            key TEXT NOT NULL,
            order_id INTEGER,
            decision TEXT,
            PRIMARY KEY(scope, key)
        );
        "#,
        )?;
        Self::create_aux_tables(conn)?;
        Ok(())
    }

    pub fn record_session(&mut self, s: SessionRecord) -> Result<()> {
        if s.id == 0 || s.id > i64::MAX as u64 {
            return Err(JournalError::Constraint(format!(
                "session_id {} outside positive i64 SQLite identity domain",
                s.id
            )));
        }
        if let Some(acct) = s.account_id {
            if acct == 0 || acct > i64::MAX as u64 {
                return Err(JournalError::Constraint(format!(
                    "account_id {} outside positive i64 SQLite identity domain",
                    acct
                )));
            }
        }
        let existing: Option<(String, Option<i64>)> = self
            .conn
            .query_row(
                "SELECT name, account_id FROM sessions WHERE id=?1",
                params![s.id as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        if let Some((name, acct)) = existing {
            if name != s.name || acct != s.account_id.map(|v| v as i64) {
                return Err(JournalError::Constraint(
                    "session identity mismatch on reopen".into(),
                ));
            }
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO sessions (id, name, account_id, classification) VALUES (?1,?2,?3,'SIMULATION_ONLY')",
            params![s.id as i64, s.name, s.account_id.map(|v| v as i64)],
        )?;
        Ok(())
    }

    pub fn record_account(&mut self, a: &AccountRecord) -> Result<()> {
        if a.id == 0 || a.id > i64::MAX as u64 {
            return Err(JournalError::Constraint(format!(
                "account_id {} outside positive i64 SQLite identity domain",
                a.id
            )));
        }
        let existing: Option<i64> = self
            .conn
            .query_row("SELECT id FROM simulation_accounts LIMIT 1", [], |r| {
                r.get(0)
            })
            .ok();
        if let Some(id) = existing {
            if id != a.id as i64 {
                return Err(JournalError::Constraint(format!(
                    "database already bound to simulation account {}",
                    id
                )));
            }
            let cur = self.load_account()?.ok_or(JournalError::NotFound)?;
            if cur.starting_capital != a.starting_capital {
                return Err(JournalError::Constraint(
                    "starting capital mismatch for existing account".into(),
                ));
            }
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO simulation_accounts (id, name, classification, starting_capital, cash_balance, realized_pnl, cumulative_fees, reserved_funds) VALUES (?1,?2,'SIMULATION_ONLY',?3,?4,?5,?6,?7)",
            params![a.id as i64, a.name, a.starting_capital, a.cash_balance, a.realized_pnl, a.cumulative_fees, a.reserved_funds],
        )?;
        Ok(())
    }

    pub fn load_account(&self) -> Result<Option<AccountRecord>> {
        let row = self.conn.query_row(
            "SELECT id, name, starting_capital, cash_balance, realized_pnl, cumulative_fees, reserved_funds FROM simulation_accounts LIMIT 1",
            [], |r| Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<i64>>(6)?,
            )));
        match row {
            Ok((id, name, sc, cash, real, fees, reserved)) => {
                if id <= 0 {
                    return Err(JournalError::Constraint(format!(
                        "persisted account_id {} outside positive i64 SQLite identity domain",
                        id
                    )));
                }
                Ok(Some(AccountRecord {
                id: id as u64,
                name,
                starting_capital: sc.ok_or_else(|| {
                    JournalError::Constraint("account starting_capital missing (legacy v1)".into())
                })?,
                cash_balance: cash.ok_or_else(|| {
                    JournalError::Constraint("account cash_balance missing (legacy v1)".into())
                })?,
                realized_pnl: real.ok_or_else(|| {
                    JournalError::Constraint("account realized_pnl missing (legacy v1)".into())
                })?,
                cumulative_fees: fees.ok_or_else(|| {
                    JournalError::Constraint("account cumulative_fees missing (legacy v1)".into())
                })?,
                reserved_funds: reserved.ok_or_else(|| {
                    JournalError::Constraint("account reserved_funds missing (legacy v1)".into())
                })?,
                }))
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn apply_account_snapshot_tx(tx: &rusqlite::Transaction, snap: &AccountSnapshot) -> Result<()> {
        let n = tx
            .prepare_cached(
                "UPDATE simulation_accounts SET cash_balance=?2, realized_pnl=?3, cumulative_fees=?4, reserved_funds=?5 WHERE id=?1",
            )?
            .execute(params![sql_id(snap.account_id)?, snap.cash_balance, snap.realized_pnl, snap.cumulative_fees, snap.reserved_funds])?;
        if n == 0 {
            return Err(JournalError::NotFound);
        }
        Ok(())
    }

    pub fn save_account_snapshot(&mut self, snap: &AccountSnapshot) -> Result<()> {
        let tx = self.conn.transaction()?;
        Self::apply_account_snapshot_tx(&tx, snap)?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_order(&mut self, o: OrderRecord) -> Result<()> {
        self.record_order_and_idempotency(&o, None, None)
    }

    pub fn record_order_and_idempotency(
        &mut self,
        o: &OrderRecord,
        idem: Option<&IdempotencyRecord>,
        snap: Option<&AccountSnapshot>,
    ) -> Result<()> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if o.status == "Accepted" && !o.reduce_only.unwrap_or(false) && Self::read_emergency_lock(&tx)? {
            return Err(JournalError::EmergencyLocked);
        }
        let (fee_policy, bound_fee_model_json) = match o.fee_policy {
            FeePolicyVersion::LegacyShare20V1 => {
                if o.bound_fee_model.is_some() {
                    return Err(JournalError::Constraint(
                        "legacy fee policy must not carry a bound fee model".into(),
                    ));
                }
                (0, None)
            }
            FeePolicyVersion::NseCashIntradayEstimate2026V1 => {
                if o.bound_fee_model.is_some() {
                    return Err(JournalError::Constraint(
                        "estimate fee policy must not carry a bound fee model".into(),
                    ));
                }
                (1, None)
            }
            FeePolicyVersion::BoundRulesV1 => {
                let model = o.bound_fee_model.as_ref().ok_or_else(|| {
                    JournalError::Constraint("bound rules v1 requires a bound fee model".into())
                })?;
                model.validate().map_err(|reason| {
                    JournalError::Constraint(format!(
                        "bound fee model failed validation: {reason:?}"
                    ))
                })?;
                let json = model.to_bounded_json().ok_or_else(|| {
                    JournalError::Constraint("bound fee model exceeded 64 KiB or serialization failed".into())
                })?;
                (2, Some(json))
            }
        };
        tx.prepare_cached(
            "INSERT INTO orders (id, session_id, symbol, qty, price, status, classification, side, idempotency_key, filled_qty, reserved_amount, created_at_ns, updated_at_ns, reduce_only, fee_policy, bound_fee_model_json) VALUES (?1,?2,?3,?4,?5,?6,'SIMULATION_ONLY',?7,?8,?9,?10,?11,?12,?13,?14,?15)",
        )?
        .execute(params![sql_id(o.id)?, sql_id(o.session_id)?, o.symbol, o.qty, o.price, o.status, o.side, o.idempotency_key, o.filled_qty, o.reserved_amount, o.created_at_ns, o.updated_at_ns, i64::from(o.reduce_only.unwrap_or(false)), fee_policy, bound_fee_model_json])?;
        if let Some(rec) = idem {
            tx.prepare_cached(
                "INSERT INTO idempotency_keys (scope, key, order_id, decision) VALUES (?1,?2,?3,?4)",
            )?
            .execute(params![rec.scope, rec.key, rec.order_id.map(sql_id).transpose()?, rec.decision])?;
        }
        if let Some(s) = snap {
            Self::apply_account_snapshot_tx(&tx, s)?;
            Self::apply_risk_reservation_tx(&tx, o.id, s.reserved_funds)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn record_idempotency(&mut self, rec: &IdempotencyRecord) -> Result<()> {
        let order_id = rec.order_id.map(sql_id).transpose()?;
        let existing: Option<(Option<i64>, Option<String>)> = self
            .conn
            .query_row(
                "SELECT order_id, decision FROM idempotency_keys WHERE scope=?1 AND key=?2",
                params![rec.scope, rec.key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((oid, dec)) = existing {
            if oid != order_id || dec.as_deref() != Some(rec.decision.as_str()) {
                return Err(JournalError::Constraint(
                    "idempotency record mismatch".into(),
                ));
            }
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO idempotency_keys (scope, key, order_id, decision) VALUES (?1,?2,?3,?4)",
            params![
                rec.scope,
                rec.key,
                order_id,
                rec.decision
            ],
        )?;
        Ok(())
    }

    pub fn load_idempotency(&self) -> Result<Vec<IdempotencyRecord>> {
        let mut stmt = self
            .conn
            .prepare("SELECT scope, key, order_id, decision FROM idempotency_keys")?;
        let rows = stmt.query_map([], |r| {
            Ok(IdempotencyRecord {
                scope: r.get(0)?,
                key: r.get(1)?,
                order_id: r.get::<_, Option<i64>>(2)?.map(checked_read_id).transpose()?,
                decision: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    fn apply_order_update_tx(tx: &rusqlite::Transaction, u: &OrderStateUpdate) -> Result<()> {
        let n = tx
            .prepare_cached(
                "UPDATE orders SET status=?2, filled_qty=?3, reserved_amount=?4, updated_at_ns=?5 WHERE id=?1",
            )?
            .execute(params![sql_id(u.order_id)?, u.status, u.filled_qty, u.reserved_amount, u.updated_at_ns])?;
        if n == 0 {
            return Err(JournalError::NotFound);
        }
        Ok(())
    }

    pub fn update_order_state(&mut self, u: &OrderStateUpdate) -> Result<()> {
        let tx = self.conn.transaction()?;
        Self::apply_order_update_tx(&tx, u)?;
        tx.commit()?;
        Ok(())
    }

    pub fn update_order_state_and_account(
        &mut self,
        u: &OrderStateUpdate,
        snap: &AccountSnapshot,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        Self::apply_order_update_tx(&tx, u)?;
        Self::apply_account_snapshot_tx(&tx, snap)?;
        Self::apply_risk_reservation_tx(&tx, u.order_id, snap.reserved_funds)?;
        tx.commit()?;
        Ok(())
    }

    fn apply_risk_reservation_tx(tx: &rusqlite::Transaction, order_id: u64, reserved: i64) -> Result<()> {
        tx.prepare_cached(
            "UPDATE risk_state SET reserved_funds=?2
             WHERE session_id=(SELECT session_id FROM orders WHERE id=?1)",
        )?
        .execute(params![sql_id(order_id)?, reserved])?;
        Ok(())
    }

    fn apply_fill_tx(
        tx: &rusqlite::Transaction,
        fill: &FillRecord,
        ledger: &LedgerEntry,
    ) -> Result<()> {
        let exists: i64 = tx
            .prepare_cached("SELECT COUNT(*) FROM fills WHERE id=?1")?
            .query_row(params![sql_id(fill.id.0)?], |r| r.get(0))?;
        if exists > 0 {
            return Err(JournalError::Duplicate(fill.id.0));
        }
        let (policy, bound_json): (i64, Option<String>) = tx
            .prepare_cached(
                "SELECT fee_policy, bound_fee_model_json FROM orders WHERE id=?1",
            )?
            .query_row(params![sql_id(fill.order_id)?], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let bound_model: Option<BoundFeeModel> = match bound_json {
            Some(json) => Some(BoundFeeModel::from_bounded_json(&json).ok_or_else(|| {
                JournalError::Constraint("invalid bound fee model".into())
            })?),
            None => None,
        };
        if let Some(ref components) = fill.fee_components {
            let total = components.total().map(|fee| fee.0);
            if total.is_none() || total != fill.fee_amount || total != ledger.fee_amount {
                return Err(JournalError::Constraint("fill fee components do not reconcile".into()));
            }
            if let Some(model) = &bound_model {
                if components.rule_components.is_empty() {
                    return Err(JournalError::Constraint("missing provenance".into()));
                }
                for c in &components.rule_components {
                    if !model.rules.iter().any(|r| r.rule_id == c.rule_id && r.charge_type == c.charge_type) {
                        return Err(JournalError::Constraint("mismatched rule_id".into()));
                    }
                }
            }
        } else if policy != 0 {
            return Err(JournalError::Constraint("versioned fill is missing fee components".into()));
        }
        if bound_model.is_some() && fill.fee_components.is_none() {
            return Err(JournalError::Constraint("missing provenance".into()));
        }
        let components = fill.fee_components.as_ref().map(serde_json::to_string).transpose()?;
        tx.prepare_cached(
            "INSERT INTO fills (id, order_id, qty, price, classification, side, fee_amount, cumulative_qty, fee_components) VALUES (?1,?2,?3,?4,'SIMULATION_ONLY',?5,?6,?7,?8)",
        )?
        .execute(params![sql_id(fill.id.0)?, sql_id(fill.order_id)?, fill.qty, fill.price, fill.side, fill.fee_amount, fill.cumulative_qty, components])?;
        tx.prepare_cached(
            "INSERT INTO ledger_entries (id, fill_id, amount, classification, fee_amount, cash_delta, realized_pnl_delta, entry_kind) VALUES (?1,?2,?3,'SIMULATION_ONLY',?4,?5,?6,?7)",
        )?
        .execute(params![sql_id(ledger.id)?, sql_id(fill.id.0)?, ledger.amount, ledger.fee_amount, ledger.cash_delta, ledger.realized_pnl_delta, ledger.entry_kind])?;
        Ok(())
    }

    pub fn record_fill_and_ledger(&mut self, fill: FillRecord, ledger: LedgerEntry) -> Result<()> {
        let tx = self.conn.transaction()?;
        Self::apply_fill_tx(&tx, &fill, &ledger)?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_fill_and_ledger_and_update_order(
        &mut self,
        fill: &FillRecord,
        ledger: &LedgerEntry,
        upd: &OrderStateUpdate,
        snap: &AccountSnapshot,
        lots_symbol: &str,
        lots_for_symbol: &[LotRecord],
        risk: Option<&RiskStateRecord>,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        Self::apply_fill_txn_body(&tx, fill, ledger, upd, snap, lots_symbol, lots_for_symbol, risk)?;
        tx.commit()?;
        Ok(())
    }

    /// Shared transaction body for fill+ledger+order+account+lots.
    /// Used by both the normal path and the test-barrier path.
    fn apply_fill_txn_body(
        tx: &rusqlite::Transaction,
        fill: &FillRecord,
        ledger: &LedgerEntry,
        upd: &OrderStateUpdate,
        snap: &AccountSnapshot,
        lots_symbol: &str,
        lots_for_symbol: &[LotRecord],
        risk: Option<&RiskStateRecord>,
    ) -> Result<()> {
        Self::apply_fill_tx(tx, fill, ledger)?;
        Self::apply_order_update_tx(tx, upd)?;
        Self::apply_account_snapshot_tx(tx, snap)?;
        tx.prepare_cached(
            "DELETE FROM position_lots WHERE symbol=?1 AND account_id=?2",
        )?
        .execute(params![lots_symbol, sql_id(snap.account_id)?])?;
        let mut insert_lot = tx.prepare_cached(
            "INSERT INTO position_lots (fill_id, session_id, account_id, symbol, qty_remaining, unit_cost, sequence, extra_cost_qty, classification) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'SIMULATION_ONLY')",
        )?;
        for lot in lots_for_symbol {
            if lot.qty_remaining > 0 {
                insert_lot.execute(params![sql_id(lot.fill_id)?, sql_id(lot.session_id)?, sql_id(lot.account_id)?, lot.symbol, lot.qty_remaining, lot.unit_cost, lot.sequence, lot.extra_cost_qty])?;
            }
        }
        if let Some(r) = risk {
            Self::apply_risk_state_tx(tx, r)?;
        }
        Ok(())
    }

    pub fn load_matcher_cohorts(&self) -> Result<Vec<MatcherCohortRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT run_id, cohort_seq, dataset_sha256, receive_ms, symbol, fills_committed
             FROM matcher_cohorts
             ORDER BY run_id ASC, cohort_seq ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let run_id = sql_id_from(r, 0)?;
            let cohort_seq = sql_id_from(r, 1)?;
            let dataset_sha256: String = r.get(2)?;
            let receive_ms_i64: i64 = r.get(3)?;
            let receive_ms = u64::try_from(receive_ms_i64)
                .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(3, receive_ms_i64))?;
            let symbol: String = r.get(4)?;
            let fills_i64: i64 = r.get(5)?;
            let fills_committed = u64::try_from(fills_i64)
                .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(5, fills_i64))?;
            Ok(MatcherCohortRecord {
                run_id,
                cohort_seq,
                dataset_sha256,
                receive_ms,
                symbol,
                fills_committed,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn max_matcher_run_id(&self) -> Result<u64> {
        let max_id: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(run_id), 0) FROM matcher_cohorts",
            [],
            |r| r.get(0),
        )?;
        u64::try_from(max_id)
            .map_err(|_| JournalError::Constraint(format!("invalid max matcher run_id: {max_id}")))
    }

    /// Commit a replay cohort cursor together with all of its fills inside one
    /// IMMEDIATE SQLite transaction. Returns Ok(true) when newly committed or
    /// Ok(false) when an identical cursor is already durable.
    pub fn record_matcher_cohort_and_fills(
        &mut self,
        cohort: &MatcherCohortRecord,
        fills: &[CohortFillBundle<'_>],
    ) -> Result<bool> {
        let digest = cohort.dataset_sha256.to_ascii_lowercase();
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(JournalError::Constraint(
                "matcher cohort dataset_sha256 must be 64 hex characters".into(),
            ));
        }
        let fills_len = u64::try_from(fills.len())
            .map_err(|_| JournalError::Constraint("matcher cohort fill count overflow".into()))?;
        if cohort.fills_committed != fills_len {
            return Err(JournalError::Constraint(
                "matcher cohort fills_committed mismatch".into(),
            ));
        }
        let run_id_sql = sql_id(cohort.run_id)?;
        let seq_sql = sql_id(cohort.cohort_seq)?;
        let receive_ms_sql = i64::try_from(cohort.receive_ms)
            .map_err(|_| JournalError::Constraint("matcher cohort receive_ms overflow".into()))?;
        let fills_sql = i64::try_from(fills.len())
            .map_err(|_| JournalError::Constraint("matcher cohort fill count overflow".into()))?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(String, i64, String)> = tx
            .prepare_cached(
                "SELECT dataset_sha256, receive_ms, symbol FROM matcher_cohorts WHERE run_id=?1 AND cohort_seq=?2",
            )?
            .query_row(params![run_id_sql, seq_sql], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        if let Some((ex_sha, ex_receive_ms, ex_symbol)) = existing {
            if ex_sha.eq_ignore_ascii_case(&digest)
                && ex_receive_ms == receive_ms_sql
                && ex_symbol == cohort.symbol
            {
                return Ok(false);
            }
            return Err(JournalError::Constraint(
                "matcher cohort identity mismatch".into(),
            ));
        }
        let max_seq: i64 = tx
            .prepare_cached(
                "SELECT COALESCE(MAX(cohort_seq), 0) FROM matcher_cohorts WHERE run_id=?1",
            )?
            .query_row(params![run_id_sql], |r| r.get(0))?;
        if seq_sql <= max_seq {
            return Err(JournalError::Constraint(
                "non-monotonic matcher cohort_seq".into(),
            ));
        }
        let emergency_locked = !fills.is_empty() && Self::read_emergency_lock(&tx)?;
        for b in fills {
            if emergency_locked {
                if b.fill.side.as_deref() != Some("Sell")
                    || b.fill.order_id != b.order_update.order_id
                    || b.fill.qty <= 0
                {
                    return Err(JournalError::EmergencyLocked);
                }
                // Read the current row in this transaction. Earlier fills in
                // the same cohort have already updated its running quantity.
                let order: Option<(i64, i64)> = tx.query_row(
                    "SELECT qty, COALESCE(filled_qty, 0) FROM orders
                     WHERE id=?1 AND side='Sell' AND reduce_only=1
                       AND status IN ('Accepted', 'PartiallyFilled')",
                    [sql_id(b.fill.order_id)?],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                ).optional()?;
                let Some((qty, previous)) = order else {
                    return Err(JournalError::EmergencyLocked);
                };
                let Some(next) = previous.checked_add(b.fill.qty).filter(|&next| {
                    previous >= 0 && next <= qty
                }) else {
                    return Err(JournalError::EmergencyLocked);
                };
                let expected_status = if next == qty { "Filled" } else { "PartiallyFilled" };
                if b.fill.cumulative_qty != Some(next)
                    || b.order_update.filled_qty != next
                    || b.order_update.status != expected_status
                {
                    return Err(JournalError::EmergencyLocked);
                }
            }
            Self::apply_fill_txn_body(
                &tx,
                b.fill,
                b.ledger,
                b.order_update,
                b.account,
                b.lots_symbol,
                b.lots_for_symbol,
                b.risk,
            )?;
        }
        tx.prepare_cached(
            "INSERT INTO matcher_cohorts (run_id, cohort_seq, dataset_sha256, receive_ms, symbol, fills_committed, classification)
             VALUES (?1,?2,?3,?4,?5,?6,'SIMULATION_ONLY')",
        )?
        .execute(params![run_id_sql, seq_sql, digest, receive_ms_sql, cohort.symbol, fills_sql])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn save_risk_state(&mut self, s: &RiskStateRecord) -> Result<()> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::apply_risk_state_tx(&tx, s)?;
        tx.commit()?;
        Ok(())
    }

    fn apply_risk_state_tx(tx: &rusqlite::Transaction, s: &RiskStateRecord) -> Result<()> {
        if s.emergency_locked {
            tx.prepare_cached(
                "UPDATE emergency_lock SET locked=1, reason='account protection' WHERE id=1 AND locked=0",
            )?
            .execute([])?;
        }
        let locked = s.emergency_locked || Self::read_emergency_lock(tx)?;
        tx.prepare_cached(
            "INSERT INTO risk_state (session_id, emergency_locked, daily_realized_pnl, realized_pnl, max_peak_equity, cash_balance, reserved_funds, cumulative_fees, max_cost_basis_equity, classification)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'SIMULATION_ONLY')
             ON CONFLICT(session_id) DO UPDATE SET
                 emergency_locked=MAX(risk_state.emergency_locked, excluded.emergency_locked),
                 daily_realized_pnl=excluded.daily_realized_pnl, realized_pnl=excluded.realized_pnl,
                 max_peak_equity=MAX(risk_state.max_peak_equity, excluded.max_peak_equity),
                 max_cost_basis_equity=MAX(risk_state.max_cost_basis_equity, excluded.max_cost_basis_equity),
                 cash_balance=excluded.cash_balance, reserved_funds=excluded.reserved_funds,
                 cumulative_fees=excluded.cumulative_fees",
        )?
        .execute(params![sql_id(s.session_id)?, i64::from(locked), s.daily_realized_pnl, s.realized_pnl, s.max_peak_equity, s.cash_balance, s.reserved_funds, s.cumulative_fees, s.max_cost_basis_equity])?;
        Ok(())
    }

    pub fn load_emergency_lock(&self) -> Result<bool> {
        Self::read_emergency_lock(&self.conn)
    }

    fn read_emergency_lock(conn: &Connection) -> Result<bool> {
        let locked: i64 = conn
            .prepare_cached("SELECT locked FROM emergency_lock WHERE id=1")?
            .query_row([], |r| r.get(0))?;
        Ok(locked != 0)
    }

    /// Latch emergency intent on an existing journal without opening an account writer.
    pub fn request_emergency_stop(db_path: &Path) -> Result<()> {
        reject_reparse_components(db_path)?;
        let file = File::open(db_path)?;
        ownership::require_single_link(&file)?;
        let canonical = std::fs::canonicalize(db_path)?;
        let mut conn = Connection::open_with_flags(canonical, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.query_row("SELECT MAX(version) FROM schema_meta", [], |r| r.get(0))?;
        if !(2..=SCHEMA_VERSION).contains(&version) {
            return Err(JournalError::BadSchema(version));
        }
        let updated = tx.execute(
            "UPDATE emergency_lock SET locked=1, reason=CASE WHEN locked=0 THEN 'external emergency request' ELSE reason END WHERE id=1",
            [],
        )?;
        if updated != 1 {
            return Err(JournalError::NotFound);
        }
        tx.commit()?;
        Ok(())
    }

    /// Clears the durable emergency latch after explicit operator authorization.
    /// Reconciliation is the caller's (OMS) responsibility; this records the
    /// reason and an audit event in one IMMEDIATE transaction. Never called
    /// automatically: no restart or strategy path may unlock.
    pub fn release_emergency_lock(&mut self, reason: &str) -> Result<()> {
        self.release_emergency_lock_if(reason, || true)
    }

    pub fn release_emergency_lock_if(
        &mut self,
        reason: &str,
        still_authorized: impl Fn() -> bool,
    ) -> Result<()> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE emergency_lock SET locked=0, reason=?1 WHERE id=1",
            params![reason],
        )?;
        // The latch is global; the per-session mirror only ratchets upward during
        // saves, so an authorized unlock must clear it in the same transaction or
        // recovery would re-latch from the stale mirror.
        tx.execute("UPDATE risk_state SET emergency_locked=0", [])?;
        tx.execute(
            "INSERT INTO audit_events (event_type, payload, classification) VALUES ('emergency_lock_released', ?1, 'SIMULATION_ONLY')",
            params![reason],
        )?;
        if !still_authorized() {
            return Err(JournalError::Constraint("unlock authorization expired".into()));
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_risk_state(&self, session_id: u64) -> Result<Option<RiskStateRecord>> {
        let row = self.conn.query_row(
            "SELECT session_id, emergency_locked, daily_realized_pnl, realized_pnl, max_peak_equity, cash_balance, reserved_funds, cumulative_fees, max_cost_basis_equity FROM risk_state WHERE session_id=?1",
            params![sql_id(session_id)?], |r| Ok(RiskStateRecord {
                session_id: sql_id_from(r, 0)?,
                emergency_locked: r.get::<_, i64>(1)? != 0,
                daily_realized_pnl: r.get(2)?,
                realized_pnl: r.get(3)?,
                max_peak_equity: r.get(4)?,
                cash_balance: r.get(5)?,
                reserved_funds: r.get(6)?,
                cumulative_fees: r.get(7)?,
                max_cost_basis_equity: r.get(8)?,
            }));
        match row {
            Ok(v) => Ok(Some(v)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn record_audit(&mut self, event_type: &str, payload: &str) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO audit_events (event_type, payload, classification) VALUES (?1,?2,'SIMULATION_ONLY')",
            )?
            .execute(params![event_type, payload])?;
        Ok(())
    }

    pub fn load_audit_events(&self, limit: usize) -> Result<Vec<AuditEventRecord>> {
        let bounded = (limit.max(1) as i64).min(i64::MAX / 2).max(1);
        let mut stmt = self.conn.prepare("SELECT id, event_type, payload, classification FROM audit_events ORDER BY id DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![bounded as i64], |r| {
            Ok(AuditEventRecord {
                id: r.get(0)?,
                event_type: r.get(1)?,
                payload: r.get(2)?,
                classification: r.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        out.reverse();
        Ok(out)
    }

    pub fn load_lots(&self) -> Result<Vec<LotRecord>> {
        let mut stmt = self.conn.prepare("SELECT fill_id, session_id, account_id, symbol, qty_remaining, unit_cost, sequence, extra_cost_qty FROM position_lots ORDER BY sequence")?;
        let rows = stmt.query_map([], |r| {
            Ok(LotRecord {
                fill_id: sql_id_from(r, 0)?,
                session_id: sql_id_from(r, 1)?,
                account_id: sql_id_from(r, 2)?,
                symbol: r.get(3)?,
                qty_remaining: r.get(4)?,
                unit_cost: r.get(5)?,
                sequence: r.get(6)?,
                extra_cost_qty: r.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn load_sessions(&self) -> Result<Vec<SessionRecord>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name, account_id FROM sessions")?;
        let rows = stmt.query_map([], |r| {
            Ok(SessionRecord {
                id: sql_id_from(r, 0)?,
                name: r.get(1)?,
                account_id: r.get::<_, Option<i64>>(2)?.map(checked_read_id).transpose()?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }
    pub const ORDER_SELECT_COLUMNS: &'static str =
        "id, session_id, symbol, qty, price, status, side, idempotency_key, filled_qty, reserved_amount, created_at_ns, updated_at_ns, reduce_only, fee_policy, bound_fee_model_json";

    pub fn load_orders_page(&self, before_id: Option<u64>, limit: usize) -> Result<Vec<OrderRecord>> {
        const MAX_ORDERS_PAGE_LIMIT: usize = 200;
        let bounded = limit.clamp(1, MAX_ORDERS_PAGE_LIMIT);
        let sql = match before_id {
            None => format!("SELECT {} FROM orders ORDER BY id DESC LIMIT ?1", Self::ORDER_SELECT_COLUMNS),
            Some(id) => {
                let _ = sql_id(id)?;
                format!("SELECT {} FROM orders WHERE id < ?2 ORDER BY id DESC LIMIT ?1", Self::ORDER_SELECT_COLUMNS)
            }
        };
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = match before_id {
            None => stmt.query_map(params![bounded as i64], Self::decode_order_row)?,
            Some(id) => stmt.query_map(params![bounded as i64, sql_id(id)?], Self::decode_order_row)?,
        };
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    fn decode_order_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<OrderRecord> {
        let bound_json: Option<String> = r.get::<_, Option<String>>(14)?;
        let bound_fee_model = match bound_json {
            Some(json) => Some(
                BoundFeeModel::from_bounded_json(&json).ok_or_else(|| {
                    rusqlite::Error::FromSqlConversionFailure(
                        14,
                        rusqlite::types::Type::Text,
                        Box::new(JournalError::Constraint(
                            "bound fee model JSON checksum/validate failure".into(),
                        )),
                    )
                })?,
            ),
            None => None,
        };
        let fee_policy = match r.get::<_, i64>(13)? {
            0 => FeePolicyVersion::LegacyShare20V1,
            1 => FeePolicyVersion::NseCashIntradayEstimate2026V1,
            2 => FeePolicyVersion::BoundRulesV1,
            version => return Err(rusqlite::Error::IntegralValueOutOfRange(13, version)),
        };
        if (fee_policy == FeePolicyVersion::BoundRulesV1 && bound_fee_model.is_none())
            || (fee_policy != FeePolicyVersion::BoundRulesV1 && bound_fee_model.is_some())
        {
            return Err(rusqlite::Error::IntegralValueOutOfRange(14, 0));
        }
        Ok(OrderRecord {
            id: sql_id_from(r, 0)?,
            session_id: sql_id_from(r, 1)?,
            symbol: r.get(2)?,
            qty: r.get(3)?,
            price: r.get(4)?,
            status: r.get(5)?,
            side: r.get(6)?,
            idempotency_key: r.get(7)?,
            filled_qty: r.get::<_, Option<i64>>(8)?.unwrap_or(0),
            reserved_amount: r.get::<_, Option<i64>>(9)?.unwrap_or(0),
            created_at_ns: r.get::<_, Option<i64>>(10)?.unwrap_or(0),
            updated_at_ns: r.get::<_, Option<i64>>(11)?.unwrap_or(0),
            reduce_only: r.get::<_, Option<i64>>(12)?.map(|v| v != 0),
            fee_policy,
            bound_fee_model,
        })
    }

    pub fn load_orders(&self) -> Result<Vec<OrderRecord>> {
        let mut stmt = self.conn.prepare("SELECT id, session_id, symbol, qty, price, status, side, idempotency_key, filled_qty, reserved_amount, created_at_ns, updated_at_ns, reduce_only, fee_policy, bound_fee_model_json FROM orders ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            let bound_json: Option<String> = r.get::<_, Option<String>>(14)?;
            let bound_fee_model = match bound_json {
                Some(json) => Some(
                    BoundFeeModel::from_bounded_json(&json).ok_or_else(|| {
                        rusqlite::Error::FromSqlConversionFailure(
                            14,
                            rusqlite::types::Type::Text,
                            Box::new(JournalError::Constraint(
                                "bound fee model JSON checksum/validate failure".into(),
                            )),
                        )
                    })?,
                ),
                None => None,
            };
            let fee_policy = match r.get::<_, i64>(13)? {
                0 => FeePolicyVersion::LegacyShare20V1,
                1 => FeePolicyVersion::NseCashIntradayEstimate2026V1,
                2 => FeePolicyVersion::BoundRulesV1,
                version => return Err(rusqlite::Error::IntegralValueOutOfRange(13, version)),
            };
            if (fee_policy == FeePolicyVersion::BoundRulesV1 && bound_fee_model.is_none())
                || (fee_policy != FeePolicyVersion::BoundRulesV1 && bound_fee_model.is_some())
            {
                return Err(rusqlite::Error::IntegralValueOutOfRange(14, 0));
            }
            Ok(OrderRecord {
                id: sql_id_from(r, 0)?,
                session_id: sql_id_from(r, 1)?,
                symbol: r.get(2)?,
                qty: r.get(3)?,
                price: r.get(4)?,
                status: r.get(5)?,
                side: r.get(6)?,
                idempotency_key: r.get(7)?,
                filled_qty: r.get::<_, Option<i64>>(8)?.unwrap_or(0),
                reserved_amount: r.get::<_, Option<i64>>(9)?.unwrap_or(0),
                created_at_ns: r.get::<_, Option<i64>>(10)?.unwrap_or(0),
                updated_at_ns: r.get::<_, Option<i64>>(11)?.unwrap_or(0),
                reduce_only: r.get::<_, Option<i64>>(12)?.map(|v| v != 0),
                fee_policy,
                bound_fee_model,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }
    pub fn load_fills(&self) -> Result<Vec<FillRecord>> {
        let mut stmt = self.conn.prepare("SELECT id, order_id, qty, price, side, fee_amount, cumulative_qty, fee_components FROM fills ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok(FillRecord {
                id: PersistentEventIdentity(sql_id_from(r, 0)?),
                order_id: sql_id_from(r, 1)?,
                qty: r.get(2)?,
                price: r.get(3)?,
                classification: "SIMULATION_ONLY".into(),
                side: r.get(4)?,
                fee_amount: r.get(5)?,
                cumulative_qty: r.get(6)?,
                fee_components: r.get::<_, Option<String>>(7)?
                    .map(|value| serde_json::from_str(&value))
                    .transpose()
                    .map_err(|error| rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(error)))?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }
    pub fn load_ledger(&self) -> Result<Vec<LedgerEntry>> {
        let mut stmt = self.conn.prepare("SELECT id, fill_id, amount, fee_amount, cash_delta, realized_pnl_delta, entry_kind FROM ledger_entries ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok(LedgerEntry {
                id: sql_id_from(r, 0)?,
                fill_id: sql_id_from(r, 1)?,
                amount: r.get(2)?,
                classification: "SIMULATION_ONLY".into(),
                fee_amount: r.get(3)?,
                cash_delta: r.get(4)?,
                realized_pnl_delta: r.get(5)?,
                entry_kind: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn import_legacy_jsonl(&mut self, legacy_path: impl AsRef<Path>) -> Result<usize> {
        let p = legacy_path.as_ref();
        if !p.exists() {
            return Ok(0);
        }
        let f = File::open(p)?;
        let mut seen: HashSet<u64> = self.load_fills()?.iter().map(|x| x.id.0).collect();
        let mut count = 0usize;
        for line in BufReader::new(f).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(crate::JournalEntry::Fill(fill)) =
                serde_json::from_str::<crate::JournalEntry>(&line)
            {
                if seen.contains(&fill.id.0) {
                    continue;
                }
                let order_exists: i64 = self
                    .conn
                    .query_row(
                        "SELECT COUNT(*) FROM orders WHERE id=?1",
                        params![sql_id(fill.order_id)?],
                        |r| r.get(0),
                    )?;
                if order_exists == 0 {
                    continue;
                }
                self.conn.execute("INSERT INTO fills (id, order_id, qty, price, classification) VALUES (?1,?2,?3,?4,'SIMULATION_ONLY')",
                    params![sql_id(fill.id.0)?, sql_id(fill.order_id)?, fill.qty, fill.price])?;
                seen.insert(fill.id.0);
                CTR.fetch_max(fill.id.0 + 1, Ordering::Relaxed);
                count += 1;
            }
        }
        Ok(count)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum JournalEntry {
    Session(SessionRecord),
    Order(OrderRecord),
    Fill(FillRecord),
    Ledger(LedgerEntry),
}

pub fn ledger_delta(price: i64, qty: i64) -> Option<Money> {
    Money(price).checked_mul_i64(qty)
}

#[cfg(feature = "test-utils")]
pub mod test_failure_injection {
    use super::*;
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, Ordering};

    static FAIL_AT_FILL_TX: AtomicBool = AtomicBool::new(false);
    static FAIL_AT_ORDER_TX: AtomicBool = AtomicBool::new(false);
    static FAIL_AT_ORDER_UPDATE_TX: AtomicBool = AtomicBool::new(false);
    thread_local! {
        static FAIL_AT_FILL_TX_LOCAL: RefCell<bool> = RefCell::new(false);
        static FAIL_AT_ORDER_TX_LOCAL: RefCell<bool> = RefCell::new(false);
        static FAIL_AT_ORDER_UPDATE_TX_LOCAL: RefCell<bool> = RefCell::new(false);
    }

    pub fn set_fail_at_fill_tx(fail: bool) {
        FAIL_AT_FILL_TX.store(fail, Ordering::Relaxed);
        FAIL_AT_FILL_TX_LOCAL.with(|f| *f.borrow_mut() = fail);
    }

    pub fn set_fail_at_order_tx(fail: bool) {
        FAIL_AT_ORDER_TX.store(fail, Ordering::Relaxed);
        FAIL_AT_ORDER_TX_LOCAL.with(|f| *f.borrow_mut() = fail);
    }

    pub fn set_fail_at_order_update_tx(fail: bool) {
        FAIL_AT_ORDER_UPDATE_TX.store(fail, Ordering::Relaxed);
        FAIL_AT_ORDER_UPDATE_TX_LOCAL.with(|f| *f.borrow_mut() = fail);
    }

    pub fn clear_all_failures() {
        FAIL_AT_FILL_TX.store(false, Ordering::Relaxed);
        FAIL_AT_ORDER_TX.store(false, Ordering::Relaxed);
        FAIL_AT_ORDER_UPDATE_TX.store(false, Ordering::Relaxed);
        FAIL_AT_FILL_TX_LOCAL.with(|f| *f.borrow_mut() = false);
        FAIL_AT_ORDER_TX_LOCAL.with(|f| *f.borrow_mut() = false);
        FAIL_AT_ORDER_UPDATE_TX_LOCAL.with(|f| *f.borrow_mut() = false);
    }

    fn should_fail_fill_tx() -> bool {
        FAIL_AT_FILL_TX.load(Ordering::Relaxed) || FAIL_AT_FILL_TX_LOCAL.with(|f| *f.borrow())
    }

    fn should_fail_order_tx() -> bool {
        FAIL_AT_ORDER_TX.load(Ordering::Relaxed) || FAIL_AT_ORDER_TX_LOCAL.with(|f| *f.borrow())
    }

    fn should_fail_order_update_tx() -> bool {
        FAIL_AT_ORDER_UPDATE_TX.load(Ordering::Relaxed) || FAIL_AT_ORDER_UPDATE_TX_LOCAL.with(|f| *f.borrow())
    }

    pub trait EventJournalExt {
        fn record_fill_and_ledger_and_update_order_with_fail(
            &mut self,
            fill: &FillRecord,
            ledger: &LedgerEntry,
            upd: &OrderStateUpdate,
            snap: &AccountSnapshot,
            lots_symbol: &str,
            lots_for_symbol: &[LotRecord],
            risk: Option<&RiskStateRecord>,
        ) -> Result<()>;

        fn record_order_and_idempotency_with_fail(
            &mut self,
            o: &OrderRecord,
            idem: Option<&IdempotencyRecord>,
            snap: Option<&AccountSnapshot>,
        ) -> Result<()>;

        fn update_order_state_and_account_with_fail(
            &mut self,
            upd: &OrderStateUpdate,
            snap: &AccountSnapshot,
        ) -> Result<()>;
    }

    impl EventJournalExt for EventJournal {
        fn record_fill_and_ledger_and_update_order_with_fail(
            &mut self,
            fill: &FillRecord,
            ledger: &LedgerEntry,
            upd: &OrderStateUpdate,
            snap: &AccountSnapshot,
            lots_symbol: &str,
            lots_for_symbol: &[LotRecord],
            risk: Option<&RiskStateRecord>,
        ) -> Result<()> {
            if should_fail_fill_tx() {
                return Err(JournalError::Constraint(
                    "injected failure at fill transaction".into(),
                ));
            }
            self.record_fill_and_ledger_and_update_order(
                fill,
                ledger,
                upd,
                snap,
                lots_symbol,
                lots_for_symbol,
                risk,
            )
        }

        fn record_order_and_idempotency_with_fail(
            &mut self,
            o: &OrderRecord,
            idem: Option<&IdempotencyRecord>,
            snap: Option<&AccountSnapshot>,
        ) -> Result<()> {
            if should_fail_order_tx() {
                return Err(JournalError::Constraint(
                    "injected failure at order transaction".into(),
                ));
            }
            self.record_order_and_idempotency(o, idem, snap)
        }

        fn update_order_state_and_account_with_fail(
            &mut self,
            upd: &OrderStateUpdate,
            snap: &AccountSnapshot,
        ) -> Result<()> {
            if should_fail_order_update_tx() {
                return Err(JournalError::Constraint(
                    "injected failure at order update transaction".into(),
                ));
            }
            self.update_order_state_and_account(upd, snap)
        }
    }
}

#[cfg(feature = "test-barrier")]
pub mod test_barrier {
    use super::*;
    use std::io::{self, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    static BARRIER_ENABLED: AtomicBool = AtomicBool::new(false);

    /// Barrier wait deadline in seconds. The parent-side test enforces its own
    /// bounded timeout; this is the child-side backstop.
    const BARRIER_TIMEOUT_SECS: u64 = 30;

    pub fn enable_barrier() {
        BARRIER_ENABLED.store(true, Ordering::Relaxed);
    }

    pub fn disable_barrier() {
        BARRIER_ENABLED.store(false, Ordering::Relaxed);
    }

    fn is_barrier_enabled() -> bool {
        BARRIER_ENABLED.load(Ordering::Relaxed)
    }

    /// Executes the shared production fill transaction body (`apply_fill_txn_body`)
    /// and pauses at the barrier point (after all writes, before commit) if the
    /// `test-barrier` feature is enabled. This is the single production txn/commit
    /// path, gated behind an explicit opt-in feature; it is not a separate code path.
    ///
    /// Barrier protocol:
    /// - Enabled: prints "BARRIER_READY", flushes stdout, blocks on stdin.
    ///   - "COMMIT\n" -> commits the production transaction, returns Ok.
    ///   - EOF / read error (parent terminated or pipe closed) -> rollback, explicit Err.
    ///   - any other input -> rollback, explicit Err.
    ///   - deadline exceeded -> rollback, explicit Err.
    /// - Disabled: normal commit, returns Ok.
    pub fn execute_fill_txn_with_barrier(
        journal: &mut EventJournal,
        fill: &FillRecord,
        ledger: &LedgerEntry,
        upd: &OrderStateUpdate,
        snap: &AccountSnapshot,
        lots_symbol: &str,
        lots_for_symbol: &[LotRecord],
        risk: Option<&RiskStateRecord>,
    ) -> Result<()> {
        let tx = journal.conn.transaction()?;
        EventJournal::apply_fill_txn_body(&tx, fill, ledger, upd, snap, lots_symbol, lots_for_symbol, risk)?;

        if is_barrier_enabled() {
            println!("BARRIER_READY");
            io::stdout().flush()?;
            let (signal_tx, signal_rx) = mpsc::sync_channel(1);
            std::thread::spawn(move || {
                let mut line = String::new();
                let received = io::stdin().read_line(&mut line).map(|len| (len, line));
                let _ = signal_tx.send(received);
            });
            match signal_rx.recv_timeout(Duration::from_secs(BARRIER_TIMEOUT_SECS)) {
                Ok(Ok((len, line))) if len > 0 && line.trim() == "COMMIT" => {}
                Ok(Ok((len, line))) if len > 0 => {
                    return Err(JournalError::BarrierInvalidInput(line.trim().to_owned()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(JournalError::BarrierTimeout(BARRIER_TIMEOUT_SECS));
                }
                _ => return Err(JournalError::BarrierEof),
            }
        }
        tx.commit()?;
        // Optional post-commit barrier: the transaction is already durable, so
        // the parent can terminate this process before derived state is
        // synchronized and verify exactly-once recovery from the journal.
        if is_barrier_enabled() && std::env::var("TIDE_BARRIER_POST_COMMIT").is_ok() {
            println!("BARRIER_POST_COMMIT");
            io::stdout().flush()?;
            let (signal_tx, signal_rx) = mpsc::sync_channel(1);
            std::thread::spawn(move || {
                let mut line = String::new();
                let received = io::stdin().read_line(&mut line).map(|len| (len, line));
                let _ = signal_tx.send(received);
            });
            // EOF, timeout or any directive: the commit already happened, so
            // returning normally is the only honest outcome.
            let _ = signal_rx.recv_timeout(Duration::from_secs(BARRIER_TIMEOUT_SECS));
        }
        Ok(())
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::fees::{
        AssessmentUnit, ChargeBasis, ChargeExchange, ChargeRuleRegistry, ChargeSegment,
        ChargeSideScope, ExactRate, FeeEvidenceLabel, FeeResolutionContext, InstrumentClass,
        RuleFeeComponent, RoundingMethod, VersionedChargeRule,
    };
    use core_types::rules::EffectiveDate;
    use core_types::Side;
    use std::path::PathBuf;

    fn tmpdb() -> PathBuf {
        let unique = format!(
            "ej-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        std::env::temp_dir().join(unique).join("j.jsonl")
    }
    fn cleanup(p: &Path) {
        if let Some(parent) = p.parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }
    fn bound_fee_model_fixture() -> BoundFeeModel {
        let date = EffectiveDate::new(2026, 1, 1).expect("valid test date");
        let rule = VersionedChargeRule {
            rule_id: "brokerage".to_owned(),
            charge_type: "BROKERAGE".to_owned(),
            exchange: ChargeExchange::Nse,
            segment: ChargeSegment::EquityCash,
            instrument_class: InstrumentClass::EquityIntraday,
            side: ChargeSideScope::BothSides,
            effective_from: date,
            effective_to: None,
            basis: ChargeBasis::TurnoverPaise,
            exact_rate: ExactRate {
                numerator: 10,
                denominator: 1_000_000,
            },
            exclusions: Vec::new(),
            assessment_unit: AssessmentUnit::Order,
            rounding_quantum_paise: 1,
            rounding_method: RoundingMethod::HalfUp,
            source: "test-source".to_owned(),
            source_sha256: "a".repeat(64),
            verified: true,
        };
        let mut registry = ChargeRuleRegistry::new();
        registry.register(rule);
        let context = FeeResolutionContext {
            exchange: ChargeExchange::Nse,
            segment: ChargeSegment::EquityCash,
            instrument_class: InstrumentClass::EquityIntraday,
            side: Side::Buy,
            trade_date: date,
            instrument_groups: Vec::new(),
            required_charge_types: vec!["BROKERAGE".to_owned()],
            source_sha256: "b".repeat(64),
            evidence_label: FeeEvidenceLabel::SyntheticTestOnly,
        };
        registry
            .resolve_bound_fee_model(&context)
            .expect("valid synthetic bound fee model")
    }
    fn v8_fixture() -> PathBuf {
        let p = tmpdb();
        let mut j = EventJournal::open(&p).unwrap();
        j.record_account(&AccountRecord {
            id: 1,
            name: "fixture".into(),
            starting_capital: 1_000_000,
            cash_balance: 1_000_000,
            realized_pnl: 0,
            cumulative_fees: 0,
            reserved_funds: 0,
        })
        .unwrap();
        j.record_session(SessionRecord {
            id: 1,
            name: "paper".into(),
            account_id: Some(1),
        })
        .unwrap();
        j.record_order_and_idempotency(
            &OrderRecord {
                id: 1,
                session_id: 1,
                symbol: "TCS".into(),
                qty: 10,
                price: 100,
                status: "Accepted".into(),
                side: Some("Buy".into()),
                idempotency_key: Some("k1".into()),
                filled_qty: 0,
                reserved_amount: 1_200,
                created_at_ns: 1,
                updated_at_ns: 1,
                reduce_only: None,
                fee_policy: FeePolicyVersion::BoundRulesV1,
                bound_fee_model: Some(bound_fee_model_fixture()),
            },
            None,
            None,
        )
        .unwrap();
        let fill = FillRecord {
            id: PersistentEventIdentity(1),
            order_id: 1,
            qty: 10,
            price: 100,
            classification: "SIMULATION_ONLY".into(),
            side: Some("Buy".into()),
            fee_amount: Some(1),
            cumulative_qty: Some(10),
            fee_components: Some(FeeBreakdown {
                compatibility: Money::ZERO,
                brokerage: Money::ZERO,
                exchange: Money::ZERO,
                sebi: Money::ZERO,
                stt: Money::ZERO,
                stamp: Money::ZERO,
                gst: Money::ZERO,
                rule_components: vec![RuleFeeComponent {
                    rule_id: "brokerage".into(),
                    charge_type: "BROKERAGE".into(),
                    amount: Money(1),
                }],
            }),
        };
        let ledger = LedgerEntry {
            id: 1,
            fill_id: 1,
            amount: 1_000,
            classification: "SIMULATION_ONLY".into(),
            fee_amount: Some(1),
            cash_delta: Some(-1_200),
            realized_pnl_delta: Some(0),
            entry_kind: "BuyFill".into(),
        };
        let upd = OrderStateUpdate {
            order_id: 1,
            status: "Filled".into(),
            filled_qty: 10,
            reserved_amount: 0,
            updated_at_ns: 2,
        };
        let snap = AccountSnapshot {
            account_id: 1,
            cash_balance: 998_800,
            realized_pnl: 0,
            cumulative_fees: 1,
            reserved_funds: 0,
        };
        let lots = [LotRecord {
            fill_id: 1,
            session_id: 1,
            account_id: 1,
            symbol: "TCS".into(),
            qty_remaining: 10,
            unit_cost: 120,
            sequence: 1,
            extra_cost_qty: 0,
        }];
        let risk = RiskStateRecord {
            session_id: 1,
            emergency_locked: false,
            daily_realized_pnl: 0,
            realized_pnl: 0,
            max_peak_equity: 1_000_000,
            max_cost_basis_equity: 1_000_000,
            cash_balance: 998_800,
            reserved_funds: 0,
            cumulative_fees: 1,
        };
        j.record_fill_and_ledger_and_update_order(&fill, &ledger, &upd, &snap, "TCS", &lots, Some(&risk))
            .unwrap();
        j.record_audit("fixture", "payload").unwrap();
        drop(j);

        let conn = rusqlite::Connection::open(&p.with_extension("sqlite")).unwrap();
        conn.execute_batch(
            "DROP INDEX IF EXISTS idx_position_lots_symbol_account;
             DELETE FROM schema_meta WHERE version > 8;
             INSERT INTO schema_meta (version, applied_at) VALUES (8, 'v8');",
        )
        .unwrap();
        p
    }
    fn table_snapshot(conn: &Connection) -> Vec<String> {
        let mut tables: Vec<String> = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name <> 'schema_meta' ORDER BY name",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        tables.sort();
        let mut out = Vec::new();
        for table in tables {
            let mut stmt = conn
                .prepare(&format!("SELECT * FROM \"{}\" ORDER BY rowid", table))
                .unwrap();
            let column_count = stmt.column_count();
            let rows = stmt
                .query_map([], |row| {
                    let mut values = Vec::new();
                    for i in 0..column_count {
                        values.push(row.get::<_, rusqlite::types::Value>(i).unwrap());
                    }
                    Ok(values)
                })
                .unwrap();
            for row in rows {
                out.push(format!("{table}:{:?}", row.unwrap()));
            }
        }
        out
    }
    fn schema_objects(conn: &Connection) -> Vec<String> {
        conn.prepare(
            "SELECT type || '|' || name || '|' || COALESCE(sql, '') FROM sqlite_master WHERE sql IS NOT NULL AND type IN ('table', 'index', 'view') ORDER BY type, name",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
    }
    fn explicit_indexes(conn: &Connection) -> Vec<String> {
        conn.prepare(
            "SELECT name FROM sqlite_master WHERE type='index' AND sql IS NOT NULL ORDER BY name",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
    }
    fn pre_migration_backups(db_path: &Path, from: i64, to: i64) -> Vec<PathBuf> {
        let parent = db_path.parent().unwrap();
        let stem = db_path.file_stem().unwrap().to_str().unwrap();
        let prefix = format!("{stem}.pre-v{from}-to-v{to}-");
        let mut backups: Vec<PathBuf> = std::fs::read_dir(parent)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|fp| {
                fp.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with(&prefix) && n.ends_with(".backup.sqlite"))
                    .unwrap_or(false)
            })
            .collect();
        backups.sort();
        backups
    }
    fn assert_delete_uses_index(plan_text: &str) {
        let upper = plan_text.to_uppercase();
        assert!(
            upper.contains("USING COVERING INDEX IDX_POSITION_LOTS_SYMBOL_ACCOUNT")
                || upper.contains("USING INDEX IDX_POSITION_LOTS_SYMBOL_ACCOUNT"),
            "DELETE did not use the new index: {plan_text}"
        );
    }
    fn assert_backup_version_and_integrity(path: &Path, expected: i64) {
        let conn = rusqlite::Connection::open(path).unwrap();
        let version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_meta", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, expected, "backup version in {}", path.display());
        assert_eq!(
            conn.query_row("PRAGMA integrity_check(1)", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
        let mut fk = conn.prepare("PRAGMA foreign_key_check").unwrap();
        assert!(
            !fk.exists([]).unwrap(),
            "backup has foreign key violations: {}",
            path.display()
        );
        drop(fk);
        drop(conn);
    }
    #[test]
    fn online_backup_and_restore_preserve_committed_financial_state() {
        let path = tmpdb();
        let backup = path.with_file_name("backup.sqlite");
        let restored = path.with_file_name("restored.sqlite");
        let mut journal = EventJournal::open(&path).unwrap();
        journal.record_account(&AccountRecord {
            id: 42, name: "owner".into(), starting_capital: 100_000,
            cash_balance: 100_000, realized_pnl: 0, cumulative_fees: 0, reserved_funds: 0,
        }).unwrap();
        journal.record_session(SessionRecord {
            id: 7, name: "paper".into(), account_id: Some(42),
        }).unwrap();
        journal.record_order_and_idempotency(&OrderRecord {
            id: 11, session_id: 7, symbol: "TCS".into(), qty: 10, price: 100,
            status: "Accepted".into(), side: Some("Buy".into()),
            idempotency_key: Some("intent-1".into()), filled_qty: 0,
             reserved_amount: 1023, created_at_ns: 1, updated_at_ns: 1, reduce_only: None,
             fee_policy: FeePolicyVersion::NseCashIntradayEstimate2026V1,
             bound_fee_model: None,
        }, Some(&IdempotencyRecord {
            scope: "paper".into(), key: "intent-1".into(), order_id: Some(11),
            decision: "Accepted".into(),
        }), Some(&AccountSnapshot {
            account_id: 42, cash_balance: 100_000, realized_pnl: 0,
            cumulative_fees: 0, reserved_funds: 1023,
        })).unwrap();
        let fill = PersistentEventIdentity::new();
        journal.record_fill_and_ledger_and_update_order(
            &FillRecord { id: fill, order_id: 11, qty: 10, price: 100,
                classification: CLASSIFICATION_SIMULATION_ONLY.into(), side: Some("Buy".into()),
                 fee_amount: Some(23), cumulative_qty: Some(10), fee_components: Some(FeeBreakdown {
                     brokerage: core_types::Money(23), ..FeeBreakdown::default()
                 }) },
            &LedgerEntry { id: fill.0, fill_id: fill.0, amount: 1000,
                classification: CLASSIFICATION_SIMULATION_ONLY.into(), fee_amount: Some(23),
                cash_delta: Some(-1023), realized_pnl_delta: Some(0), entry_kind: "Fill".into() },
            &OrderStateUpdate { order_id: 11, status: "Filled".into(), filled_qty: 10,
                reserved_amount: 0, updated_at_ns: 2 },
            &AccountSnapshot { account_id: 42, cash_balance: 98_977, realized_pnl: 0,
                cumulative_fees: 23, reserved_funds: 0 },
            "TCS", &[LotRecord { fill_id: fill.0, session_id: 7, account_id: 42,
                symbol: "TCS".into(), qty_remaining: 10, unit_cost: 102, sequence: 1, extra_cost_qty: 3 }],
            Some(&RiskStateRecord { session_id: 7, emergency_locked: true,
                daily_realized_pnl: 0, realized_pnl: 0, max_peak_equity: 100_000,
                max_cost_basis_equity: 100_000, cash_balance: 98_977,
                reserved_funds: 0, cumulative_fees: 23 }),
        ).unwrap();
        assert!(journal.load_emergency_lock().unwrap());
        journal.backup_to(&backup).unwrap();
        assert!(journal.backup_to(&backup).is_err());
        assert!(journal.backup_to(&path.with_extension("sqlite")).is_err());
        // Confirm the backup represents its own committed generation even if
        // the live journal changes afterward.
        journal.release_emergency_lock("authorized test recovery").unwrap();
        assert!(!journal.load_emergency_lock().unwrap());
        EventJournal::restore_to_new(&backup, &restored).unwrap();
        assert!(EventJournal::restore_to_new(&backup, &restored).is_err());
        let reopened = EventJournal::open(&restored).unwrap();
        assert!(reopened.load_emergency_lock().unwrap());
        let account = reopened.load_account().unwrap().unwrap();
        assert_eq!((account.id, account.cash_balance, account.cumulative_fees, account.reserved_funds), (42, 98_977, 23, 0));
        let lot = &reopened.load_lots().unwrap()[0];
        assert_eq!((lot.fill_id, lot.qty_remaining, lot.unit_cost, lot.extra_cost_qty), (fill.0, 10, 102, 3));
        let order = &reopened.load_orders().unwrap()[0];
        assert_eq!((order.id, order.status.as_str(), order.filled_qty, order.reserved_amount), (11, "Filled", 10, 0));
        assert_eq!(order.fee_policy, FeePolicyVersion::NseCashIntradayEstimate2026V1);
        let restored_fill = &reopened.load_fills().unwrap()[0];
        assert_eq!(restored_fill.id, fill);
        assert_eq!(restored_fill.fee_components.clone().unwrap().total(), Some(core_types::Money(23)));
        assert_eq!(reopened.load_ledger().unwrap()[0].cash_delta, Some(-1023));
        assert_eq!(reopened.load_idempotency().unwrap()[0].key, "intent-1");
        assert!(reopened.load_risk_state(7).unwrap().unwrap().emergency_locked);
        drop(reopened);
        drop(journal);
        cleanup(&path);
    }

    #[test]
    fn invalid_backup_is_rejected_before_creating_restore() {
        let path = tmpdb();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let backup = path.with_file_name("invalid.sqlite");
        let destination = path.with_file_name("restore.sqlite");
        std::fs::write(&backup, b"not a database").unwrap();
        assert!(EventJournal::restore_to_new(&backup, &destination).is_err());
        assert!(!destination.exists());
        cleanup(&path);
    }

    #[test]
    fn schema_reopen() {
        let p = tmpdb();
        {
            let _ = EventJournal::open(&p).unwrap();
        }
        let _ = EventJournal::open(&p).unwrap();
        cleanup(&p);
    }
    #[test]
    fn wal_verify() {
        let p = tmpdb();
        let j = EventJournal::open(&p).unwrap();
        let m: String = j
            .conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(m.to_lowercase(), "wal");
        cleanup(&p);
    }
    #[test]
    fn dup_fill() {
        let p = tmpdb();
        let mut j = EventJournal::open(&p).unwrap();
        let fid = PersistentEventIdentity::new();
        let oid = PersistentEventIdentity::new().0;
        j.record_session(SessionRecord {
            id: PersistentEventIdentity::new().0,
            name: "s".into(),
            account_id: None,
        })
        .unwrap();
        let _ = (fid, oid);
        cleanup(&p);
    }
    #[test]
    fn schema_v1_migrates_to_current_version() {
        let p = tmpdb();
        let db_path = p.with_extension("sqlite");
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(r#"
            CREATE TABLE schema_meta (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);
            INSERT INTO schema_meta (version, applied_at) VALUES (1, '2026-01-01');
            CREATE TABLE simulation_accounts (id INTEGER PRIMARY KEY, name TEXT NOT NULL, classification TEXT NOT NULL);
            CREATE TABLE sessions (id INTEGER PRIMARY KEY, name TEXT NOT NULL, account_id INTEGER, classification TEXT NOT_NULL);
            CREATE TABLE orders (id INTEGER PRIMARY KEY, session_id INTEGER NOT NULL, symbol TEXT NOT_NULL, qty INTEGER NOT_NULL, price INTEGER NOT_NULL, status TEXT NOT_NULL, classification TEXT NOT_NULL);
            CREATE TABLE fills (id INTEGER PRIMARY KEY, order_id INTEGER NOT_NULL, qty INTEGER NOT_NULL, price INTEGER NOT_NULL, classification TEXT NOT_NULL);
            CREATE TABLE positions (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id INTEGER NOT_NULL, symbol TEXT NOT_NULL, qty INTEGER NOT_NULL, classification TEXT NOT_NULL);
            CREATE TABLE ledger_entries (id INTEGER PRIMARY KEY, fill_id INTEGER NOT_NULL UNIQUE, amount INTEGER NOT_NULL, classification TEXT NOT_NULL);
            CREATE TABLE risk_events (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id INTEGER, description TEXT NOT_NULL, classification TEXT NOT_NULL);
            CREATE TABLE emergency_lock (id INTEGER PRIMARY KEY CHECK(id=1), locked INTEGER NOT_NULL, reason TEXT, classification TEXT NOT_NULL);
            CREATE TABLE audit_events (id INTEGER PRIMARY KEY AUTOINCREMENT, event_type TEXT NOT_NULL, payload TEXT NOT_NULL, classification TEXT NOT_NULL);
            CREATE TABLE idempotency_keys (scope TEXT NOT_NULL, key TEXT NOT_NULL, PRIMARY KEY(scope, key));
            INSERT INTO sessions (id, name, account_id, classification) VALUES (1, 'legacy', NULL, 'SIMULATION_ONLY');
            INSERT INTO orders (id, session_id, symbol, qty, price, status, classification) VALUES (1, 1, 'RELIANCE', 100, 250000, 'Filled', 'SIMULATION_ONLY');
            "#).unwrap();
        }
        let j = EventJournal::open(&p).unwrap();
        let v: i64 = j
            .conn
            .query_row(
                "SELECT version FROM schema_meta ORDER BY version DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        let orders = j.load_orders().unwrap();
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].side, None);
        cleanup(&p);
    }

    #[test]
    fn emergency_commit_blocks_later_admission_and_survives_reopen() {
        let path = tmpdb();
        let mut journal = EventJournal::open(&path).unwrap();
        journal.record_session(SessionRecord {
            id: 1,
            name: "s".into(),
            account_id: None,
        }).unwrap();
        let mut order = OrderRecord {
            id: 1, session_id: 1, symbol: "TCS".into(), qty: 1, price: 100,
            status: "Accepted".into(), side: Some("Buy".into()), idempotency_key: None,
            filled_qty: 0, reserved_amount: 0, created_at_ns: 0, updated_at_ns: 0,
             reduce_only: None,
             fee_policy: FeePolicyVersion::LegacyShare20V1,
             bound_fee_model: None,
         };
         journal.record_order(order.clone()).unwrap();
         EventJournal::request_emergency_stop(&path.with_extension("sqlite")).unwrap();
        order.id = 2;
        assert!(matches!(journal.record_order(order), Err(JournalError::EmergencyLocked)));
        assert_eq!(journal.load_orders().unwrap().len(), 1);
        drop(journal);
        let reopened = EventJournal::open(&path).unwrap();
        assert!(reopened.load_emergency_lock().unwrap());
        drop(reopened);
        cleanup(&path);
    }
    #[test]
    fn account_bound_once_and_session_reopen_idempotent() {
        let p = tmpdb();
        let acct = AccountRecord {
            id: 42,
            name: "acct-42".into(),
            starting_capital: 1_000_000,
            cash_balance: 1_000_000,
            realized_pnl: 0,
            cumulative_fees: 0,
            reserved_funds: 0,
        };
        {
            let mut j = EventJournal::open(&p).unwrap();
            j.record_account(&acct).unwrap();
            j.record_account(&acct).unwrap();
            let other = AccountRecord {
                id: 43,
                ..acct.clone()
            };
            assert!(j.record_account(&other).is_err());
            j.record_session(SessionRecord {
                id: 7,
                name: "session-7".into(),
                account_id: Some(42),
            })
            .unwrap();
            j.record_session(SessionRecord {
                id: 7,
                name: "session-7".into(),
                account_id: Some(42),
            })
            .unwrap();
        }
        {
            let j = EventJournal::open(&p).unwrap();
            let loaded = j.load_account().unwrap().unwrap();
            assert_eq!(loaded.starting_capital, 1_000_000);
        }
        cleanup(&p);
    }

    #[test]
    fn identity_rejects_account_id_zero_on_record() {
        let p = tmpdb();
        let mut j = EventJournal::open(&p).unwrap();
        let acct = AccountRecord {
            id: 0,
            name: "a".into(),
            starting_capital: 1,
            cash_balance: 1,
            realized_pnl: 0,
            cumulative_fees: 0,
            reserved_funds: 0,
        };
        assert!(j.record_account(&acct).is_err());
        cleanup(&p);
    }

    #[test]
    fn identity_rejects_account_id_above_i64_domain_on_record() {
        let p = tmpdb();
        let mut j = EventJournal::open(&p).unwrap();
        let acct = AccountRecord {
            id: i64::MAX as u64 + 1,
            name: "a".into(),
            starting_capital: 1,
            cash_balance: 1,
            realized_pnl: 0,
            cumulative_fees: 0,
            reserved_funds: 0,
        };
        assert!(j.record_account(&acct).is_err());
        cleanup(&p);
    }

    #[test]
    fn identity_rejects_bad_ids_on_record_session() {
        let p = tmpdb();
        let mut j = EventJournal::open(&p).unwrap();
        assert!(j
            .record_session(SessionRecord {
                id: 0,
                name: "s".into(),
                account_id: Some(1),
            })
            .is_err());
        assert!(j
            .record_session(SessionRecord {
                id: i64::MAX as u64 + 1,
                name: "s".into(),
                account_id: None,
            })
            .is_err());
        assert!(j
            .record_session(SessionRecord {
                id: 1,
                name: "s".into(),
                account_id: Some(0),
            })
            .is_err());
        cleanup(&p);
    }

    #[test]
    fn identity_load_rejects_non_positive_persisted_account_id() {
        let p = tmpdb();
        let db_path = p.with_extension("sqlite");
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_meta (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);
             INSERT INTO schema_meta (version, applied_at) VALUES (2, 'now');
             CREATE TABLE simulation_accounts (id INTEGER PRIMARY KEY, name TEXT NOT NULL, classification TEXT NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO simulation_accounts (id, name, classification) VALUES (-7, 'neg', 'SIMULATION_ONLY')",
            [],
        )
        .unwrap();
        drop(conn);
        let j = EventJournal::open(&p).unwrap();
        assert!(j.load_account().is_err());
        cleanup(&p);
    }

    // M04E: runtime identification of the linked SQLite through the real journal
    // connection. RUSTSEC-2026-0459 / CVE-2026-119375 requires bundled SQLite
    // >= 3.54.0 (crafted database with a sibling WAL of differing page size);
    // the earlier 3.51.3 WAL-reset fix is NOT sufficient. A lower version must
    // never be accepted silently.
    fn version_tuple(v: &str) -> (u64, u64, u64) {
        let mut it = v.trim().split('.').map(|p| p.parse::<u64>().unwrap_or(0));
        (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0))
    }

    #[test]
    fn runtime_sqlite_is_patched_and_configured() {
        let p = tmpdb();
        let j = EventJournal::open(&p).unwrap();
        let version: String = j.conn.query_row("SELECT sqlite_version()", [], |r| r.get(0)).unwrap();
        let source: String = j.conn.query_row("SELECT sqlite_source_id()", [], |r| r.get(0)).unwrap();
        assert!(
            version_tuple(&version) >= (3, 54, 0),
            "bundled SQLite {version} is below the RUSTSEC-2026-0459 patched floor (3.54.0); source {source}"
        );
        let journal_mode: String = j.conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(journal_mode.to_lowercase(), "wal");
        let synchronous: i64 = j.conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
        assert_eq!(synchronous, 2, "synchronous must be FULL");
        let foreign_keys: i64 = j.conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
        assert_eq!(foreign_keys, 1);
        let busy_timeout: i64 = j.conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
        assert_eq!(busy_timeout, 5000);
        let integrity: String = j.conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
        assert_eq!(integrity, "ok");
        println!("SQLITE_RUNTIME version={version}");
        println!("SQLITE_RUNTIME source_id={source}");
        {
            let mut stmt = j.conn.prepare("PRAGMA compile_options").unwrap();
            let opts: Vec<String> = stmt.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
            println!("SQLITE_RUNTIME compile_options={}", opts.join(";"));
        }
        println!("SQLITE_RUNTIME journal_mode={journal_mode} synchronous={synchronous} foreign_keys={foreign_keys} busy_timeout={busy_timeout} integrity={integrity}");
        drop(j);
        cleanup(&p);
    }

    // M04E: committed financial records must survive a close/reopen exactly once.
    #[test]
    fn committed_events_survive_reopen_without_duplication() {
        let p = tmpdb();
        {
            let mut j = EventJournal::open(&p).unwrap();
            j.record_session(SessionRecord { id: 1, name: "s".into(), account_id: None }).unwrap();
            let order = OrderRecord {
                id: 1, session_id: 1, symbol: "TCS".into(), qty: 10, price: 100,
                status: "Accepted".into(), side: Some("Buy".into()), idempotency_key: None,
                filled_qty: 0, reserved_amount: 0, created_at_ns: 0, updated_at_ns: 0,
                 reduce_only: None,
                 fee_policy: FeePolicyVersion::LegacyShare20V1,
                 bound_fee_model: None,
             };
             j.record_order(order).unwrap();
            let fid = PersistentEventIdentity(1);
            j.record_fill_and_ledger(
                 FillRecord { id: fid, order_id: 1, qty: 10, price: 100, classification: "SIMULATION_ONLY".into(), side: Some("Buy".into()), fee_amount: Some(20), cumulative_qty: Some(10), fee_components: None },
                LedgerEntry { id: 1, fill_id: fid.0, amount: 1000, classification: "SIMULATION_ONLY".into(), fee_amount: Some(20), cash_delta: Some(-1020), realized_pnl_delta: Some(0), entry_kind: "Fill".into() },
            ).unwrap();
        }
        let j = EventJournal::open(&p).unwrap();
        assert_eq!(j.load_orders().unwrap().len(), 1);
        assert_eq!(j.load_fills().unwrap().len(), 1);
        assert_eq!(j.load_ledger().unwrap().len(), 1);
        drop(j);
        cleanup(&p);
    }

    // M04F2-R: a durable reduce-only marker is the only way an Accepted order
    // may be recorded while the emergency latch is set.
    #[test]
    fn reduce_only_order_accepted_while_locked_and_ordinary_blocked() {
        let p = tmpdb();
        let mut j = EventJournal::open(&p).unwrap();
        j.record_session(SessionRecord { id: 1, name: "s".into(), account_id: None }).unwrap();
        EventJournal::request_emergency_stop(&p.with_extension("sqlite")).unwrap();
        assert!(j.load_emergency_lock().unwrap());
        let order = OrderRecord {
            id: 1, session_id: 1, symbol: "TCS".into(), qty: 10, price: 100,
            status: "Accepted".into(), side: Some("Buy".into()), idempotency_key: None,
            filled_qty: 0, reserved_amount: 0, created_at_ns: 0, updated_at_ns: 0,
             reduce_only: None,
             fee_policy: FeePolicyVersion::LegacyShare20V1,
             bound_fee_model: None,
         };
         assert!(matches!(j.record_order(order.clone()), Err(JournalError::EmergencyLocked)));
        let mut exit = order;
        exit.id = 2;
        exit.side = Some("Sell".into());
        exit.reduce_only = Some(true);
        j.record_order(exit).unwrap();
        // The latch is not cleared by the accepted exit.
        assert!(j.load_emergency_lock().unwrap());
        let orders = j.load_orders().unwrap();
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].reduce_only, Some(true));
        drop(j);
        cleanup(&p);
    }

    // Reconstruct the previous schema by removing newer columns and metadata.
    #[test]
    fn schema_v3_migrates_to_current_version_preserving_data() {
        let p = tmpdb();
        let db_path = p.with_extension("sqlite");
        {
            let mut j = EventJournal::open(&p).unwrap();
            j.record_session(SessionRecord { id: 1, name: "s".into(), account_id: None }).unwrap();
            j.record_order(OrderRecord {
                id: 1, session_id: 1, symbol: "TCS".into(), qty: 10, price: 100,
                status: "PartiallyFilled".into(), side: Some("Buy".into()), idempotency_key: Some("k1".into()),
                filled_qty: 5, reserved_amount: 600, created_at_ns: 1, updated_at_ns: 2,
                 reduce_only: None,
                  fee_policy: FeePolicyVersion::LegacyShare20V1,
                  bound_fee_model: None,
             }).unwrap();
            j.record_fill_and_ledger(
                 FillRecord { id: PersistentEventIdentity(1), order_id: 1, qty: 5, price: 100, classification: "SIMULATION_ONLY".into(), side: Some("Buy".into()), fee_amount: Some(100), cumulative_qty: Some(5), fee_components: None },
                LedgerEntry { id: 1, fill_id: 1, amount: 500, classification: "SIMULATION_ONLY".into(), fee_amount: Some(100), cash_delta: Some(-600), realized_pnl_delta: Some(0), entry_kind: "BuyFill".into() },
            ).unwrap();
            j.save_risk_state(&RiskStateRecord { session_id: 1, emergency_locked: true, daily_realized_pnl: 0, realized_pnl: 0, max_peak_equity: 1000, max_cost_basis_equity: 1000, cash_balance: 999400, reserved_funds: 600, cumulative_fees: 100 }).unwrap();
        }
        let (order_before, fill_before, ledger_before, risk_before) = {
            let j = EventJournal::open(&p).unwrap();
            let o = j.load_orders().unwrap()[0].clone();
            let f = j.load_fills().unwrap()[0].clone();
            let l = j.load_ledger().unwrap()[0].clone();
            let r = j.load_risk_state(1).unwrap().unwrap();
            (o, f, l, r)
        };
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "ALTER TABLE orders DROP COLUMN reduce_only;
                  ALTER TABLE position_lots DROP COLUMN extra_cost_qty;
                  ALTER TABLE fills DROP COLUMN fee_components;
                  DELETE FROM schema_meta WHERE version > 3;
                 INSERT INTO schema_meta (version, applied_at) VALUES (3, 'v3');",
            ).unwrap();
        }
        let j = EventJournal::open(&p).unwrap();
        let v: i64 = j.conn.query_row("SELECT MAX(version) FROM schema_meta", [], |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        let order = &j.load_orders().unwrap()[0];
        assert_eq!(
            (order.id, order.symbol.as_str(), order.qty, order.price, order.status.as_str(), order.filled_qty, order.reserved_amount),
            (order_before.id, order_before.symbol.as_str(), order_before.qty, order_before.price, order_before.status.as_str(), order_before.filled_qty, order_before.reserved_amount)
        );
        // Historical v3 rows have no reduce-only exemption: the emergency restriction is preserved.
        assert_eq!(order.reduce_only, Some(false));
        let fill = &j.load_fills().unwrap()[0];
        assert_eq!(
            (fill.id.0, fill.order_id, fill.qty, fill.price, fill.fee_amount, fill.cumulative_qty),
            (fill_before.id.0, fill_before.order_id, fill_before.qty, fill_before.price, fill_before.fee_amount, fill_before.cumulative_qty)
        );
        let entry = &j.load_ledger().unwrap()[0];
        assert_eq!(
            (entry.id, entry.fill_id, entry.amount, entry.fee_amount, entry.cash_delta, entry.realized_pnl_delta),
            (ledger_before.id, ledger_before.fill_id, ledger_before.amount, ledger_before.fee_amount, ledger_before.cash_delta, ledger_before.realized_pnl_delta)
        );
        let risk = j.load_risk_state(1).unwrap().unwrap();
        assert_eq!(
            (risk.cash_balance, risk.reserved_funds, risk.cumulative_fees, risk.max_peak_equity),
            (risk_before.cash_balance, risk_before.reserved_funds, risk_before.cumulative_fees, risk_before.max_peak_equity)
        );
        assert!(risk.emergency_locked, "existing emergency restriction preserved");
        assert!(j.load_emergency_lock().unwrap());
        let has_col: bool = j.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('orders') WHERE name='reduce_only')",
            [], |r| r.get(0)).unwrap();
        assert!(has_col);
        drop(j);
        // Repeated reopening performs no duplicate migration. Version history is
        // retained by design (INSERT OR IGNORE), so exactly one current row must exist.
        let j = EventJournal::open(&p).unwrap();
        let current_rows: i64 = j.conn.query_row("SELECT COUNT(*) FROM schema_meta WHERE version = ?1", params![SCHEMA_VERSION], |r| r.get(0)).unwrap();
        assert_eq!(current_rows, 1);
        assert_eq!(j.load_orders().unwrap().len(), 1);
        drop(j);
        cleanup(&p);
    }

    // M04.2: a controlled failure inside the migration transaction rolls back
    // completely (no version advance, no partial schema, no data change).
    #[test]
    fn schema_migration_failure_rolls_back_atomically() {
        let p = tmpdb();
        let db_path = p.with_extension("sqlite");
        {
            let mut j = EventJournal::open(&p).unwrap();
            j.record_session(SessionRecord { id: 1, name: "s".into(), account_id: None }).unwrap();
            j.save_risk_state(&RiskStateRecord { session_id: 1, emergency_locked: false, daily_realized_pnl: 0, realized_pnl: 0, max_peak_equity: 1000, max_cost_basis_equity: 1000, cash_balance: 1000, reserved_funds: 0, cumulative_fees: 0 }).unwrap();
        }
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "ALTER TABLE orders DROP COLUMN reduce_only;
                  ALTER TABLE position_lots DROP COLUMN extra_cost_qty;
                  ALTER TABLE fills DROP COLUMN fee_components;
                  DELETE FROM schema_meta WHERE version > 3;
                 INSERT INTO schema_meta (version, applied_at) VALUES (3, 'v3');
                 CREATE TRIGGER fail_migration BEFORE INSERT ON schema_meta
                 BEGIN SELECT RAISE(ABORT, 'injected migration failure'); END;",
            ).unwrap();
        }
        let err = EventJournal::open(&p).err().expect("migration must fail");
        // The failure must be the injected one, not an unrelated error.
        assert!(err.to_string().contains("injected migration failure"), "unexpected error: {err}");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            let v: i64 = conn.query_row("SELECT MAX(version) FROM schema_meta", [], |r| r.get(0)).unwrap();
            assert_eq!(v, 3, "version must not advance on failure");
            let has_col: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('orders') WHERE name='reduce_only')", [], |r| r.get(0)).unwrap();
            assert!(!has_col, "no partial schema change may remain");
            let has_extra: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('position_lots') WHERE name='extra_cost_qty')", [], |r| r.get(0)).unwrap();
            assert!(!has_extra, "no partial lot migration may remain");
            let risk_rows: i64 = conn.query_row("SELECT COUNT(*) FROM risk_state", [], |r| r.get(0)).unwrap();
            assert_eq!(risk_rows, 1);
            conn.execute_batch("DROP TRIGGER fail_migration;").unwrap();
        }
        // Without the failure condition the same database migrates normally.
        let j = EventJournal::open(&p).unwrap();
        let v: i64 = j.conn.query_row("SELECT MAX(version) FROM schema_meta", [], |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        drop(j);
        cleanup(&p);
    }

    #[test]
    fn schema_v4_buy_lot_keeps_its_legacy_basis() {
        let path = tmpdb();
        let backup = path.with_file_name("v4.sqlite");
        let restored = path.with_file_name("restored-v4.sqlite");
        {
            let journal = EventJournal::open(&path).unwrap();
            journal.conn.execute_batch(
                "INSERT INTO sessions (id, name, classification) VALUES (1, 'paper', 'SIMULATION_ONLY');
                 INSERT INTO orders (id, session_id, symbol, qty, price, status, classification)
                 VALUES (1, 1, 'TCS', 4, 100, 'Filled', 'SIMULATION_ONLY');
                 INSERT INTO fills (id, order_id, qty, price, classification) VALUES (1, 1, 4, 100, 'SIMULATION_ONLY');
                 INSERT INTO position_lots (fill_id, session_id, account_id, symbol, qty_remaining, unit_cost, sequence, classification)
                 VALUES (1, 1, 1, 'TCS', 4, 120, 1, 'SIMULATION_ONLY');
                 ALTER TABLE position_lots DROP COLUMN extra_cost_qty;
                 ALTER TABLE fills DROP COLUMN fee_components;
                 DELETE FROM schema_meta WHERE version > 4;
                 INSERT INTO schema_meta (version, applied_at) VALUES (4, 'v4');",
            ).unwrap();
            journal.backup_to(&backup).unwrap();
        }
        EventJournal::restore_to_new(&backup, &restored).unwrap();
        let journal = EventJournal::open(&restored).unwrap();
        let lot = &journal.load_lots().unwrap()[0];
        assert_eq!((lot.qty_remaining, lot.unit_cost, lot.extra_cost_qty), (4, 120, 0));
        assert!(journal.conn.execute("UPDATE position_lots SET extra_cost_qty=5", []).is_err());
        drop(journal);
        cleanup(&path);
    }

    // M04.2: unsupported future schema versions are rejected, never guessed.
    #[test]
    fn future_schema_version_rejected() {
        let p = tmpdb();
        {
            let _ = EventJournal::open(&p).unwrap();
        }
        let db_path = p.with_extension("sqlite");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute("INSERT INTO schema_meta (version, applied_at) VALUES (99, 'future')", []).unwrap();
        }
        assert!(matches!(EventJournal::open(&p), Err(JournalError::BadSchema(99))));
        cleanup(&p);
    }

    // M04F2-R: unlock is explicit, transactional and audited; it is never automatic.
    #[test]
    fn release_emergency_lock_is_explicit_and_audited() {
        let p = tmpdb();
        let mut j = EventJournal::open(&p).unwrap();
        j.record_session(SessionRecord { id: 1, name: "s".into(), account_id: None }).unwrap();
        j.save_risk_state(&RiskStateRecord { session_id: 1, emergency_locked: true, daily_realized_pnl: 0, realized_pnl: 0, max_peak_equity: 0, max_cost_basis_equity: 0, cash_balance: 0, reserved_funds: 0, cumulative_fees: 0 }).unwrap();
        EventJournal::request_emergency_stop(&p.with_extension("sqlite")).unwrap();
        assert!(j.load_emergency_lock().unwrap());
        assert!(j.load_risk_state(1).unwrap().unwrap().emergency_locked);
        assert!(j.release_emergency_lock_if("revoked before commit", || false).is_err());
        assert!(j.load_emergency_lock().unwrap());
        assert!(j.load_risk_state(1).unwrap().unwrap().emergency_locked);
        assert!(!j.load_audit_events(10).unwrap().iter().any(|a| a.event_type == "emergency_lock_released"));
        j.release_emergency_lock("operator authorized after reconciliation").unwrap();
        assert!(!j.load_emergency_lock().unwrap());
        // The ratcheted per-session mirror must not re-latch on recovery.
        assert!(!j.load_risk_state(1).unwrap().unwrap().emergency_locked);
        let audit = j.load_audit_events(10).unwrap();
        assert!(audit.iter().any(|a| a.event_type == "emergency_lock_released" && a.payload.contains("operator authorized")));
        drop(j);
        let j = EventJournal::open(&p).unwrap();
        assert!(!j.load_emergency_lock().unwrap());
        drop(j);
        cleanup(&p);
    }

    #[test]
    fn matcher_cohort_commits_atomically_and_rejects_duplicate_or_tamper() {
        let path = tmpdb();
        let mut journal = EventJournal::open(&path).unwrap();
        let v: i64 = journal
            .conn
            .query_row("SELECT MAX(version) FROM schema_meta", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        assert_eq!(journal.max_matcher_run_id().unwrap(), 0);

        journal
            .record_account(&AccountRecord {
                id: 50,
                name: "matcher".into(),
                starting_capital: 100_000,
                cash_balance: 100_000,
                realized_pnl: 0,
                cumulative_fees: 0,
                reserved_funds: 0,
            })
            .unwrap();
        journal
            .record_session(SessionRecord {
                id: 9,
                name: "paper".into(),
                account_id: Some(50),
            })
            .unwrap();
        journal
            .record_order_and_idempotency(
                &OrderRecord {
                    id: 1,
                    session_id: 9,
                    symbol: "TCS".into(),
                    qty: 10,
                    price: 100,
                    status: "Accepted".into(),
                    side: Some("Buy".into()),
                    idempotency_key: Some("k1".into()),
                    filled_qty: 0,
                    reserved_amount: 1200,
                    created_at_ns: 1,
                    updated_at_ns: 1,
                    reduce_only: None,
                     fee_policy: FeePolicyVersion::LegacyShare20V1,
                     bound_fee_model: None,
                 },
                 None,
                Some(&AccountSnapshot {
                    account_id: 50,
                    cash_balance: 100_000,
                    realized_pnl: 0,
                    cumulative_fees: 0,
                    reserved_funds: 1200,
                }),
            )
            .unwrap();

        let digest = "a".repeat(64);
        let fill1 = FillRecord {
            id: PersistentEventIdentity(1001),
            order_id: 1,
            qty: 4,
            price: 100,
            classification: "SIMULATION_ONLY".into(),
            side: Some("Buy".into()),
            fee_amount: Some(80),
            cumulative_qty: Some(4),
            fee_components: None,
        };
        let ledger1 = LedgerEntry {
            id: 1001,
            fill_id: 1001,
            amount: 400,
            classification: "SIMULATION_ONLY".into(),
            fee_amount: Some(80),
            cash_delta: Some(-480),
            realized_pnl_delta: Some(0),
            entry_kind: "BuyFill".into(),
        };
        let upd1 = OrderStateUpdate {
            order_id: 1,
            status: "PartiallyFilled".into(),
            filled_qty: 4,
            reserved_amount: 720,
            updated_at_ns: 100,
        };
        let snap1 = AccountSnapshot {
            account_id: 50,
            cash_balance: 99_520,
            realized_pnl: 0,
            cumulative_fees: 80,
            reserved_funds: 720,
        };
        let lot1 = LotRecord {
            fill_id: 1001,
            session_id: 9,
            account_id: 50,
            symbol: "TCS".into(),
            qty_remaining: 4,
            unit_cost: 120,
            sequence: 1,
            extra_cost_qty: 0,
        };
        let cohort = MatcherCohortRecord {
            run_id: 1,
            cohort_seq: 1,
            dataset_sha256: digest,
            receive_ms: 100,
            symbol: "TCS".into(),
            fills_committed: 1,
        };
        let bad_fill = FillRecord {
            id: PersistentEventIdentity(1001),
            ..fill1.clone()
        };
        let bad_cohort = MatcherCohortRecord {
            fills_committed: 2,
            ..cohort.clone()
        };
        assert!(journal
            .record_matcher_cohort_and_fills(
                &bad_cohort,
                &[
                    CohortFillBundle {
                        fill: &fill1,
                        ledger: &ledger1,
                        order_update: &upd1,
                        account: &snap1,
                        lots_symbol: "TCS",
                        lots_for_symbol: &[lot1.clone()],
                        risk: None,
                    },
                    CohortFillBundle {
                        fill: &bad_fill,
                        ledger: &ledger1,
                        order_update: &upd1,
                        account: &snap1,
                        lots_symbol: "TCS",
                        lots_for_symbol: &[lot1.clone()],
                        risk: None,
                    },
                ],
            )
            .is_err());
        assert!(journal.load_fills().unwrap().is_empty());
        assert!(journal.load_matcher_cohorts().unwrap().is_empty());

        // The external emergency transaction can win after this bundle was
        // prepared and before the cohort obtains its write transaction.
        let bundle = [CohortFillBundle {
            fill: &fill1,
            ledger: &ledger1,
            order_update: &upd1,
            account: &snap1,
            lots_symbol: "TCS",
            lots_for_symbol: std::slice::from_ref(&lot1),
            risk: None,
        }];
        EventJournal::request_emergency_stop(&path.with_extension("sqlite")).unwrap();
        assert!(matches!(
            journal.record_matcher_cohort_and_fills(&cohort, &bundle),
            Err(JournalError::EmergencyLocked)
        ));
        assert!(journal.load_fills().unwrap().is_empty());
        assert!(journal.load_matcher_cohorts().unwrap().is_empty());
        assert_eq!(journal.load_orders().unwrap()[0].filled_qty, 0);
        let account = journal.load_account().unwrap().unwrap();
        assert_eq!(account.cash_balance, 100_000);
        assert_eq!(account.reserved_funds, 1200);
        journal.release_emergency_lock("reconciled synthetic test account").unwrap();

        let committed = journal
            .record_matcher_cohort_and_fills(&cohort, &bundle)
            .unwrap();
        assert!(committed);
        assert_eq!(journal.max_matcher_run_id().unwrap(), 1);
        assert_eq!(journal.load_fills().unwrap().len(), 1);

        // Idempotent duplicate returns Ok(false) with zero extra fills.
        assert!(journal.record_matcher_cohort_and_fills(&cohort, &[]).is_err());
        let dup_ok = journal
            .record_matcher_cohort_and_fills(
                &MatcherCohortRecord {
                    fills_committed: 0,
                    ..cohort.clone()
                },
                &[],
            )
            .unwrap();
        assert!(!dup_ok);
        assert_eq!(journal.load_fills().unwrap().len(), 1);

        // Tampered digest fails closed.
        let tampered = MatcherCohortRecord {
            dataset_sha256: "b".repeat(64),
            fills_committed: 0,
            ..cohort
        };
        assert!(journal
            .record_matcher_cohort_and_fills(&tampered, &[])
            .is_err());

        drop(journal);
        cleanup(&path);
    }

    #[test]
    fn locked_matcher_only_commits_consistent_open_reduce_only_sells() {
        let path = tmpdb();
        let mut journal = EventJournal::open(&path).unwrap();
        journal.record_account(&AccountRecord {
            id: 50,
            name: "paper".into(),
            starting_capital: 100_000,
            cash_balance: 100_000,
            realized_pnl: 0,
            cumulative_fees: 0,
            reserved_funds: 0,
        }).unwrap();
        journal.record_session(SessionRecord {
            id: 9,
            name: "matcher".into(),
            account_id: Some(50),
        }).unwrap();
        for (id, reduce_only, status) in [
            (1, true, "Accepted"),
            (2, false, "Accepted"),
            (3, true, "Canceled"),
        ] {
            journal.record_order(OrderRecord {
                id,
                session_id: 9,
                symbol: "TCS".into(),
                qty: 4,
                price: 100,
                status: status.into(),
                side: Some("Sell".into()),
                idempotency_key: None,
                filled_qty: 0,
                reserved_amount: 0,
                created_at_ns: 1,
                updated_at_ns: 1,
                reduce_only: Some(reduce_only),
                fee_policy: FeePolicyVersion::LegacyShare20V1,
                bound_fee_model: None,
            }).unwrap();
        }
        EventJournal::request_emergency_stop(&path.with_extension("sqlite")).unwrap();
        let checkpoint = MatcherCohortRecord {
            run_id: 1,
            cohort_seq: 1,
            dataset_sha256: "b".repeat(64),
            receive_ms: 100,
            symbol: "TCS".into(),
            fills_committed: 0,
        };
        assert!(journal.record_matcher_cohort_and_fills(&checkpoint, &[]).unwrap());
        let cohort = MatcherCohortRecord {
            cohort_seq: 2,
            fills_committed: 1,
            ..checkpoint
        };
        let fill = FillRecord {
            id: PersistentEventIdentity(1001),
            order_id: 1,
            qty: 3,
            price: 100,
            classification: "SIMULATION_ONLY".into(),
            side: Some("Sell".into()),
            fee_amount: Some(60),
            cumulative_qty: Some(3),
            fee_components: None,
        };
        let ledger = LedgerEntry {
            id: 1001,
            fill_id: 1001,
            amount: 300,
            classification: "SIMULATION_ONLY".into(),
            fee_amount: Some(60),
            cash_delta: Some(240),
            realized_pnl_delta: Some(0),
            entry_kind: "SellFill".into(),
        };
        let account = AccountSnapshot {
            account_id: 50,
            cash_balance: 100_240,
            realized_pnl: 0,
            cumulative_fees: 60,
            reserved_funds: 0,
        };
        let update = OrderStateUpdate {
            order_id: 1,
            status: "PartiallyFilled".into(),
            filled_qty: 3,
            reserved_amount: 0,
            updated_at_ns: 2,
        };
        for (id, side, updated_id, qty, cumulative) in [
            (2, "Sell", 2, 3, 3), // Ordinary sell.
            (3, "Sell", 3, 3, 3), // Canceled reduce-only sell.
            (1, "Buy", 1, 3, 3),
            (1, "Sell", 2, 3, 3),
            (1, "Sell", 1, 5, 3),
            (1, "Sell", 1, 3, 4),
        ] {
            let invalid_fill = FillRecord {
                order_id: id,
                side: Some(side.into()),
                qty,
                cumulative_qty: Some(cumulative),
                ..fill.clone()
            };
            let invalid_update = OrderStateUpdate {
                order_id: updated_id,
                ..update.clone()
            };
            let bundle = CohortFillBundle {
                fill: &invalid_fill,
                ledger: &ledger,
                order_update: &invalid_update,
                account: &account,
                lots_symbol: "TCS",
                lots_for_symbol: &[],
                risk: None,
            };
            assert!(matches!(
                journal.record_matcher_cohort_and_fills(&cohort, &[bundle]),
                Err(JournalError::EmergencyLocked)
            ));
        }

        let second_fill = FillRecord {
            id: PersistentEventIdentity(1002),
            qty: 2,
            cumulative_qty: Some(4),
            ..fill.clone()
        };
        let second_update = OrderStateUpdate {
            filled_qty: 4,
            status: "Filled".into(),
            ..update.clone()
        };
        let bundle = CohortFillBundle {
            fill: &fill,
            ledger: &ledger,
            order_update: &update,
            account: &account,
            lots_symbol: "TCS",
            lots_for_symbol: &[],
            risk: None,
        };
        let multi_fill_cohort = MatcherCohortRecord { fills_committed: 2, ..cohort.clone() };
        let final_ledger = LedgerEntry {
            id: 1002,
            fill_id: 1002,
            amount: 100,
            fee_amount: Some(20),
            cash_delta: Some(80),
            ..ledger.clone()
        };
        let final_account = AccountSnapshot {
            cash_balance: 100_320,
            cumulative_fees: 80,
            ..account.clone()
        };
        let second_bundle = CohortFillBundle {
            fill: &second_fill,
            ledger: &final_ledger,
            order_update: &second_update,
            account: &final_account,
            ..bundle
        };
        assert!(matches!(
            journal.record_matcher_cohort_and_fills(&multi_fill_cohort, &[bundle, second_bundle]),
            Err(JournalError::EmergencyLocked)
        ));
        assert!(journal.load_fills().unwrap().is_empty());
        assert_eq!(journal.load_matcher_cohorts().unwrap().len(), 1);
        assert_eq!(journal.load_account().unwrap().unwrap().cash_balance, 100_000);
        assert_eq!(journal.load_orders().unwrap()[0].filled_qty, 0);

        let final_fill = FillRecord {
            qty: 1,
            fee_amount: Some(20),
            ..second_fill
        };
        assert!(journal.record_matcher_cohort_and_fills(
            &multi_fill_cohort,
            &[CohortFillBundle {
                fill: &fill,
                ledger: &ledger,
                order_update: &update,
                account: &account,
                lots_symbol: "TCS",
                lots_for_symbol: &[],
                risk: None,
            }, CohortFillBundle {
                fill: &final_fill,
                ledger: &final_ledger,
                order_update: &second_update,
                account: &final_account,
                lots_symbol: "TCS",
                lots_for_symbol: &[],
                risk: None,
            }],
        ).unwrap());
        assert_eq!(journal.load_fills().unwrap().len(), 2);
        assert_eq!(journal.load_account().unwrap().unwrap().cash_balance, 100_320);
        assert_eq!(journal.load_orders().unwrap()[0].filled_qty, 4);
        assert!(journal.load_emergency_lock().unwrap());
        drop(journal);
        cleanup(&path);
    }

    #[test]
    fn unsafe_locations_rejected() {
        for bad in [
            r"\\server\share\tide.sqlite",
            r"\\?\UNC\server\share\tide.sqlite",
            "//server/share/tide.sqlite",
            r"C:\Users\alice\OneDrive\tide.sqlite",
            r"C:\Users\alice\OneDrive - Corp\tide.sqlite",
            r"C:\Users\alice\Dropbox\tide.sqlite",
            r"C:\Users\alice\Google Drive\tide.sqlite",
            r"C:\Users\alice\iCloud Drive\tide.sqlite",
        ] {
            let err = reject_unsafe_location(Path::new(bad)).unwrap_err();
            assert!(
                matches!(err, OwnershipError::UnsafeLocation(_)),
                "expected UnsafeLocation for {bad}, got {err:?}"
            );
        }
        let ok = tmpdb().with_extension("sqlite");
        assert!(reject_unsafe_location(&ok).is_ok());
    }

    #[test]
    fn vacuum_into_backup_and_restore_roundtrip() {
        let p = tmpdb();
        let backup = p.with_file_name("vacuum-backup.sqlite");
        let restored = p.with_file_name("vacuum-restored.sqlite");
        {
            let mut j = EventJournal::open(&p).unwrap();
            j.record_session(SessionRecord {
                id: 7,
                name: "vac".into(),
                account_id: None,
            })
            .unwrap();
            j.vacuum_into_backup(&backup).unwrap();
            // Must refuse overwriting an existing destination file.
            assert!(j.vacuum_into_backup(&backup).is_err());
        }
        let conn = rusqlite::Connection::open(&backup).unwrap();
        let jm: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(jm.to_lowercase(), "delete");
        drop(conn);

        EventJournal::restore_to_new(&backup, &restored).unwrap();
        let rj = EventJournal::open(&restored).unwrap();
        let loaded = rj.load_sessions().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, 7);
        drop(rj);
        let _ = std::fs::remove_file(&backup);
        let _ = std::fs::remove_file(&restored);
        cleanup(&p);
    }

    #[test]
    fn pre_migration_backup_created_on_v3_upgrade_and_preserved_on_failure() {
        let p = tmpdb();
        let db_path = p.with_extension("sqlite");
        {
            let mut j = EventJournal::open(&p).unwrap();
            j.record_session(SessionRecord {
                id: 1,
                name: "pre-mig".into(),
                account_id: None,
            })
            .unwrap();
        }
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "ALTER TABLE orders DROP COLUMN reduce_only;
                 ALTER TABLE position_lots DROP COLUMN extra_cost_qty;
                 ALTER TABLE fills DROP COLUMN fee_components;
                 DELETE FROM schema_meta WHERE version > 3;
                 INSERT INTO schema_meta (version, applied_at) VALUES (3, 'v3');",
            )
            .unwrap();
        }
        let j = EventJournal::open(&p).unwrap();
        let v: i64 = j
            .conn
            .query_row("SELECT MAX(version) FROM schema_meta", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        drop(j);

        let parent = db_path.parent().unwrap();
        let stem = db_path.file_stem().unwrap().to_str().unwrap();
        let prefix = format!("{stem}.pre-v3-to-v{SCHEMA_VERSION}-");
        let backups: Vec<_> = std::fs::read_dir(parent)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|fp| {
                fp.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with(&prefix) && n.ends_with(".backup.sqlite"))
                    .unwrap_or(false)
            })
            .collect();
        assert!(!backups.is_empty(), "expected pre-migration backup matching {prefix}*");
        let bconn = rusqlite::Connection::open(&backups[0]).unwrap();
        let bv: i64 = bconn
            .query_row("SELECT MAX(version) FROM schema_meta", [], |r| r.get(0))
            .unwrap();
        let ok: String = bconn
            .query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))
            .unwrap();
        assert_eq!(bv, 3);
        assert_eq!(ok, "ok");
        drop(bconn);
        for b in backups {
            let _ = std::fs::remove_file(b);
        }
        cleanup(&p);
    }

    #[test]
    fn schema_v8_to_v9_adds_non_destructive_index_and_preserves_payloads() {
        let p = v8_fixture();
        let db_path = p.with_extension("sqlite");
        let (before_snapshot, before_schema, before_indexes, before_bound_json) = {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            let orders_sql: String = conn
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type='table' AND name='orders'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(
                orders_sql.contains("bound_fee_model_json IS NOT NULL"),
                "fixture must be authentic v8 with the bound fee CHECK"
            );
            let policy: i64 = conn
                .query_row("SELECT fee_policy FROM orders WHERE id=1", [], |r| r.get(0))
                .unwrap();
            assert_eq!(policy, 2, "fixture must contain a code-2 order");
            let bound_json: String = conn
                .query_row(
                    "SELECT bound_fee_model_json FROM orders WHERE id=1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(!bound_json.is_empty());
            (
                table_snapshot(&conn),
                schema_objects(&conn),
                explicit_indexes(&conn),
                bound_json,
            )
        };

        let j = EventJournal::open(&p).unwrap();
        assert_eq!(
            table_snapshot(&j.conn),
            before_snapshot,
            "migration changed table contents"
        );
        let after_schema = schema_objects(&j.conn);
        assert_eq!(after_schema.len(), before_schema.len() + 1);
        for entry in &before_schema {
            assert!(after_schema.contains(entry), "schema changed: {entry}");
        }
        let added: Vec<&String> = after_schema
            .iter()
            .filter(|entry| !before_schema.contains(*entry))
            .collect();
        assert_eq!(added.len(), 1, "expected exactly one schema object: {added:?}");
        assert!(added[0].contains("idx_position_lots_symbol_account"));
        let after_indexes = explicit_indexes(&j.conn);
        assert_eq!(after_indexes.len(), before_indexes.len() + 1);
        assert!(after_indexes.contains(&"idx_position_lots_symbol_account".to_owned()));
        let bound_index_count: i64 = j
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND sql LIKE '%bound_fee_model_json%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(bound_index_count, 0, "must never index bound_fee_model_json");

        let order = j.load_orders().unwrap();
        assert_eq!(order.len(), 1);
        assert_eq!(order[0].fee_policy, FeePolicyVersion::BoundRulesV1);
        let model = order[0]
            .bound_fee_model
            .as_ref()
            .expect("code-2 bound model preserved");
        assert_eq!(model.to_bounded_json().unwrap(), before_bound_json);

        let mut plan_stmt = j
            .conn
            .prepare(
                "EXPLAIN QUERY PLAN DELETE FROM position_lots WHERE symbol=?1 AND account_id=?2",
            )
            .unwrap();
        let plan: Vec<String> = plan_stmt
            .query_map(params!["TCS", 1], |r| r.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let plan_text = plan.join(" | ");
        assert_delete_uses_index(&plan_text);
        drop(plan_stmt);
        drop(j);

        let backups = pre_migration_backups(&db_path, 8, 9);
        assert_eq!(backups.len(), 1, "expected exactly one pre-v8-to-v9 backup");
        assert_backup_version_and_integrity(&backups[0], 8);

        let j = EventJournal::open(&p).unwrap();
        assert_eq!(
            j.conn
                .query_row(
                    "SELECT COUNT(*) FROM schema_meta WHERE version=9",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap(),
            1,
            "reopen must not duplicate the v9 version row"
        );
        assert_eq!(table_snapshot(&j.conn), before_snapshot);
        assert!(explicit_indexes(&j.conn)
            .contains(&"idx_position_lots_symbol_account".to_owned()));
        assert_eq!(
            pre_migration_backups(&db_path, 8, 9).len(),
            1,
            "reopen created a second backup"
        );
        drop(j);
        cleanup(&p);
    }

    #[test]
    fn schema_v9_migration_trigger_rolls_back_atomically() {
        let p = v8_fixture();
        let db_path = p.with_extension("sqlite");
        let (before_snapshot, before_schema) = {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            (table_snapshot(&conn), schema_objects(&conn))
        };
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TRIGGER fail_v9_migration BEFORE INSERT ON schema_meta
                 BEGIN SELECT RAISE(ABORT, 'injected v9 migration failure'); END;",
            )
            .unwrap();
        }
        let err = EventJournal::open(&p).err().expect("migration must fail");
        assert!(
            err.to_string().contains("injected v9 migration failure"),
            "unexpected error: {err}"
        );
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            assert_eq!(
                conn.query_row(
                    "SELECT MAX(version) FROM schema_meta",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap(),
                8,
                "schema_meta must stay at v8 after rollback"
            );
            assert!(
                !explicit_indexes(&conn)
                    .contains(&"idx_position_lots_symbol_account".to_owned()),
                "index must be absent after rollback"
            );
            assert_eq!(
                table_snapshot(&conn),
                before_snapshot,
                "data changed after rollback"
            );
            assert_eq!(
                schema_objects(&conn),
                before_schema,
                "schema changed after rollback"
            );
        }
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch("DROP TRIGGER fail_v9_migration;").unwrap();
        }
        let j = EventJournal::open(&p).unwrap();
        assert_eq!(
            j.conn
                .query_row(
                    "SELECT MAX(version) FROM schema_meta",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap(),
            9
        );
        assert!(explicit_indexes(&j.conn)
            .contains(&"idx_position_lots_symbol_account".to_owned()));
        assert_eq!(table_snapshot(&j.conn), before_snapshot);
        drop(j);
        cleanup(&p);
    }

    #[test]
    fn schema_v9_reopen_is_idempotent() {
        let p = v8_fixture();
        let db_path = p.with_extension("sqlite");
        let j = EventJournal::open(&p).unwrap();
        let migrated_snapshot = table_snapshot(&j.conn);
        drop(j);
        let j = EventJournal::open(&p).unwrap();
        assert_eq!(
            j.conn
                .query_row(
                    "SELECT COUNT(*) FROM schema_meta WHERE version=9",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap(),
            1
        );
        assert_eq!(
            j.conn
                .query_row("SELECT MAX(version) FROM schema_meta", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            9
        );
        assert!(explicit_indexes(&j.conn)
            .contains(&"idx_position_lots_symbol_account".to_owned()));
        assert_eq!(table_snapshot(&j.conn), migrated_snapshot);
        assert_eq!(pre_migration_backups(&db_path, 8, 9).len(), 1);
        drop(j);
        cleanup(&p);
    }

    #[test]
    fn fresh_db_gets_position_lots_index() {
        let p = tmpdb();
        let j = EventJournal::open(&p).unwrap();
        assert_eq!(
            j.conn
                .query_row("SELECT MAX(version) FROM schema_meta", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            9
        );
        assert!(explicit_indexes(&j.conn)
            .contains(&"idx_position_lots_symbol_account".to_owned()));
        let mut plan_stmt = j
            .conn
            .prepare(
                "EXPLAIN QUERY PLAN DELETE FROM position_lots WHERE symbol=?1 AND account_id=?2",
            )
            .unwrap();
        let plan: Vec<String> = plan_stmt
            .query_map(params!["TCS", 1], |r| r.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let plan_text = plan.join(" | ");
        assert_delete_uses_index(&plan_text);
        drop(plan_stmt);
        drop(j);
        cleanup(&p);
    }

    #[test]
    fn corrupted_database_rejected_on_open_and_restore() {
        let p = tmpdb();
        let db_path = p.with_extension("sqlite");
        let restored = p.with_file_name("corrupt-restored.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        std::fs::write(&db_path, b"not a valid sqlite database header!!").unwrap();
        assert!(EventJournal::open(&p).is_err());
        assert!(EventJournal::restore_to_new(&db_path, &restored).is_err());
        assert!(!restored.exists());
        cleanup(&p);
    }

    #[test]
    fn disk_full_simulation_max_page_count_rolls_back_cleanly() {
        let p = tmpdb();
        let mut j = EventJournal::open(&p).unwrap();
        j.record_session(SessionRecord {
            id: 1,
            name: "baseline".into(),
            account_id: None,
        })
        .unwrap();
        let page_count: i64 = j
            .conn
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap();
        j.conn
            .pragma_update(None, "max_page_count", page_count)
            .unwrap();
        let big = "Z".repeat(8192);
        let err = (|| -> Result<()> {
            let tx = j
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            for i in 0..50 {
                tx.execute(
                    "INSERT INTO audit_events (event_type, payload, classification) VALUES ('fill_stress', ?1, 'SIMULATION_ONLY')",
                    params![format!("{i}-{big}")],
                )?;
            }
            tx.commit()?;
            Ok(())
        })();
        assert!(err.is_err(), "expected SQLITE_FULL under max_page_count cap");
        let integrity: String = j
            .conn
            .query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
        assert_eq!(j.load_sessions().unwrap().len(), 1);
        drop(j);
        cleanup(&p);
    }

    #[test]
    fn concurrent_open_fails_closed_with_already_held() {
        let p = tmpdb();
        let j1 = EventJournal::open(&p).unwrap();
        let err = match EventJournal::open(&p) {
            Err(e) => e,
            Ok(_) => panic!("second concurrent open must fail closed"),
        };
        assert!(
            matches!(err, JournalError::Ownership(OwnershipError::AlreadyHeld)),
            "expected AlreadyHeld, got {err:?}"
        );
        drop(j1);
        cleanup(&p);
    }

    fn journal_snapshot(j: &EventJournal) -> Vec<String> {
        let mut out = Vec::new();
        out.push(format!("orders={:?}", j.load_orders().unwrap()));
        out.push(format!("fills={:?}", j.load_fills().unwrap()));
        out.push(format!("lots={:?}", j.load_lots().unwrap()));
        out.push(format!("ledger={:?}", j.load_ledger().unwrap()));
        out.push(format!("idem={:?}", j.load_idempotency().unwrap()));
        out.push(format!("risk={:?}", j.load_risk_state(1).unwrap()));
        out.push(format!("audit={:?}", j.load_audit_events(100).unwrap()));
        out
    }

    fn cached_fill_batch(j: &mut EventJournal, base: u64, lots: &mut Vec<LotRecord>) {
        j.record_audit("cache.batch.start", &format!("base-{base}")).unwrap();
        j.record_order_and_idempotency(
            &OrderRecord {
                id: base,
                session_id: 1,
                symbol: "TCS".into(),
                qty: 3,
                price: 100,
                status: "Accepted".into(),
                side: Some("Buy".into()),
                idempotency_key: Some(format!("k{base}")),
                filled_qty: 0,
                reserved_amount: 300,
                created_at_ns: base as i64,
                updated_at_ns: base as i64,
                reduce_only: None,
                fee_policy: FeePolicyVersion::LegacyShare20V1,
                bound_fee_model: None,
            },
            Some(&IdempotencyRecord {
                scope: "paper".into(),
                key: format!("k{base}"),
                order_id: Some(base),
                decision: "Accepted".into(),
            }),
            Some(&AccountSnapshot {
                account_id: 1,
                cash_balance: 1_000_000,
                realized_pnl: 0,
                cumulative_fees: 0,
                reserved_funds: 300,
            }),
        )
        .unwrap();
        let mut cash = 1_000_000i64;
        let mut fees = 0i64;
        for step in 0..3u64 {
            let fid = base * 1000 + step;
            let qty = 1 + step as i64;
            let fee = 10 * step as i64;
            let gross = qty * 100;
            cash -= gross + fee;
            fees += fee;
            let fill = FillRecord {
                id: PersistentEventIdentity(fid),
                order_id: base,
                qty,
                price: 100,
                classification: "SIMULATION_ONLY".into(),
                side: Some("Buy".into()),
                fee_amount: Some(fee),
                cumulative_qty: Some(qty),
                fee_components: None,
            };
            let ledger = LedgerEntry {
                id: fid,
                fill_id: fid,
                amount: gross,
                classification: "SIMULATION_ONLY".into(),
                fee_amount: Some(fee),
                cash_delta: Some(-(gross + fee)),
                realized_pnl_delta: Some(0),
                entry_kind: "BuyFill".into(),
            };
            let update = OrderStateUpdate {
                order_id: base,
                status: if step == 2 {
                    "Filled".into()
                } else {
                    "PartiallyFilled".into()
                },
                filled_qty: qty,
                reserved_amount: 0,
                updated_at_ns: base as i64 + step as i64,
            };
            let lot = LotRecord {
                fill_id: fid,
                session_id: 1,
                account_id: 1,
                symbol: "TCS".into(),
                qty_remaining: qty,
                unit_cost: 100,
                sequence: (base * 10 + step) as i64,
                extra_cost_qty: 0,
            };
            lots.push(lot);
            j.record_fill_and_ledger_and_update_order(
                &fill,
                &ledger,
                &update,
                &AccountSnapshot {
                    account_id: 1,
                    cash_balance: cash,
                    realized_pnl: 0,
                    cumulative_fees: fees,
                    reserved_funds: 0,
                },
                "TCS",
                lots.as_slice(),
                Some(&RiskStateRecord {
                    session_id: 1,
                    emergency_locked: false,
                    daily_realized_pnl: 0,
                    realized_pnl: 0,
                    max_peak_equity: 1_000_000,
                    max_cost_basis_equity: 1_000_000,
                    cash_balance: cash,
                    reserved_funds: 0,
                    cumulative_fees: fees,
                }),
            )
            .unwrap();
        }
        j.record_audit("cache.batch.end", &format!("base-{base}")).unwrap();
    }

    #[test]
    fn prepared_statement_cache_round_trip_parity_and_settings() {
        let p = tmpdb();
        let mut j = EventJournal::open(&p).unwrap();
        let synchronous: i64 = j.conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
        assert_eq!(synchronous, 2, "synchronous must be FULL");
        let journal_mode: String = j.conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(journal_mode.to_lowercase(), "wal");
        let foreign_keys: i64 = j.conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
        assert_eq!(foreign_keys, 1);

        j.record_account(&AccountRecord {
            id: 1,
            name: "paper".into(),
            starting_capital: 1_000_000,
            cash_balance: 1_000_000,
            realized_pnl: 0,
            cumulative_fees: 0,
            reserved_funds: 0,
        })
        .unwrap();
        j.record_session(SessionRecord {
            id: 1,
            name: "cache-test".into(),
            account_id: Some(1),
        })
        .unwrap();

        let mut lots = Vec::new();
        cached_fill_batch(&mut j, 1, &mut lots);
        cached_fill_batch(&mut j, 2, &mut lots);
        let after_writes = journal_snapshot(&j);

        drop(j);
        let mut j = EventJournal::open(&p).unwrap();
        assert_eq!(
            after_writes,
            journal_snapshot(&j),
            "cached writes must survive reopen unchanged"
        );
        assert_eq!(j.load_orders().unwrap().len(), 2);
        assert_eq!(j.load_fills().unwrap().len(), 6);
        assert_eq!(j.load_lots().unwrap().len(), 6);
        assert_eq!(j.load_ledger().unwrap().len(), 6);
        assert_eq!(j.load_idempotency().unwrap().len(), 2);
        assert_eq!(j.load_audit_events(100).unwrap().len(), 4);

        cached_fill_batch(&mut j, 3, &mut lots);
        assert_eq!(j.load_orders().unwrap().len(), 3);
        assert_eq!(j.load_fills().unwrap().len(), 9);
        assert_eq!(j.load_lots().unwrap().len(), 9);
        assert_eq!(j.load_ledger().unwrap().len(), 9);
        assert_eq!(j.load_audit_events(100).unwrap().len(), 6);
        cleanup(&p);
    }

    #[test]
    fn cached_writes_after_schema_migration_are_clean() {
        let p = tmpdb();
        let db_path = p.with_extension("sqlite");
        {
            let mut j = EventJournal::open(&p).unwrap();
            j.record_session(SessionRecord {
                id: 1,
                name: "migration".into(),
                account_id: None,
            })
            .unwrap();
            j.record_order(OrderRecord {
                id: 1,
                session_id: 1,
                symbol: "TCS".into(),
                qty: 10,
                price: 100,
                status: "PartiallyFilled".into(),
                side: Some("Buy".into()),
                idempotency_key: Some("k1".into()),
                filled_qty: 5,
                reserved_amount: 600,
                created_at_ns: 1,
                updated_at_ns: 2,
                reduce_only: None,
                fee_policy: FeePolicyVersion::LegacyShare20V1,
                bound_fee_model: None,
            })
            .unwrap();
            j.record_fill_and_ledger(
                FillRecord {
                    id: PersistentEventIdentity(1),
                    order_id: 1,
                    qty: 5,
                    price: 100,
                    classification: "SIMULATION_ONLY".into(),
                    side: Some("Buy".into()),
                    fee_amount: Some(100),
                    cumulative_qty: Some(5),
                    fee_components: None,
                },
                LedgerEntry {
                    id: 1,
                    fill_id: 1,
                    amount: 500,
                    classification: "SIMULATION_ONLY".into(),
                    fee_amount: Some(100),
                    cash_delta: Some(-600),
                    realized_pnl_delta: Some(0),
                    entry_kind: "BuyFill".into(),
                },
            )
            .unwrap();
            j.save_risk_state(&RiskStateRecord {
                session_id: 1,
                emergency_locked: false,
                daily_realized_pnl: 0,
                realized_pnl: 0,
                max_peak_equity: 1000,
                max_cost_basis_equity: 1000,
                cash_balance: 999_400,
                reserved_funds: 600,
                cumulative_fees: 100,
            })
            .unwrap();
        }
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "ALTER TABLE orders DROP COLUMN reduce_only;
                 ALTER TABLE position_lots DROP COLUMN extra_cost_qty;
                 ALTER TABLE fills DROP COLUMN fee_components;
                 DELETE FROM schema_meta WHERE version > 3;
                 INSERT INTO schema_meta (version, applied_at) VALUES (3, 'v3');",
            )
            .unwrap();
        }
        let mut j = EventJournal::open(&p).unwrap();
        let version: i64 = j
            .conn
            .query_row("SELECT MAX(version) FROM schema_meta", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(j.load_orders().unwrap().len(), 1);
        assert_eq!(j.load_fills().unwrap().len(), 1);
        j.record_account(&AccountRecord {
            id: 1,
            name: "paper".into(),
            starting_capital: 1_000_000,
            cash_balance: 0,
            realized_pnl: 0,
            cumulative_fees: 0,
            reserved_funds: 0,
        })
        .unwrap();

        j.record_audit("migration.smoke", "post-migration").unwrap();
        j.record_order_and_idempotency(
            &OrderRecord {
                id: 2,
                session_id: 1,
                symbol: "TCS".into(),
                qty: 3,
                price: 200,
                status: "Accepted".into(),
                side: Some("Buy".into()),
                idempotency_key: Some("k2".into()),
                filled_qty: 0,
                reserved_amount: 600,
                created_at_ns: 3,
                updated_at_ns: 3,
                reduce_only: None,
                fee_policy: FeePolicyVersion::LegacyShare20V1,
                bound_fee_model: None,
            },
            Some(&IdempotencyRecord {
                scope: "paper".into(),
                key: "k2".into(),
                order_id: Some(2),
                decision: "Accepted".into(),
            }),
            Some(&AccountSnapshot {
                account_id: 1,
                cash_balance: 999_400,
                realized_pnl: 0,
                cumulative_fees: 100,
                reserved_funds: 600,
            }),
        )
        .unwrap();

        let fid = PersistentEventIdentity(2);
        j.record_fill_and_ledger_and_update_order(
            &FillRecord {
                id: fid,
                order_id: 2,
                qty: 3,
                price: 200,
                classification: "SIMULATION_ONLY".into(),
                side: Some("Buy".into()),
                fee_amount: Some(60),
                cumulative_qty: Some(3),
                fee_components: None,
            },
            &LedgerEntry {
                id: 2,
                fill_id: 2,
                amount: 600,
                classification: "SIMULATION_ONLY".into(),
                fee_amount: Some(60),
                cash_delta: Some(-660),
                realized_pnl_delta: Some(0),
                entry_kind: "BuyFill".into(),
            },
            &OrderStateUpdate {
                order_id: 2,
                status: "Filled".into(),
                filled_qty: 3,
                reserved_amount: 0,
                updated_at_ns: 4,
            },
            &AccountSnapshot {
                account_id: 1,
                cash_balance: 998_740,
                realized_pnl: 0,
                cumulative_fees: 160,
                reserved_funds: 0,
            },
            "TCS",
            &[LotRecord {
                fill_id: fid.0,
                session_id: 1,
                account_id: 1,
                symbol: "TCS".into(),
                qty_remaining: 3,
                unit_cost: 220,
                sequence: 2,
                extra_cost_qty: 0,
            }],
            Some(&RiskStateRecord {
                session_id: 1,
                emergency_locked: false,
                daily_realized_pnl: 0,
                realized_pnl: 0,
                max_peak_equity: 1000,
                max_cost_basis_equity: 1000,
                cash_balance: 998_740,
                reserved_funds: 0,
                cumulative_fees: 160,
            }),
        )
        .unwrap();

        j.record_order_and_idempotency(
            &OrderRecord {
                id: 3,
                session_id: 1,
                symbol: "INFY".into(),
                qty: 2,
                price: 300,
                status: "Accepted".into(),
                side: Some("Buy".into()),
                idempotency_key: Some("k3".into()),
                filled_qty: 0,
                reserved_amount: 600,
                created_at_ns: 5,
                updated_at_ns: 5,
                reduce_only: None,
                fee_policy: FeePolicyVersion::LegacyShare20V1,
                bound_fee_model: None,
            },
            Some(&IdempotencyRecord {
                scope: "paper".into(),
                key: "k3".into(),
                order_id: Some(3),
                decision: "Accepted".into(),
            }),
            Some(&AccountSnapshot {
                account_id: 1,
                cash_balance: 998_740,
                realized_pnl: 0,
                cumulative_fees: 160,
                reserved_funds: 600,
            }),
        )
        .unwrap();

        let cohort = MatcherCohortRecord {
            run_id: 1,
            cohort_seq: 1,
            dataset_sha256: "c".repeat(64),
            receive_ms: 7,
            symbol: "INFY".into(),
            fills_committed: 1,
        };
        let cohort_fill = FillRecord {
            id: PersistentEventIdentity(4),
            order_id: 3,
            qty: 2,
            price: 300,
            classification: "SIMULATION_ONLY".into(),
            side: Some("Buy".into()),
            fee_amount: Some(40),
            cumulative_qty: Some(2),
            fee_components: None,
        };
        let cohort_ledger = LedgerEntry {
            id: 4,
            fill_id: 4,
            amount: 600,
            classification: "SIMULATION_ONLY".into(),
            fee_amount: Some(40),
            cash_delta: Some(-640),
            realized_pnl_delta: Some(0),
            entry_kind: "BuyFill".into(),
        };
        let cohort_update = OrderStateUpdate {
            order_id: 3,
            status: "Filled".into(),
            filled_qty: 2,
            reserved_amount: 0,
            updated_at_ns: 6,
        };
        j.record_matcher_cohort_and_fills(
            &cohort,
            &[CohortFillBundle {
                fill: &cohort_fill,
                ledger: &cohort_ledger,
                order_update: &cohort_update,
                account: &AccountSnapshot {
                    account_id: 1,
                    cash_balance: 998_100,
                    realized_pnl: 0,
                    cumulative_fees: 200,
                    reserved_funds: 0,
                },
                lots_symbol: "INFY",
                lots_for_symbol: &[],
                risk: Some(&RiskStateRecord {
                    session_id: 1,
                    emergency_locked: false,
                    daily_realized_pnl: 0,
                    realized_pnl: 0,
                    max_peak_equity: 1000,
                    max_cost_basis_equity: 1000,
                    cash_balance: 998_100,
                    reserved_funds: 0,
                    cumulative_fees: 200,
                }),
            }],
        )
        .unwrap();

        assert_eq!(j.load_orders().unwrap().len(), 3);
        assert_eq!(j.load_fills().unwrap().len(), 3);
        assert_eq!(j.load_ledger().unwrap().len(), 3);
        assert_eq!(j.load_idempotency().unwrap().len(), 2);
        assert_eq!(j.load_audit_events(100).unwrap().len(), 1);
        assert_eq!(j.load_lots().unwrap().len(), 1, "INFY cohort must not disturb TCS lots");
        let risk = j.load_risk_state(1).unwrap().unwrap();
        assert_eq!(
            (risk.cash_balance, risk.reserved_funds, risk.cumulative_fees),
            (998_100, 0, 200)
        );
        drop(j);
        let j = EventJournal::open(&p).unwrap();
        assert_eq!(j.load_orders().unwrap().len(), 3);
        assert_eq!(j.load_fills().unwrap().len(), 3);
        assert_eq!(j.load_ledger().unwrap().len(), 3);
        assert_eq!(j.load_audit_events(100).unwrap().len(), 1);
        assert_eq!(j.load_lots().unwrap().len(), 1);
        cleanup(&p);
    }

    // ---- OPT-P0-04C: bounded keyset pagination regression coverage ----

    /// Seed `count` sequential legacy-policy orders (ids `1..=count`) beneath a
    /// single account/session so the `orders.session_id` foreign key holds.
    fn seed_paged_orders(j: &mut EventJournal, count: u64) {
        j.record_account(&AccountRecord {
            id: 1,
            name: "paged".into(),
            starting_capital: 1_000_000,
            cash_balance: 1_000_000,
            realized_pnl: 0,
            cumulative_fees: 0,
            reserved_funds: 0,
        })
        .unwrap();
        j.record_session(SessionRecord {
            id: 1,
            name: "paged".into(),
            account_id: Some(1),
        })
        .unwrap();
        for id in 1..=count {
            j.record_order(OrderRecord {
                id,
                session_id: 1,
                symbol: format!("SYM{id}"),
                qty: 1,
                price: 100,
                status: "New".into(),
                side: Some("Buy".into()),
                idempotency_key: None,
                filled_qty: 0,
                reserved_amount: 0,
                created_at_ns: id as i64,
                updated_at_ns: id as i64,
                reduce_only: None,
                fee_policy: FeePolicyVersion::LegacyShare20V1,
                bound_fee_model: None,
            })
            .unwrap();
        }
    }

    fn page_ids(page: &[OrderRecord]) -> Vec<u64> {
        page.iter().map(|o| o.id).collect()
    }

    #[test]
    fn keyset_pagination_pages_descending_without_gaps_or_duplicates() {
        let p = tmpdb();
        let mut j = EventJournal::open(&p).unwrap();
        seed_paged_orders(&mut j, 5);

        let first = j.load_orders_page(None, 2).unwrap();
        assert_eq!(page_ids(&first), vec![5, 4], "first page is newest-first");

        let second = j.load_orders_page(Some(4), 2).unwrap();
        assert_eq!(page_ids(&second), vec![3, 2], "cursor resumes strictly below 4");

        let third = j.load_orders_page(Some(2), 2).unwrap();
        assert_eq!(page_ids(&third), vec![1]);

        let exhausted = j.load_orders_page(Some(1), 2).unwrap();
        assert!(
            exhausted.is_empty(),
            "a cursor past the oldest row yields no further rows"
        );

        let mut collected = page_ids(&first);
        collected.extend(page_ids(&second));
        collected.extend(page_ids(&third));
        assert_eq!(
            collected,
            vec![5, 4, 3, 2, 1],
            "concatenated pages form a total order with no gaps"
        );
        let mut unique = collected.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(
            unique.len(),
            collected.len(),
            "no duplicate rows may appear across pages"
        );
        cleanup(&p);
    }

    #[test]
    fn keyset_page_limit_is_clamped_and_pages_large_dataset() {
        let p = tmpdb();
        let mut j = EventJournal::open(&p).unwrap();
        seed_paged_orders(&mut j, 201);

        assert_eq!(
            j.load_orders_page(None, 0).unwrap().len(),
            1,
            "a zero limit clamps up to a single row"
        );

        let capped = j.load_orders_page(None, usize::MAX).unwrap();
        assert_eq!(
            capped.len(),
            200,
            "an unbounded request clamps down to MAX_ORDERS_PAGE_LIMIT"
        );
        assert_eq!(
            capped.first().unwrap().id,
            201,
            "the capped page still starts at the newest id"
        );
        assert_eq!(
            capped.last().unwrap().id,
            2,
            "200 newest ids span 201..=2 with no overlap"
        );

        let tail = j.load_orders_page(Some(2), 200).unwrap();
        assert_eq!(
            page_ids(&tail),
            vec![1],
            "the final page holds exactly the oldest row"
        );
        cleanup(&p);
    }

    #[test]
    fn keyset_invalid_cursor_and_empty_journal_are_handled() {
        let p = tmpdb();
        let j = EventJournal::open(&p).unwrap();
        assert!(j.load_orders_page(None, 10).unwrap().is_empty());
        assert!(
            j.load_orders_page(Some(1), 10).unwrap().is_empty(),
            "cursoring an empty journal returns an empty page, not an error"
        );

        assert!(
            j.load_orders_page(Some(0), 10).is_err(),
            "zero is outside the positive persistent identity domain"
        );
        assert!(
            j.load_orders_page(Some(u64::MAX), 10).is_err(),
            "a cursor above the i64 identity domain must fail closed"
        );
        cleanup(&p);
    }

    #[test]
    fn keyset_pagination_is_stable_across_reopen() {
        let p = tmpdb();
        {
            let mut j = EventJournal::open(&p).unwrap();
            seed_paged_orders(&mut j, 4);
        }
        let j = EventJournal::open(&p).unwrap();
        let page = j.load_orders_page(None, 3).unwrap();
        assert_eq!(
            page_ids(&page),
            vec![4, 3, 2],
            "newest-first ordering is durable across reopen"
        );
        let page2 = j.load_orders_page(Some(2), 3).unwrap();
        assert_eq!(page_ids(&page2), vec![1]);
        cleanup(&p);
    }

    #[test]
    fn keyset_cursor_bounds_and_non_contiguous_resume_prevent_duplicates() {
        let p = tmpdb();
        let mut j = EventJournal::open(&p).unwrap();
        seed_paged_orders(&mut j, 5);

        // A cursor equal to the newest id resumes strictly below it (`id <`).
        assert_eq!(
            page_ids(&j.load_orders_page(Some(5), 2).unwrap()),
            vec![4, 3],
            "a cursor at the newest id resumes strictly below it"
        );
        // A stale cursor above the maximum id is a valid bound that yields the
        // newest page, matching an unbounded first page.
        assert_eq!(
            page_ids(&j.load_orders_page(Some(100), 2).unwrap()),
            vec![5, 4],
            "a cursor above the maximum id returns the newest page"
        );

        // Non-contiguous keyset resumes must not gap or re-emit a seen row.
        let first = page_ids(&j.load_orders_page(None, 2).unwrap());
        let second = page_ids(&j.load_orders_page(Some(4), 2).unwrap());
        let third = page_ids(&j.load_orders_page(Some(2), 2).unwrap());
        let mut all = first.clone();
        all.extend(second.iter());
        all.extend(third.iter());
        assert_eq!(
            all,
            vec![5, 4, 3, 2, 1],
            "resumed keyset pages cover the full order without gaps"
        );
        let mut deduped = all.clone();
        deduped.sort_unstable();
        deduped.dedup();
        assert_eq!(
            deduped.len(),
            all.len(),
            "no duplicate ids may appear across resumed pages"
        );
        cleanup(&p);
    }

    #[test]
    fn keyset_decode_fails_closed_on_tampered_fee_metadata() {
        let p = tmpdb();
        let mut j = EventJournal::open(&p).unwrap();
        seed_paged_orders(&mut j, 0); // account + session only

        // Relax the write-time fee CHECK to simulate a tampered/corrupt database
        // and prove the read path refuses to surface a mis-modelled order.
        j.conn
            .execute_batch("PRAGMA ignore_check_constraints = ON")
            .unwrap();
        let relaxed: i64 = j
            .conn
            .query_row("PRAGMA ignore_check_constraints", [], |r| r.get(0))
            .unwrap_or(0);
        if relaxed != 1 {
            // This SQLite build will not relax the CHECK, so the corrupt state
            // is unreachable via writes. Prove the write-time CHECK rejects the
            // same row rather than passing vacuously.
            let rejected = j
                .conn
                .execute(
                    "INSERT INTO orders (id, session_id, symbol, qty, price, status, classification, side, idempotency_key, filled_qty, reserved_amount, created_at_ns, updated_at_ns, reduce_only, fee_policy, bound_fee_model_json) \
                     VALUES (1, 1, 'TCS', 10, 100, 'New', 'SIMULATION_ONLY', 'Buy', NULL, 0, 0, 0, 0, 0, 2, NULL)",
                    [],
                )
                .is_err();
            assert!(
                rejected,
                "write-time fee CHECK must reject a code-2 policy without a bound model"
            );
            cleanup(&p);
            return;
        }

        j.conn
            .execute(
                "INSERT INTO orders (id, session_id, symbol, qty, price, status, classification, side, idempotency_key, filled_qty, reserved_amount, created_at_ns, updated_at_ns, reduce_only, fee_policy, bound_fee_model_json) \
                 VALUES (1, 1, 'TCS', 10, 100, 'New', 'SIMULATION_ONLY', 'Buy', NULL, 0, 0, 0, 0, 0, 2, NULL)",
                [],
            )
            .unwrap();
        j.conn
            .execute_batch("PRAGMA ignore_check_constraints = OFF")
            .unwrap();

        assert!(
            j.load_orders_page(None, 10).is_err(),
            "code-2 policy without a bound model must fail closed"
        );
        assert!(
            j.load_orders_page(Some(2), 10).is_err(),
            "cursor pages that include the tampered row must also fail closed"
        );
        cleanup(&p);
    }
}
