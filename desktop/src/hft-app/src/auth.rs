//! Local owner authentication. The store contains only a salted PHC record,
//! the Windows account SID and persistent throttling state. Session capabilities
//! are process-local and separate from the financial session identity.
use argon2::{
    password_hash::{
        rand_core::{OsRng, RngCore},
        PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
    },
    Algorithm, Argon2, Params, Version,
};
use event_journal::{reject_reparse_components, OwnershipGuard};
use rusqlite::{params, Connection, OptionalExtension};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

const MEMORY_KIB: u32 = 19 * 1024;
const ITERATIONS: u32 = 2;
const LANES: u32 = 1;
pub const MAX_PASSWORD_BYTES: usize = 1024;
const MIN_PASSWORD_BYTES: usize = 15;
const INACTIVITY: Duration = Duration::from_secs(15 * 60);
const MAX_SESSION_AGE: Duration = Duration::from_secs(8 * 60 * 60);
const MAX_LOCK_MS: u64 = 900_000;

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("Authentication failed")]
    Failed,
    #[error(
        "Choose a matching passphrase between 15 and 1024 bytes that is not a common password"
    )]
    InvalidEnrollment,
    #[error("An owner profile already exists")]
    AlreadyEnrolled,
    #[error("Local authentication storage or identity is unavailable")]
    Unavailable,
}

/// Secret material must not participate in Debug output or serialization.
pub struct Passphrase(Zeroizing<String>);
impl Passphrase {
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }
    fn bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}
impl std::fmt::Debug for Passphrase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Passphrase([REDACTED])")
    }
}

#[derive(Clone)]
pub struct SessionCapability(Zeroizing<[u8; 32]>);
impl std::fmt::Debug for SessionCapability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionCapability([REDACTED])")
    }
}
struct ActiveSession {
    capability: SessionCapability,
    started: Instant,
    last_activity: Instant,
}

pub struct LocalAuth {
    db: Connection,
    _owner: OwnershipGuard,
    owner_sid: String,
    session: Option<ActiveSession>,
}

impl LocalAuth {
    /// Uses the SID of the actual process account, never an operator-supplied
    /// username. The surrounding application must install its data directory
    /// with Windows user-scoped filesystem permissions.
    pub fn open(data_dir: &Path) -> Result<Self, AuthError> {
        Self::open_for_sid(data_dir, windows_owner_sid()?)
    }

    fn open_for_sid(data_dir: &Path, owner_sid: String) -> Result<Self, AuthError> {
        let path = data_dir.join("owner-profile.sqlite");
        reject_reparse_components(&path).map_err(|_| AuthError::Unavailable)?;
        fs::create_dir_all(data_dir).map_err(|_| AuthError::Unavailable)?;
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|_| AuthError::Unavailable)?;
        let canonical = fs::canonicalize(&path).map_err(|_| AuthError::Unavailable)?;
        let owner = OwnershipGuard::acquire(&canonical).map_err(|_| AuthError::Unavailable)?;
        let db = Connection::open(owner.canonical_db()).map_err(|_| AuthError::Unavailable)?;
        db.pragma_update(None, "synchronous", "FULL")
            .map_err(|_| AuthError::Unavailable)?;
        db.execute_batch(
            "BEGIN IMMEDIATE;
            CREATE TABLE IF NOT EXISTS owner_profile (
                singleton INTEGER PRIMARY KEY CHECK(singleton=1), owner_sid TEXT NOT NULL,
                phc TEXT NOT NULL CHECK(length(phc)<=512));
            CREATE TABLE IF NOT EXISTS auth_attempts (
                singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                failures INTEGER NOT NULL CHECK(failures>=0 AND failures<=64),
                lock_until_ms INTEGER NOT NULL CHECK(lock_until_ms>=0),
                last_attempt_ms INTEGER NOT NULL CHECK(last_attempt_ms>=0));
            INSERT OR IGNORE INTO auth_attempts VALUES (1,0,0,0);
            COMMIT;",
        )
        .map_err(|_| AuthError::Unavailable)?;
        Ok(Self {
            db,
            _owner: owner,
            owner_sid,
            session: None,
        })
    }

    pub fn is_enrolled(&self) -> Result<bool, AuthError> {
        self.db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM owner_profile WHERE singleton=1)",
                [],
                |r| r.get(0),
            )
            .map_err(|_| AuthError::Unavailable)
    }

    pub fn enroll(
        &mut self,
        password: Passphrase,
        confirmation: Passphrase,
    ) -> Result<(), AuthError> {
        self.enroll_if(password, confirmation, || true)
    }

    pub(crate) fn enroll_if(
        &mut self,
        password: Passphrase,
        confirmation: Passphrase,
        still_authorized: impl FnOnce() -> bool,
    ) -> Result<(), AuthError> {
        if self.is_enrolled()? {
            return Err(AuthError::AlreadyEnrolled);
        }
        if !acceptable(&password) || !bool::from(password.bytes().ct_eq(confirmation.bytes())) {
            return Err(AuthError::InvalidEnrollment);
        }
        let salt = SaltString::encode_b64(&random_bytes()?).map_err(|_| AuthError::Unavailable)?;
        let phc = engine()?
            .hash_password(password.bytes(), &salt)
            .map_err(|_| AuthError::Unavailable)?
            .to_string();
        if !still_authorized() {
            return Err(AuthError::Failed);
        }
        self.db
            .execute(
                "INSERT INTO owner_profile VALUES (1,?1,?2)",
                params![self.owner_sid, phc],
            )
            .map_err(|_| AuthError::Unavailable)?;
        Ok(())
    }

    pub fn login(&mut self, password: Passphrase) -> Result<SessionCapability, AuthError> {
        self.login_if(password, || true)
    }

    pub(crate) fn login_if(
        &mut self,
        password: Passphrase,
        still_authorized: impl Fn() -> bool,
    ) -> Result<SessionCapability, AuthError> {
        self.login_at_if(password, super::current_timestamp_ms(), Instant::now(), still_authorized)
    }

    #[cfg(test)]
    fn login_at(
        &mut self,
        password: Passphrase,
        wall_ms: u64,
        monotonic: Instant,
    ) -> Result<SessionCapability, AuthError> {
        self.login_at_if(password, wall_ms, monotonic, || true)
    }

    fn login_at_if(
        &mut self,
        password: Passphrase,
        wall_ms: u64,
        monotonic: Instant,
        still_authorized: impl Fn() -> bool,
    ) -> Result<SessionCapability, AuthError> {
        let now = i64::try_from(wall_ms).map_err(|_| AuthError::Unavailable)?;
        let (failures, locked_until, last_attempt): (u32,i64,i64) = self.db.query_row(
            "SELECT failures,lock_until_ms,last_attempt_ms FROM auth_attempts WHERE singleton=1", [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).map_err(|_| AuthError::Unavailable)?;
        if now < locked_until || now < last_attempt {
            return Err(AuthError::Failed);
        }
        let profile: Option<(String, String)> = self
            .db
            .query_row(
                "SELECT owner_sid,phc FROM owner_profile WHERE singleton=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|_| AuthError::Unavailable)?;
        // Charge the attempt durably before hashing, including malformed inputs
        // and failed checks on a missing profile. Interrupted checks cannot evade
        // throttling. A successful check clears the counter afterward.
        let next = failures.saturating_add(1).min(64);
        let delay = if next >= 5 {
            (30_000u64 << (next - 5).min(5)).min(MAX_LOCK_MS)
        } else {
            0
        };
        let until = now
            .checked_add(delay as i64)
            .ok_or(AuthError::Unavailable)?;
        if !still_authorized() {
            return Err(AuthError::Failed);
        }
        self.db.execute("UPDATE auth_attempts SET failures=?1,lock_until_ms=?2,last_attempt_ms=?3 WHERE singleton=1",
            params![next,until,now]).map_err(|_| AuthError::Unavailable)?;
        let mut valid = false;
        if password.bytes().len() <= MAX_PASSWORD_BYTES {
            if let Some((sid, phc)) = profile {
                valid = verify(&password, &phc) && sid == self.owner_sid;
            } else {
                // Perform the same bounded expensive primitive for a missing owner.
                let salt =
                    SaltString::encode_b64(&random_bytes()?).map_err(|_| AuthError::Unavailable)?;
                let _ = engine()?
                    .hash_password(password.bytes(), &salt)
                    .map_err(|_| AuthError::Unavailable)?;
            }
        }
        if !valid || !still_authorized() {
            return Err(AuthError::Failed);
        }
        let capability = SessionCapability(Zeroizing::new(random_bytes()?));
        self.db
            .execute(
                "UPDATE auth_attempts SET failures=0,lock_until_ms=0 WHERE singleton=1",
                [],
            )
            .map_err(|_| AuthError::Unavailable)?;
        self.session = Some(ActiveSession {
            capability: capability.clone(),
            started: monotonic,
            last_activity: monotonic,
        });
        Ok(capability)
    }

    pub fn authorize(&mut self, capability: &SessionCapability, operator_activity: bool) -> bool {
        self.authorize_at(capability, operator_activity, Instant::now())
    }

    fn authorize_at(
        &mut self,
        capability: &SessionCapability,
        operator_activity: bool,
        now: Instant,
    ) -> bool {
        if self.expire_at(now) {
            return false;
        }
        let Some(session) = self.session.as_mut() else {
            return false;
        };
        if !bool::from(
            session
                .capability
                .0
                .as_slice()
                .ct_eq(capability.0.as_slice()),
        ) {
            return false;
        }
        if operator_activity {
            session.last_activity = now;
        }
        true
    }

    /// Automatic snapshot refresh must not extend operator inactivity.
    pub fn expire(&mut self) -> bool {
        self.expire_at(Instant::now())
    }
    fn expire_at(&mut self, now: Instant) -> bool {
        if self.session.as_ref().is_some_and(|s| {
            now.saturating_duration_since(s.started) >= MAX_SESSION_AGE
                || now.saturating_duration_since(s.last_activity) >= INACTIVITY
        }) {
            self.revoke();
            return true;
        }
        false
    }
    pub(crate) fn has_session(&self) -> bool {
        self.session.is_some()
    }
    pub fn revoke(&mut self) {
        self.session = None;
    }
}

fn engine() -> Result<Argon2<'static>, AuthError> {
    let params =
        Params::new(MEMORY_KIB, ITERATIONS, LANES, Some(32)).map_err(|_| AuthError::Unavailable)?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}
fn verify(password: &Passphrase, phc: &str) -> bool {
    if phc.len() > 512 {
        return false;
    }
    let Ok(hash) = PasswordHash::new(phc) else {
        return false;
    };
    if hash.algorithm.as_str() != "argon2id"
        || hash.version != Some(19)
        || hash.params.get_decimal("m") != Some(MEMORY_KIB)
        || hash.params.get_decimal("t") != Some(ITERATIONS)
        || hash.params.get_decimal("p") != Some(LANES)
        || hash.params.iter().count() != 3
        || hash.hash.as_ref().map(|h| h.len()) != Some(32)
    {
        return false;
    }
    engine().is_ok_and(|engine| engine.verify_password(password.bytes(), &hash).is_ok())
}
fn random_bytes() -> Result<[u8; 32], AuthError> {
    let mut bytes = [0; 32];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| AuthError::Unavailable)?;
    Ok(bytes)
}
fn acceptable(password: &Passphrase) -> bool {
    let value = password.bytes();
    (MIN_PASSWORD_BYTES..=MAX_PASSWORD_BYTES).contains(&value.len())
        && !value.iter().all(|v| *v == value[0])
        && ![
            b"passwordpassword".as_slice(),
            b"123456789012345".as_slice(),
            b"qwertyuiopasdfgh".as_slice(),
            b"letmeinletmeinletmein".as_slice(),
        ]
        .iter()
        .any(|common| value.eq_ignore_ascii_case(common))
}

#[cfg(windows)]
fn windows_owner_sid() -> Result<String, AuthError> {
    // No shell, and no username supplied by the caller. whoami is a local
    // Windows system utility and returns the SID associated with the token.
    let system_root = std::env::var_os("SystemRoot").ok_or(AuthError::Unavailable)?;
    let output = std::process::Command::new(
        std::path::PathBuf::from(system_root).join("System32/whoami.exe"),
    )
    .args(["/user", "/fo", "csv", "/nh"])
    .output()
    .map_err(|_| AuthError::Unavailable)?;
    if !output.status.success() {
        return Err(AuthError::Unavailable);
    }
    let text = std::str::from_utf8(&output.stdout).map_err(|_| AuthError::Unavailable)?;
    let sid = text
        .trim()
        .rsplit_once(',')
        .ok_or(AuthError::Unavailable)?
        .1
        .trim()
        .trim_matches('"');
    if !sid.starts_with("S-1-")
        || sid.len() > 184
        || !sid[2..].bytes().all(|b| b.is_ascii_digit() || b == b'-')
    {
        return Err(AuthError::Unavailable);
    }
    Ok(sid.to_owned())
}
#[cfg(not(windows))]
fn windows_owner_sid() -> Result<String, AuthError> {
    Err(AuthError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_dir() -> PathBuf {
        let suffix = random_bytes()
            .unwrap()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        std::env::temp_dir().join(format!("tide-auth-{}-{suffix}", std::process::id()))
    }
    fn password() -> Zeroizing<String> {
        Zeroizing::new(
            random_bytes()
                .unwrap()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        )
    }
    fn secret(value: &str) -> Passphrase {
        Passphrase::new(value.to_owned())
    }

    #[test]
    fn enroll_login_revoke_expire_and_restart() {
        let dir = test_dir();
        let pass = password();
        {
            let mut auth = LocalAuth::open_for_sid(&dir, "S-1-5-21-42".into()).unwrap();
            assert!(!auth.is_enrolled().unwrap());
            assert!(matches!(
                auth.enroll_if(secret(&pass), secret(&pass), || false),
                Err(AuthError::Failed)
            ));
            assert!(!auth.is_enrolled().unwrap());
            auth.enroll(secret(&pass), secret(&pass)).unwrap();
            assert!(auth.is_enrolled().unwrap());
            assert!(matches!(
                auth.enroll(secret(&pass), secret(&pass)),
                Err(AuthError::AlreadyEnrolled)
            ));
            let phc: String = auth
                .db
                .query_row("SELECT phc FROM owner_profile", [], |r| r.get(0))
                .unwrap();
            assert!(phc.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
            assert!(!phc.contains(pass.as_str()));
            let now = Instant::now();
            let checks = std::cell::Cell::new(0);
            assert!(matches!(
                auth.login_at_if(secret(&pass), 500, now, || {
                    checks.set(checks.get() + 1);
                    checks.get() == 1
                }),
                Err(AuthError::Failed)
            ));
            assert_eq!(checks.get(), 2);
            assert!(!auth.has_session());
            let cap = auth.login_at(secret(&pass), 1_000, now).unwrap();
            assert!(auth.authorize_at(&cap, false, now + INACTIVITY - Duration::from_secs(1)));
            assert!(!auth.authorize_at(&cap, false, now + INACTIVITY));
            let cap = auth.login_at(secret(&pass), 2_000, now).unwrap();
            assert!(auth.authorize_at(&cap, true, now + INACTIVITY - Duration::from_secs(1)));
            assert!(auth.authorize_at(&cap, false, now + INACTIVITY));
            auth.revoke();
            assert!(!auth.authorize_at(&cap, true, now + INACTIVITY));
        }
        let mut reopened = LocalAuth::open_for_sid(&dir, "S-1-5-21-42".into()).unwrap();
        assert!(reopened.is_enrolled().unwrap());
        assert!(reopened.session.is_none());
        let now = Instant::now();
        let cap = reopened.login_at(secret(&pass), 3_000, now).unwrap();
        let previous = now + MAX_SESSION_AGE - Duration::from_secs(1);
        reopened.session.as_mut().unwrap().last_activity = previous;
        assert!(!reopened.authorize_at(&cap, true, now + MAX_SESSION_AGE));
        drop(reopened);
        let mut wrong_owner = LocalAuth::open_for_sid(&dir, "S-1-5-21-43".into()).unwrap();
        assert!(matches!(
            wrong_owner.login_at(secret(&pass), 4_000, now),
            Err(AuthError::Failed)
        ));
        drop(wrong_owner);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn persistent_lockout_and_untrusted_phc_bounds() {
        let dir = test_dir();
        let pass = password();
        let wrong = password();
        let now = Instant::now();
        {
            let mut auth = LocalAuth::open_for_sid(&dir, "S-1-5-21-42".into()).unwrap();
            auth.enroll(secret(&pass), secret(&pass)).unwrap();
            for n in 0..5 {
                assert!(matches!(
                    auth.login_at(secret(&wrong), 1000 + n, now),
                    Err(AuthError::Failed)
                ));
            }
        }
        let mut auth = LocalAuth::open_for_sid(&dir, "S-1-5-21-42".into()).unwrap();
        assert!(matches!(
            auth.login_at(secret(&pass), 31_003, now),
            Err(AuthError::Failed)
        ));
        assert!(matches!(
            auth.login_at(secret(&wrong), 31_004, now),
            Err(AuthError::Failed)
        ));
        assert!(matches!(
            auth.login_at(secret(&pass), 91_003, now),
            Err(AuthError::Failed)
        ));
        assert!(auth.login_at(secret(&pass), 91_004, now).is_ok());
        let phc: String = auth
            .db
            .query_row("SELECT phc FROM owner_profile", [], |r| r.get(0))
            .unwrap();
        assert!(!verify(
            &secret(&pass),
            &phc.replace("m=19456", "m=4294967295")
        ));
        auth.revoke();
        assert!(matches!(
            auth.login_at(secret(&pass), 1, now),
            Err(AuthError::Failed)
        ));
        drop(auth);
        fs::remove_dir_all(dir).unwrap();
    }
}
