//! Exclusive ownership guard for mutable journals.
//!
//! Database is the durable emergency authority. This module provides a
//! Windows-supported OS ownership guard keyed to the canonical database
//! path. It fails closed for reparse/hardlink aliases and must be acquired
//! before any mutable OMS/recovery work. Acquisition takes an exclusive OS
//! lock (`File::try_lock`) on a sibling `<db>.ownership.lock` file and holds
//! that handle for the guard's lifetime; the OS releases the lock when the
//! handle closes or the owning process exits. A competing process (or a
//! second handle in this process) fails closed with
//! `OwnershipError::AlreadyHeld`. No second durable append/reconcile log is
//! introduced; no unlock is added; preexisting emergency protection is
//! never removed.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct OwnershipGuard {
    pub canonical_db: PathBuf,
    _lock_file: fs::File,
    _database_file: fs::File,
}

#[derive(Debug, thiserror::Error)]
pub enum OwnershipError {
    #[error("path is not canonical or contains reparse/hardlink alias")]
    AliasRejected,
    #[error("unsafe database location rejected: {0}")]
    UnsafeLocation(String),
    #[error("database ownership already held by another live guard")]
    AlreadyHeld,
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("id conversion overflow")]
    IdOverflow,
}

impl OwnershipGuard {
    /// Acquire ownership keyed to the canonical database path. Fails closed
    /// on any alias/reparse/hardlink detection.
    pub fn acquire(db_path: &Path) -> Result<Self, OwnershipError> {
        reject_reparse_components(db_path)?;
        let canonical = fs::canonicalize(db_path).map_err(|_| OwnershipError::AliasRejected)?;
        // Fail closed unless the input is absolute and names the canonical
        // file itself. The verbatim (`\\?\`) spelling of the same canonical
        // path is accepted; any other spelling (relative, `.`/`..`
        // components, junction/symlink/hardlink alias) is rejected.
        let stripped = without_verbatim_prefix(&canonical);
        if !db_path.is_absolute()
            || (db_path != canonical.as_path() && db_path != stripped.as_path())
        {
            return Err(OwnershipError::AliasRejected);
        }
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ | FILE_SHARE_WRITE, excluding deletion or replacement.
            options.share_mode(0x01 | 0x02);
        }
        let database_file = options.open(&canonical)?;
        require_single_link(&database_file)?;
        // Hold an exclusive OS lock for the guard's lifetime. The dedicated
        // sibling lock file keeps the lock off the SQLite database itself.
        // `try_lock` is non-blocking: contention fails closed immediately.
        let lock_path = lock_path_for(&canonical);
        reject_reparse_components(&lock_path)?;
        options.write(true).create(true).truncate(false);
        let lock_file = options.open(lock_path)?;
        require_single_link(&lock_file)?;
        lock_file.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => OwnershipError::AlreadyHeld,
            other => OwnershipError::Io(io::Error::other(format!(
                "ownership lock failed: {other:?}"
            ))),
        })?;
        Ok(Self {
            canonical_db: canonical,
            _lock_file: lock_file,
            _database_file: database_file,
        })
    }

    pub fn canonical_db(&self) -> &Path {
        &self.canonical_db
    }
}

/// Reject network/UNC shares and cloud-synchronized directories (OneDrive,
/// Dropbox, Google Drive, iCloud Drive) that can corrupt SQLite WAL databases.
pub fn reject_unsafe_location(path: &Path) -> Result<(), OwnershipError> {
    let raw = path.to_string_lossy();
    let is_verbatim_unc = raw
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\?\UNC\"));
    let is_plain_unc = raw.starts_with(r"\\") && !raw.starts_with(r"\\?\");
    let is_slash_unc = raw.starts_with("//");
    if is_verbatim_unc || is_plain_unc || is_slash_unc {
        return Err(OwnershipError::UnsafeLocation(
            "network/UNC path not permitted for SQLite WAL journal".into(),
        ));
    }
    for comp in path.components() {
        if let std::path::Component::Prefix(prefix) = comp {
            match prefix.kind() {
                std::path::Prefix::UNC(_, _) | std::path::Prefix::VerbatimUNC(_, _) => {
                    return Err(OwnershipError::UnsafeLocation(
                        "UNC prefix not permitted for SQLite WAL journal".into(),
                    ));
                }
                _ => {}
            }
        }
        let lower = comp.as_os_str().to_string_lossy().to_ascii_lowercase();
        if lower == "onedrive"
            || lower.starts_with("onedrive - ")
            || lower == "dropbox"
            || lower == "google drive"
            || lower == "icloud drive"
            || lower == "iclouddrive"
        {
            return Err(OwnershipError::UnsafeLocation(format!(
                "cloud-synchronized directory '{lower}' not permitted"
            )));
        }
    }
    let normalized = raw.replace('\\', "/").to_ascii_lowercase();
    for env_key in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        if let Ok(val) = std::env::var(env_key) {
            let trimmed = val.trim().replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
            if !trimmed.is_empty()
                && (normalized == trimmed
                    || normalized
                        .strip_prefix(&trimmed)
                        .map(|rest| rest.starts_with('/'))
                        .unwrap_or(false))
            {
                return Err(OwnershipError::UnsafeLocation(format!(
                    "path resides under {env_key} sync root"
                )));
            }
        }
    }
    Ok(())
}

/// Validate the caller's path before canonicalization erases alias components.
pub fn reject_reparse_components(path: &Path) -> Result<(), OwnershipError> {
    reject_unsafe_location(path)?;
    if path.components().any(|part| part == std::path::Component::ParentDir) {
        return Err(OwnershipError::AliasRejected);
    }
    let absolute = std::path::absolute(path)?;
    for component in absolute.ancestors() {
        let meta = match fs::symlink_metadata(component) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if meta.file_type().is_symlink() {
            return Err(OwnershipError::AliasRejected);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x0400 != 0 {
                return Err(OwnershipError::AliasRejected);
            }
        }
    }
    Ok(())
}

pub(crate) fn require_single_link(file: &fs::File) -> Result<(), OwnershipError> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(OwnershipError::AliasRejected);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x0400 != 0
            || winapi_util::file::information(file)?.number_of_links() != 1
        {
            return Err(OwnershipError::AliasRejected);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(OwnershipError::AliasRejected);
        }
    }
    Ok(())
}

pub(crate) fn without_verbatim_prefix(canonical: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = canonical.to_str() {
            if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(rest);
            }
        }
    }
    canonical.to_path_buf()
}

fn lock_path_for(canonical_db: &Path) -> PathBuf {
    let mut lock = canonical_db.as_os_str().to_os_string();
    lock.push(".ownership.lock");
    PathBuf::from(lock)
}

/// Checked conversion for IDs that must not silently truncate.
pub fn checked_u128_to_u64(id: u128) -> Result<u64, OwnershipError> {
    u64::try_from(id).map_err(|_| OwnershipError::IdOverflow)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    #[test]
    fn acquire_rejects_nonexistent() {
        let p = std::env::temp_dir().join("no-such-db-ownership-test");
        assert!(OwnershipGuard::acquire(&p).is_err());
    }

    #[test]
    fn acquire_accepts_canonical_file() {
        let dir = std::env::temp_dir().join(format!("own-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("db.sqlite");
        let mut f = File::create(&db).unwrap();
        f.write_all(b"x").unwrap();
        let canon = fs::canonicalize(&db).unwrap();
        let g = OwnershipGuard::acquire(&canon).unwrap();
        assert_eq!(g.canonical_db(), canon.as_path());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_db(tag: &str) -> (PathBuf, PathBuf) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("own-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("db.sqlite");
        std::fs::write(&db, b"x").unwrap();
        let canon = fs::canonicalize(&db).unwrap();
        (dir, canon)
    }

    #[test]
    fn second_acquire_rejected_while_held_and_reacquire_after_drop() {
        let (dir, canon) = temp_db("held");
        let guard = OwnershipGuard::acquire(&canon).unwrap();
        match OwnershipGuard::acquire(&canon) {
            Err(OwnershipError::AlreadyHeld) => {}
            other => panic!("expected AlreadyHeld while held, got {other:?}"),
        }
        drop(guard);
        let guard = OwnershipGuard::acquire(&canon).unwrap();
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_both_names_of_a_hardlinked_database() {
        let (dir, canonical) = temp_db("hardlink");
        let alias = dir.join("alias.sqlite");
        fs::hard_link(&canonical, &alias).unwrap();
        for path in [&canonical, &fs::canonicalize(&alias).unwrap()] {
            assert!(matches!(OwnershipGuard::acquire(path), Err(OwnershipError::AliasRejected)));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    const CHILD_DB_ENV: &str = "VAJRA_OWNERSHIP_TEST_CHILD_DB";
    const CHILD_READY_ENV: &str = "VAJRA_OWNERSHIP_TEST_CHILD_READY";
    const CHILD_RELEASE_ENV: &str = "VAJRA_OWNERSHIP_TEST_CHILD_RELEASE";

    /// Child-process entry for `competing_process_acquire_rejected_until_child_exits`.
    /// No-op unless the parent test spawned this binary with the child env
    /// vars set; then acquires the guard, signals readiness, and holds it
    /// until the release file appears (bounded).
    #[test]
    fn competing_process_child_holds_guard() {
        let Ok(db) = std::env::var(CHILD_DB_ENV) else {
            return;
        };
        let ready =
            PathBuf::from(std::env::var(CHILD_READY_ENV).expect("child ready env must be set"));
        let release =
            PathBuf::from(std::env::var(CHILD_RELEASE_ENV).expect("child release env must be set"));
        let guard = OwnershipGuard::acquire(Path::new(&db)).expect("child must acquire guard");
        std::fs::write(&ready, b"ready").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !release.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(guard);
    }

    #[test]
    fn competing_process_acquire_rejected_until_child_exits() {
        let (dir, canon) = temp_db("competing");
        let ready = dir.join("child.ready");
        let release = dir.join("child.release");
        let exe = std::env::current_exe().unwrap();
        let mut child = std::process::Command::new(exe)
            .arg("ownership::tests::competing_process_child_holds_guard")
            .arg("--exact")
            .arg("--nocapture")
            .env(CHILD_DB_ENV, &canon)
            .env(CHILD_READY_ENV, &ready)
            .env(CHILD_RELEASE_ENV, &release)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !ready.exists() {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("competing-process child exited before ready: {status}");
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("competing-process child did not signal ready");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        match OwnershipGuard::acquire(&canon) {
            Err(OwnershipError::AlreadyHeld) => {}
            other => panic!("expected AlreadyHeld against child process, got {other:?}"),
        }
        child.kill().unwrap();
        let reap_deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if std::time::Instant::now() >= reap_deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("competing-process child leaked after release");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let guard = OwnershipGuard::acquire(&canon).unwrap();
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn checked_conversion_rejects_overflow() {
        assert!(checked_u128_to_u64(u128::MAX).is_err());
        assert_eq!(checked_u128_to_u64(42).unwrap(), 42);
    }

    #[test]
    fn reject_unsafe_location_handles_multibyte_utf8_at_byte_8_without_panic() {
        // 'é' is 2 bytes (0xC3 0xA9), so byte index 8 lands inside a scalar.
        let path = Path::new("abcdefg\u{00E9}h/journal.sqlite");
        assert!(reject_unsafe_location(path).is_ok());
    }
}
