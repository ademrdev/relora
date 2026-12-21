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

use relora_core::{
    AssertSqlSafe, Dialect, Executor, Model, ModelStream, OwnedSql, RawRow, Sql, Value,
};
use relora_migrate::Migrator;
use relora_sqlite::{Database, Transaction};

use crate::error::{Error, Result};
use crate::recording::RecordingExecutor;

/// Where the test database lives.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Location {
    /// Private in-memory database.
    InMemory,
    /// Unique temp file created by setup.
    TempFile,
    /// Caller-supplied file path.
    Path(PathBuf),
}

/// Builder for [`SqliteTestDb`].
#[derive(Debug, Clone)]
pub struct SqliteTestDbBuilder {
    location: Location,
    allow_unsafe: bool,
}

impl Default for SqliteTestDbBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl SqliteTestDbBuilder {
    /// In-memory isolation (the default).
    #[must_use]
    pub fn new() -> Self {
        Self {
            location: Location::InMemory,
            allow_unsafe: false,
        }
    }

    /// Unique temp-file isolation under the system temp
    /// directory, deleted by
    /// [`cleanup`](SqliteTestDb::cleanup).
    #[must_use]
    pub fn temp_file(mut self) -> Self {
        self.location = Location::TempFile;
        self
    }

    /// A specific database file. Guarded: the file stem needs
    /// a `test` token and the file must not exist yet, unless
    /// [`allow_unsafe`](Self::allow_unsafe) is called.
    #[must_use]
    pub fn path(mut self, path: impl Into<PathBuf>) -> Self {
        self.location = Location::Path(path.into());
        self
    }

    /// Overrides the path guard explicitly. Cleanup still only
    /// deletes a file setup itself created.
    #[must_use]
    pub fn allow_unsafe(mut self) -> Self {
        self.allow_unsafe = true;
        self
    }

    /// Connects with no schema applied.
    ///
    /// # Errors
    ///
    /// [`Error::UnsafeDatabase`] when the path guard refuses
    /// (no `test` token, pre-existing file, or a symlink at
    /// the path), or a core error when connecting fails. A
    /// failed setup removes any file it reserved.
    pub async fn setup(self) -> Result<SqliteTestDb> {
        match &self.location {
            Location::InMemory => Ok(SqliteTestDb {
                db: Database::in_memory().await?,
                file: None,
                created: false,
                identity: None,
                sidecars: [None, None, None],
                sidecars_reserved: [false, false, false],
                keepalive: None,
            }),
            Location::TempFile => {
                let (path, identity) = reserve_temp_file()?;
                Self::connect_reserved(path, identity, true).await
            }
            Location::Path(path) => {
                if !self.allow_unsafe {
                    check_path_guard(path)?;
                }
                // Reserve with O_EXCL: existence is decided by
                // the create itself, never by a racy exists()
                // check followed by an open that could follow a
                // symlink planted in between.
                match reserve_new_file(path) {
                    Ok(identity) => Self::connect_reserved(path.clone(), identity, true).await,
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        if !self.allow_unsafe {
                            return Err(Error::UnsafeDatabase {
                                database: stem_label(path),
                            });
                        }
                        // Explicit override: an existing regular
                        // file may be opened (never deleted by
                        // cleanup); a symlink or non-file is
                        // refused even here, so cleanup can
                        // never be tricked into deleting through
                        // a link.
                        let identity = existing_file_identity(path)?;
                        Self::connect_reserved(path.clone(), identity, false).await
                    }
                    Err(err) => Err(Error::Setup {
                        operation: "reserve sqlite test database file",
                        source: Box::new(err),
                    }),
                }
            }
        }
    }

    /// Connects to a reserved/existing file by literal path
    /// (no URL interpolation). On failure, a file setup
    /// created is removed again so failed setups leak nothing.
    async fn connect_reserved(
        path: PathBuf,
        identity: FileIdentity,
        created: bool,
    ) -> Result<SqliteTestDb> {
        // Reserve (created) or vet-or-reserve (existing)
        // every sidecar — `-wal`, `-shm`, and `-journal`
        // (audit3 medium) — before connecting: a
        // pre-planted sidecar would be followed by SQLite
        // on open. For an existing file this refuses
        // sidecar symlinks even under `allow_unsafe`, and
        // reserving absent sidecars captures an identity
        // for each, so one swapped in after setup is
        // preserved by cleanup instead of deleted through
        // SQLite's close.
        let (mut sidecars, mut sidecars_reserved) = if created {
            match reserve_sidecars(&path) {
                Ok(sidecars) => (sidecars, [true, true, true]),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    remove_reserved(&path, identity, &[None, None, None]);
                    return Err(Error::UnsafeDatabase {
                        database: stem_label(&path),
                    });
                }
                Err(err) => {
                    remove_reserved(&path, identity, &[None, None, None]);
                    return Err(Error::Setup {
                        operation: "reserve sqlite test database sidecar",
                        source: Box::new(err),
                    });
                }
            }
        } else {
            vet_or_reserve_sidecars(&path)?
        };
        let db =
            match Database::connect_path(&path, relora_sqlite::DatabaseOptions::default()).await {
                Ok(db) => db,
                Err(err) => {
                    if created {
                        remove_reserved(&path, identity, &sidecars);
                    } else {
                        // The existing file stays; only
                        // still-empty sidecars setup itself
                        // reserved are cleaned up.
                        remove_empty_reserved_sidecars(&path, &sidecars, sidecars_reserved);
                    }
                    return Err(err.into());
                }
            };
        // Hold one connection open so the WAL sidecars keep
        // the identities captured above for cleanup: if every
        // pooled connection closed, SQLite would delete the
        // sidecars and a later checkout would recreate them
        // under new inodes, indistinguishable from a plant.
        let keepalive = match db.pool().acquire().await {
            Ok(pooled) => Some(pooled.detach()),
            Err(err) => {
                db.close().await;
                if created {
                    remove_reserved(&path, identity, &sidecars);
                } else {
                    remove_empty_reserved_sidecars(&path, &sidecars, sidecars_reserved);
                }
                return Err(Error::Setup {
                    operation: "acquire sqlite test database keepalive connection",
                    source: Box::new(err),
                });
            }
        };
        // Re-capture sidecar identities as SQLite left
        // them (the empty reserved `-journal` is deleted
        // on open; its slot becomes `None`, so a journal
        // appearing later is preserved as unknown).
        refresh_sidecar_identities(&path, &mut sidecars, &mut sidecars_reserved);
        Ok(SqliteTestDb {
            db,
            file: Some(path),
            created,
            identity: Some(identity),
            sidecars,
            sidecars_reserved,
            keepalive,
        })
    }

    /// Connects and applies raw DDL statements in order.
    ///
    /// # Errors
    ///
    /// See [`setup`](Self::setup); DDL failures are core errors.
    pub async fn setup_with_ddl(self, ddl: &[&str]) -> Result<SqliteTestDb> {
        let test_db = self.setup().await?;
        for statement in ddl {
            if let Err(err) = test_db
                .db
                .raw_execute(AssertSqlSafe(statement), vec![])
                .await
            {
                // Failed setup cleans up its file instead of
                // leaking a half-created database.
                let _ = test_db.cleanup().await;
                return Err(err.into());
            }
        }
        Ok(test_db)
    }

    /// Connects and runs migrations with
    /// [`Migrator::run_sqlite`].
    ///
    /// # Errors
    ///
    /// See [`setup`](Self::setup); migration failures are
    /// [`Error::Migrate`].
    pub async fn setup_with_migrations(self, migrator: &Migrator) -> Result<SqliteTestDb> {
        let test_db = self.setup().await?;
        if let Err(err) = migrator.run_sqlite(test_db.db.pool()).await {
            let _ = test_db.cleanup().await;
            return Err(err.into());
        }
        Ok(test_db)
    }
}

/// An isolated SQLite test database. Implements [`Executor`]
/// (dialect [`Dialect::Sqlite`]), so models and builders take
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

impl Executor for SqliteTestDb {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    async fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Vec<M>> {
        self.db.fetch_models(sql, params).await
    }

    async fn execute<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> relora_core::Result<u64> {
        self.db.execute(sql, params).await
    }

    async fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Option<i64>> {
        self.db.fetch_scalar_i64(sql, params).await
    }

    async fn fetch_rows<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Vec<RawRow>> {
        self.db.fetch_rows(sql, params).await
    }

    async fn fetch_values<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Vec<Vec<Value>>> {
        self.db.fetch_values(sql, params).await
    }

    async fn fetch_rows_atomic<'a, V>(
        &'a self,
        statements: Vec<(OwnedSql, Vec<Value>)>,
        validate: V,
    ) -> relora_core::Result<Vec<Vec<RawRow>>>
    where
        V: FnOnce(&[Vec<RawRow>]) -> relora_core::Result<()> + Send + 'a,
    {
        self.db.fetch_rows_atomic(statements, validate).await
    }

    fn stream_models<M: Model + 'static>(
        &self,
        sql: OwnedSql,
        params: Vec<Value>,
    ) -> ModelStream<'_, M> {
        self.db.stream_models(sql, params)
    }
}

mod files;

use files::{
    FileIdentity, SIDECAR_SUFFIXES, check_path_guard, existing_file_identity,
    preserved_sidecar_path, refresh_sidecar_identities, remove_empty_reserved_sidecars,
    remove_reserved, reserve_new_file, reserve_sidecars, reserve_temp_file, sidecar_path,
    stem_label, vet_or_reserve_sidecars,
};

#[cfg(test)]
mod tests;
