use super::{
    ownership, reject_reparse_components, EventJournal, JournalError, OwnershipGuard, Result,
    SCHEMA_VERSION,
};
use rusqlite::{
    backup::{Backup, StepResult},
    params, Connection, OpenFlags,
};
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

static PRE_MIG_SEQ: AtomicU64 = AtomicU64::new(1);

const BACKUP_TIMEOUT: Duration = Duration::from_secs(30);
const PAGES_PER_STEP: i32 = 128;

impl EventJournal {
    /// Copy a coherent committed database snapshot, including pages in the WAL.
    /// The destination must be a new absolute .sqlite path in an existing local
    /// directory. The live account remains under this journal's ownership.
    pub fn backup_to(&self, destination: &Path) -> Result<()> {
        copy_database(&self.conn, destination)
    }

    /// Create a verified standalone snapshot via SQLite `VACUUM INTO`.
    /// Never overwrites an existing file and refuses unsafe/reparse paths.
    pub fn vacuum_into_backup(&self, destination: &Path) -> Result<()> {
        validate_path(destination)?;
        if destination.exists() {
            return Err(JournalError::Constraint(
                "backup destination already exists".into(),
            ));
        }
        let plain = ownership::without_verbatim_prefix(destination);
        let dest_str = plain
            .to_str()
            .ok_or_else(|| JournalError::Constraint("backup path must be valid UTF-8".into()))?;
        self.conn.execute("VACUUM INTO ?1", params![dest_str])?;
        let check = Connection::open_with_flags(&plain, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        check.pragma_update(None, "trusted_schema", "OFF")?;
        verify_database(&check)?;
        Ok(())
    }

    /// Validate a closed backup and restore to a NEW database. The caller must
    /// separately reconcile its restored account before enabling any admission.
    /// Existing files, including the operational journal, are never overwritten.
    pub fn restore_to_new(backup: &Path, destination: &Path) -> Result<()> {
        validate_path(backup)?;
        let canonical = fs::canonicalize(backup)?;
        let owner = OwnershipGuard::acquire(&canonical)?;
        let source =
            Connection::open_with_flags(owner.canonical_db(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        source.pragma_update(None, "trusted_schema", "OFF")?;
        verify_database(&source)?;
        copy_database(&source, destination)
    }
}

fn validate_path(path: &Path) -> Result<()> {
    if !path.is_absolute() || path.extension().and_then(|e| e.to_str()) != Some("sqlite") {
        return Err(JournalError::Constraint(
            "backup path must be an absolute .sqlite file".into(),
        ));
    }
    reject_reparse_components(path)?;
    Ok(())
}

fn verify_database_with_min_version(connection: &Connection, min_version: i64) -> Result<()> {
    let version: i64 =
        connection.query_row("SELECT MAX(version) FROM schema_meta", [], |row| row.get(0))?;
    if !(min_version..=SCHEMA_VERSION).contains(&version) {
        return Err(JournalError::BadSchema(version));
    }
    let integrity: String =
        connection.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
    if integrity != "ok" {
        return Err(JournalError::Constraint(
            "backup integrity check failed".into(),
        ));
    }
    let mut check = connection.prepare("PRAGMA foreign_key_check")?;
    if check.query([])?.next()?.is_some() {
        return Err(JournalError::Constraint(
            "backup foreign key check failed".into(),
        ));
    }
    Ok(())
}

fn verify_database(connection: &Connection) -> Result<()> {
    verify_database_with_min_version(connection, 4)
}

/// Snapshot an existing database before applying any schema migration.
/// Creates a unique sibling file so repeated attempts never collide or overwrite.
pub(crate) fn pre_migration_vacuum_backup(
    conn: &Connection,
    canonical_db: &Path,
    from_version: i64,
) -> Result<PathBuf> {
    let plain_db = ownership::without_verbatim_prefix(canonical_db);
    let parent = plain_db
        .parent()
        .ok_or_else(|| JournalError::Constraint("database path has no parent directory".into()))?;
    let stem = plain_db
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| JournalError::Constraint("database stem must be valid UTF-8".into()))?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = PRE_MIG_SEQ.fetch_add(1, Ordering::Relaxed);
    let backup_path = parent.join(format!(
        "{stem}.pre-v{from_version}-to-v{SCHEMA_VERSION}-{nanos}-{seq}.backup.sqlite"
    ));
    validate_path(&backup_path)?;
    let dest_str = backup_path
        .to_str()
        .ok_or_else(|| JournalError::Constraint("backup path must be valid UTF-8".into()))?;
    conn.execute("VACUUM INTO ?1", params![dest_str])?;
    let check = Connection::open_with_flags(&backup_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    check.pragma_update(None, "trusted_schema", "OFF")?;
    verify_database_with_min_version(&check, 1)?;
    Ok(backup_path)
}

fn copy_database(source: &Connection, destination: &Path) -> Result<()> {
    validate_path(destination)?;
    // Reserve the destination atomically. Any pre-existing file, even an empty
    // one, is an error. Keep a handle that prevents replacement on Windows.
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0x01 | 0x02);
    }
    let file = options.open(destination)?;
    ownership::require_single_link(&file)?;
    let canonical = fs::canonicalize(destination)?;
    let _owner = OwnershipGuard::acquire(&canonical)?;
    let mut output = Connection::open_with_flags(&canonical, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    output.pragma_update(None, "synchronous", "FULL")?;
    output.pragma_update(None, "trusted_schema", "OFF")?;
    {
        let backup = Backup::new(source, &mut output)?;
        let started = Instant::now();
        loop {
            match backup.step(PAGES_PER_STEP)? {
                StepResult::Done => break,
                StepResult::More => {}
                _ => thread::sleep(Duration::from_millis(10)),
            }
            if started.elapsed() >= BACKUP_TIMEOUT {
                return Err(JournalError::Constraint(
                    "database backup deadline exceeded".into(),
                ));
            }
        }
    }
    // A backup produced from a WAL database must be independently reopenable
    // without depending on WAL or SHM files alongside the source.
    output.pragma_update(None, "journal_mode", "DELETE")?;
    verify_database(&output)?;
    output.close().map_err(|(_, error)| error)?;
    file.sync_all()?;
    Ok(())
}
