//! Local SQLite storage: runs, hop statistics, paths, route changes, the
//! durable outbox, persisted configuration and the ASN cache.
//!
//! One connection serves the whole process (SQLite allows a single writer
//! anyway). Every database call runs on a blocking thread so the async
//! runtime is never stalled.

pub mod asn_cache;
pub mod config_store;
pub mod outbox;
pub mod queries;
pub mod retention;
pub mod runs;
pub mod schema;

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result};
use rusqlite::Connection;

use crate::config::now_ms;

/// Makes the database and its WAL side files readable by the agent's user
/// only (mode 0600 on Unix). The main file is created empty with that mode
/// first, because SQLite gives the `-wal` and `-shm` files the mode of the
/// database file. Files left over from an older version are tightened.
fn restrict_database_files(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("creating database {}", path.display()))?;
        for suffix in ["", "-wal", "-shm"] {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            let file = std::path::PathBuf::from(name);
            match std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(e)
                        .with_context(|| format!("restricting permissions of {}", file.display()));
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Handle to the agent database. Cheap to clone.
#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
}

impl Store {
    /// Opens (creating and migrating if needed) the database at `path`.
    ///
    /// # Errors
    /// Fails when the file cannot be opened or migrated.
    pub fn open(path: &Path) -> Result<Store> {
        restrict_database_files(path)?;
        let mut conn = Connection::open(path)
            .with_context(|| format!("opening database {}", path.display()))?;
        schema::init(&mut conn, now_ms())?;
        Ok(Store {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock cannot leave SQLite inconsistent
        // (transactions roll back on drop), so poisoning is safe to ignore.
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Runs `f` with the connection on a blocking thread.
    ///
    /// # Errors
    /// Propagates `f`'s error, or fails if the blocking task panicked.
    pub async fn run<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut conn = store.lock();
            f(&mut conn)
        })
        .await
        .context("database task panicked")?
    }

    /// Runs `f` with the connection on the current thread (tests and CLI
    /// commands that run outside the runtime).
    ///
    /// # Errors
    /// Propagates `f`'s error.
    pub fn with<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut conn = self.lock();
        f(&mut conn)
    }
}

/// Reads a `meta` value.
pub fn meta_get(conn: &Connection, key: &str) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()?)
}

/// Writes a `meta` value.
pub fn meta_set(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}

#[cfg(test)]
pub mod testutil {
    //! Helpers for tests that need a database.

    use super::Store;

    /// A store on a temp file; keep the guard alive for the test.
    pub fn temp_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("agent.db")).unwrap();
        (dir, store)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bundled SQLite must carry the fix for RUSTSEC-2026-0459.
    #[test]
    fn bundled_sqlite_is_patched() {
        let (_dir, store) = testutil::temp_store();
        let version: String = store
            .with(|c| Ok(c.query_row("SELECT sqlite_version()", [], |r| r.get(0))?))
            .expect("version");
        let parts: Vec<u32> = version
            .split('.')
            .map(|p| p.parse().expect("numeric version part"))
            .collect();
        assert!(
            (parts[0], parts[1]) >= (3, 54),
            "SQLite {version} predates the RUSTSEC-2026-0459 fix (3.54)"
        );
    }

    #[cfg(unix)]
    #[test]
    fn database_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let mode =
            |p: &std::path::Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("agent.db");
        let store = Store::open(&path).expect("open");
        // Write something so WAL side files exist while the store is open.
        store.with(|c| meta_set(c, "k", "v")).expect("write");
        assert_eq!(mode(&path), 0o600);
        for suffix in ["-wal", "-shm"] {
            let mut side = path.as_os_str().to_owned();
            side.push(suffix);
            let side = std::path::PathBuf::from(side);
            if side.exists() {
                assert_eq!(mode(&side), 0o600, "{}", side.display());
            }
        }
        drop(store);

        // A database left world-readable by an older version is tightened.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let _store = Store::open(&path).expect("reopen");
        assert_eq!(mode(&path), 0o600);
    }
}
