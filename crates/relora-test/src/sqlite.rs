//! [`SqliteTestDb`]: an isolated SQLite database per test.
//!
//! Default isolation is a private in-memory database (no file,
//! no service, nothing to clean up). [`temp_file`] mode uses a
//! uniquely named file under the system temp directory for
//! tests that need a real file (WAL, reopening, lock
//! contention); [`cleanup`](SqliteTestDb::cleanup) deletes it
//! and its `-wal`/`-shm`/`-journal` sidecars.
//!
//! A caller-supplied [`path`] is guarded like the Postgres
//! `TestDb`: the file stem must carry a `test`
//! token (a segment equal to `test`, starting with `test_`, or
//! ending with `_test`) and the file must not already exist, so
//! tests can never open — let alone delete — a real application
//! database by mistake. [`allow_unsafe`] overrides both checks
//! explicitly; cleanup then deletes the file only if setup
//! created it.
//!
//! File creation is race-free: setup reserves the file and
//! its `-wal`/`-shm`/`-journal` sidecars with `O_EXCL`
//! (`create_new`) before connecting, so a pre-existing
//! file, a symlink planted at the path or a sidecar path,
//! or a concurrent setup winning the race is refused
//! instead of opened or deleted. Beside an existing
//! `allow_unsafe` file, present sidecars are vetted
//! (symlinks refused — SQLite would write through them)
//! and absent ones reserved the same way, so every
//! sidecar's identity is captured before connecting and
//! a sidecar swapped in afterwards — including one that
//! was absent at setup — is preserved by cleanup, never
//! deleted directly or through SQLite's close.
//! Temp-file names are randomized, and the path is passed to
//! SQLite as a filesystem path (never interpolated into a URL),
//! so `?` and `#` in names are literal. Non-UTF8 paths are
//! rejected cleanly (the sqlx driver cannot represent them)
//! with the reserved file removed — never opened under a
//! lossy-converted name. Cleanup
//! verifies the file and its sidecars are still the ones
//! setup created (device + inode on Unix, never a symlink)
//! before deleting any of them: a sidecar swapped in after
//! setup is preserved around the pool close (SQLite deletes
//! the `-wal` name itself) and left untouched, with cleanup
//! reporting the refusal. A dedicated connection is held
//! open for the test database's lifetime so the sidecars'
//! identities stay stable (the last connection closing
//! would delete and later recreate them). If setup fails
//! partway (connect,
//! DDL, or migrations), the reserved file is removed again.
//! Dropping without [`cleanup`](SqliteTestDb::cleanup) leaks
//! the temp file (it never deletes anything implicitly); call
//! `cleanup` on every path, including test failures.
//!
//! [`temp_file`]: SqliteTestDbBuilder::temp_file
//! [`path`]: SqliteTestDbBuilder::path
//! [`allow_unsafe`]: SqliteTestDbBuilder::allow_unsafe

use std::path::PathBuf;

use relora_core::{AssertSqlSafe, Value};
#[cfg(test)]
use relora_core::{Dialect, Executor};
#[cfg(test)]
use relora_migrate::Migrator;
use relora_sqlite::{Database, Transaction};

use crate::error::{Error, Result};
use crate::recording::RecordingExecutor;

mod builder;
mod executor;

pub use builder::SqliteTestDbBuilder;

/// An isolated SQLite test database. Implements [`Executor`](relora_core::Executor)
/// (dialect [`Dialect::Sqlite`](relora_core::Dialect::Sqlite)), so models and builders take
/// `&test_db` exactly as they take `&db` or `&tx`.
pub struct SqliteTestDb {
    db: Database,
    file: Option<PathBuf>,
    created: bool,
    /// Identity of the file at setup, so cleanup deletes
    /// only the file setup created — never a replacement or
    /// a symlink target swapped in afterwards.
    identity: Option<FileIdentity>,
    /// Identities of the `-wal`/`-shm`/`-journal`
    /// sidecars as setup left them (`None` for a sidecar
    /// SQLite deleted on open, e.g. the empty reserved
    /// `-journal`), so cleanup never deletes a sidecar
    /// planted afterwards — a present sidecar with no
    /// captured identity is preserved, not waved through.
    sidecars: [Option<FileIdentity>; 3],
    /// Which sidecars setup itself reserved beside an
    /// existing file (only still-empty ones are removed
    /// by cleanup; pre-existing sidecars are never
    /// deleted).
    sidecars_reserved: [bool; 3],
    /// Dedicated connection held open for file databases so
    /// the sidecars are not deleted/recreated under new
    /// inodes when pooled connections cycle.
    keepalive: Option<sqlx::sqlite::SqliteConnection>,
}

impl std::fmt::Debug for SqliteTestDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteTestDb")
            .field("file", &self.file)
            .finish_non_exhaustive()
    }
}

impl SqliteTestDb {
    /// Starts building a test database; see
    /// [`SqliteTestDbBuilder`].
    #[must_use]
    pub fn builder() -> SqliteTestDbBuilder {
        SqliteTestDbBuilder::new()
    }

    /// In-memory setup with defaults.
    ///
    /// # Errors
    ///
    /// Core error when connecting fails.
    pub async fn setup() -> Result<Self> {
        Self::builder().setup().await
    }

    /// The inner [`Database`].
    #[must_use]
    pub fn database(&self) -> &Database {
        &self.db
    }

    /// The database file, for temp-file/path modes.
    #[must_use]
    pub fn path(&self) -> Option<&std::path::Path> {
        self.file.as_deref()
    }

    /// A [`RecordingExecutor`] over a clone of the inner
    /// database, for query-count assertions.
    #[must_use]
    pub fn recording(&self) -> RecordingExecutor<Database> {
        RecordingExecutor::new(self.db.clone())
    }

    /// Begins a rollback-mode transaction: everything done
    /// through the returned [`Transaction`] is discarded by
    /// rolling it back. SQLite DDL is transactional, so schema
    /// changes roll back too.
    ///
    /// # Errors
    ///
    /// Core error when `BEGIN` fails.
    pub async fn begin_rollback(&self) -> Result<Transaction> {
        Ok(self.db.begin().await?)
    }

    /// Runs `f` in a transaction and always rolls back,
    /// whether `f` returns `Ok` or `Err`.
    ///
    /// # Errors
    ///
    /// Propagates `f`'s error after rolling back; when `f`
    /// succeeds but the rollback itself fails, returns that
    /// rollback error.
    pub async fn with_rollback<T, F>(&self, f: F) -> Result<T>
    where
        F: AsyncFnOnce(&Transaction) -> Result<T>,
    {
        let tx = self.begin_rollback().await?;
        match f(&tx).await {
            Ok(value) => {
                tx.rollback().await?;
                Ok(value)
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    /// Truncate-mode isolation: `DELETE FROM` each listed
    /// table (plain identifiers only) and reset their
    /// `AUTOINCREMENT` sequences, in one transaction with
    /// foreign keys deferred so table order does not matter.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidIdentifier`] for an empty list or a
    /// non-identifier table name; otherwise a core error.
    pub async fn truncate(&self, tables: &[&str]) -> Result<()> {
        if tables.is_empty() {
            return Err(Error::InvalidIdentifier(
                "truncate requires at least one table".to_owned(),
            ));
        }
        let mut quoted = Vec::with_capacity(tables.len());
        for table in tables {
            let ident = relora_core::sql::quote_ident(table)
                .map_err(|_| Error::InvalidIdentifier((*table).to_owned()))?;
            quoted.push((ident, (*table).to_owned()));
        }
        let tx = self.db.begin().await?;
        tx.raw_execute(AssertSqlSafe("PRAGMA defer_foreign_keys = ON"), vec![])
            .await?;
        for (table, name) in &quoted {
            tx.raw_execute(
                AssertSqlSafe(format!("DELETE FROM {table}").as_str()),
                vec![],
            )
            .await?;
            // sqlite_sequence exists only once an AUTOINCREMENT
            // table has been created. The name match is
            // case-insensitive: SQLite identifiers are, so
            // truncating `users` must reset the sequence of a
            // table created as `Users` (audit2 low). Errors
            // propagate instead of being mistaken for absence.
            let has_sequence = tx
                .raw_fetch_scalar_i64(
                    AssertSqlSafe(
                        "SELECT 1 FROM sqlite_master \
                         WHERE type = 'table' AND name = 'sqlite_sequence'",
                    ),
                    vec![],
                )
                .await?;
            if has_sequence.is_some() {
                tx.raw_execute(
                    AssertSqlSafe("DELETE FROM sqlite_sequence WHERE name = ? COLLATE NOCASE"),
                    vec![Value::Text(name.clone())],
                )
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Closes the pool and deletes the database file (plus
    /// `-wal`/`-shm`/`-journal` sidecars) when setup
    /// created it. A pre-existing caller-supplied file is
    /// never deleted.
    ///
    /// Deletion is identity-checked: the file and sidecars
    /// must still be the regular files setup reserved (same
    /// device/inode on Unix, never a symlink). Anything
    /// swapped in afterwards is left untouched and reported:
    /// a swapped sidecar is moved aside before the pool
    /// closes (SQLite deletes the `-wal` name on
    /// last-connection close) and restored afterwards, so
    /// cleanup never deletes a planted file, directly or
    /// through SQLite. Call this on every path, including
    /// test failures; dropping without cleanup leaks the
    /// file but deletes nothing.
    ///
    /// # Errors
    ///
    /// [`Error::Setup`] when a file cannot be removed or was
    /// replaced by something cleanup refuses to delete.
    pub async fn cleanup(mut self) -> Result<()> {
        let Some(path) = self.file.clone() else {
            self.db.close().await;
            return Ok(());
        };
        // Preflight identities before closing or deleting
        // anything.
        let mut refused = false;
        let mut preserved: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (captured, suffix) in self.sidecars.iter().zip(SIDECAR_SUFFIXES) {
            let candidate = sidecar_path(&path, suffix);
            let metadata = match candidate.symlink_metadata() {
                Ok(metadata) => metadata,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(Error::Setup {
                        operation: "stat sqlite test database sidecar for cleanup",
                        source: Box::new(err),
                    });
                }
            };
            // A present sidecar must match a captured
            // identity: `None` (absent when setup finished,
            // e.g. the `-journal` SQLite deleted on open)
            // means this file is unknown — planted or hot
            // — and is preserved below, never deleted
            // through the pool close (audit3 medium).
            let identity_ok = captured.is_some_and(|identity| identity.matches(&metadata));
            if metadata.is_file() && !metadata.file_type().is_symlink() && identity_ok {
                continue;
            }
            // Swapped in after setup (or a symlink): preserve
            // it around the pool close, then restore it.
            refused = true;
            let aside = preserved_sidecar_path(&path);
            match std::fs::rename(&candidate, &aside) {
                Ok(()) => preserved.push((aside, candidate)),
                Err(err) => {
                    // Restore anything already preserved and
                    // refuse without closing: closing could
                    // delete the planted sidecar through
                    // SQLite.
                    for (aside, original) in preserved {
                        let _ = std::fs::rename(&aside, &original);
                    }
                    return Err(Error::Setup {
                        operation: "preserve swapped sqlite test database sidecar",
                        source: Box::new(err),
                    });
                }
            }
        }
        if self.created {
            match path.symlink_metadata() {
                Ok(metadata) => {
                    let identity_ok = self
                        .identity
                        .is_some_and(|identity| identity.matches(&metadata));
                    if !metadata.is_file() || metadata.file_type().is_symlink() || !identity_ok {
                        refused = true;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    for (aside, original) in preserved {
                        let _ = std::fs::rename(&aside, &original);
                    }
                    return Err(Error::Setup {
                        operation: "stat sqlite test database file for cleanup",
                        source: Box::new(err),
                    });
                }
            }
        }
        if let Some(keepalive) = self.keepalive.take() {
            use sqlx::Connection as _;
            let _ = keepalive.close().await;
        }
        self.db.close().await;
        // Restore preserved sidecars to their original names
        // (SQLite may have recreated a name meanwhile; then
        // the preserved file stays under its aside name and
        // the error below reports the refusal).
        let mut unrestored = Vec::new();
        for (aside, original) in preserved {
            if original.symlink_metadata().is_ok() || std::fs::rename(&aside, &original).is_err() {
                unrestored.push(aside);
            }
        }
        if refused {
            let detail = if unrestored.is_empty() {
                "test database file identity changed after setup".to_owned()
            } else {
                format!(
                    "test database file identity changed after setup; swapped sidecar preserved at {}",
                    unrestored[0].display()
                )
            };
            return Err(Error::Setup {
                operation: "delete sqlite test database file (replaced or symlinked; left untouched)",
                source: Box::new(std::io::Error::other(detail)),
            });
        }
        if self.created {
            self.delete_created_files(&path)?;
        } else {
            // The existing file and its pre-existing
            // sidecars stay; remove only still-empty
            // sidecars setup itself reserved (SQLite's
            // close normally deletes the WAL pair itself).
            remove_empty_reserved_sidecars(&path, &self.sidecars, self.sidecars_reserved);
        }
        Ok(())
    }
    /// Deletes the created file and sidecars, each only if
    /// still the reserved regular file.
    fn delete_created_files(&self, path: &std::path::Path) -> Result<()> {
        if self.created {
            // Sidecars first, then the database file itself;
            // each is deleted only if it is still the
            // reserved regular file. (SQLite's close usually
            // removed the sidecars already.)
            for suffix in ["-wal", "-shm", "-journal", ""] {
                let candidate = sidecar_path(path, suffix);
                let captured = match suffix {
                    "-wal" => self.sidecars[0],
                    "-shm" => self.sidecars[1],
                    "-journal" => self.sidecars[2],
                    _ => self.identity,
                };
                let metadata = match candidate.symlink_metadata() {
                    Ok(metadata) => metadata,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(err) => {
                        return Err(Error::Setup {
                            operation: "stat sqlite test database file for cleanup",
                            source: Box::new(err),
                        });
                    }
                };
                if !metadata.is_file()
                    || metadata.file_type().is_symlink()
                    || !captured.is_some_and(|identity| identity.matches(&metadata))
                {
                    return Err(Error::Setup {
                        operation: "delete sqlite test database file (replaced or symlinked; left untouched)",
                        source: Box::new(std::io::Error::other(
                            "test database file identity changed after setup",
                        )),
                    });
                }
                match std::fs::remove_file(&candidate) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => {
                        return Err(Error::Setup {
                            operation: "delete sqlite test database file",
                            source: Box::new(err),
                        });
                    }
                }
            }
        }
        Ok(())
    }
}

mod files;

use files::{
    FileIdentity, SIDECAR_SUFFIXES, preserved_sidecar_path, remove_empty_reserved_sidecars,
    sidecar_path,
};

#[cfg(test)]
mod tests;
