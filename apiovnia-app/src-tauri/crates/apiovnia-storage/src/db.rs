//! `Db` — owned `SqlitePool` wrapper.
//!
//! `Db::open` opens (or creates) the on-disk database, applies migrations,
//! and tunes the pragmas we rely on (foreign keys, WAL).
//! `Db::open_in_memory` is the test variant.

use std::path::Path;
use std::str::FromStr;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;

use crate::error::Result;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[derive(Debug, Clone)]
pub struct Db {
    pool: SqlitePool,
}

impl Db {
    /// Opens the database at `path`, creating the file (and its parent
    /// directory) if needed, then runs pending migrations.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| crate::StorageError::Io(e.to_string()))?;
            #[cfg(unix)]
            restrict_dir(parent);
        }

        // The DB holds encrypted-env metadata and (for plaintext envs) secrets
        // in the clear, so it must not be world-/group-readable. `create_if_
        // missing` would otherwise create it under the process umask (commonly
        // 0644). Pre-create it at 0600 *before* SQLite opens it — an empty file
        // is treated as a fresh database — which both defeats the umask on a new
        // install and tightens an already-loose file from before this change.
        #[cfg(unix)]
        enforce_owner_only(path).map_err(|e| crate::StorageError::Io(e.to_string()))?;

        let url = format!("sqlite://{}", path.display());
        let opts = SqliteConnectOptions::from_str(&url)?
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(std::time::Duration::from_secs(5));

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(opts)
            .await?;

        MIGRATOR.run(&pool).await?;

        // WAL leaves `-wal` / `-shm` sidecars next to the DB that carry the same
        // data; SQLite creates them inheriting the main file's mode, but tighten
        // them explicitly (best-effort) in case the main file was loose first.
        #[cfg(unix)]
        restrict_sidecars(path);

        Ok(Self { pool })
    }

    /// In-memory database — used by integration tests. Each call returns a
    /// fresh, isolated database.
    pub async fn open_in_memory() -> Result<Self> {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")?
            .foreign_keys(true);

        let pool = SqlitePoolOptions::new()
            // Single connection so the in-memory DB is not lost between checkouts.
            .max_connections(1)
            .min_connections(1)
            .connect_with(opts)
            .await?;

        MIGRATOR.run(&pool).await?;
        Ok(Self { pool })
    }

    #[must_use]
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

/// Ensure the DB file exists and is readable/writable by the owner only
/// (0600). Creating it here at the right mode beats the umask; if it already
/// exists we just chmod it down. Unix only — Windows uses ACLs (the file lands
/// in a per-user `%APPDATA%` dir, so it isn't world-readable there anyway).
#[cfg(unix)]
fn enforce_owner_only(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if path.exists() {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
    } else {
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map(|_| ())
    }
}

/// Best-effort tighten the app's data directory to owner-only (0700).
#[cfg(unix)]
fn restrict_dir(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
}

/// Best-effort chmod the WAL/SHM sidecars to 0600 if they exist.
#[cfg(unix)]
fn restrict_sidecars(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    for suffix in ["-wal", "-shm"] {
        let mut name = path.as_os_str().to_os_string();
        name.push(suffix);
        let sidecar = std::path::PathBuf::from(name);
        if sidecar.exists() {
            let _ = std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o600));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode_of(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[tokio::test]
    async fn open_creates_owner_only_db_and_dir() {
        let dir = std::env::temp_dir().join(format!("apiovnia-perms-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("apiovnia.db");

        let db = Db::open(&path).await.expect("open db");
        drop(db);

        assert_eq!(mode_of(&path), 0o600, "db file must be owner-only");
        assert_eq!(mode_of(&dir), 0o700, "data dir must be owner-only");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn open_tightens_a_preexisting_loose_db() {
        let dir =
            std::env::temp_dir().join(format!("apiovnia-perms-loose-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("apiovnia.db");

        // Simulate a DB created before this hardening landed: world-readable.
        std::fs::write(&path, b"").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let db = Db::open(&path).await.expect("open db");
        drop(db);

        assert_eq!(mode_of(&path), 0o600, "existing loose db must be tightened");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
