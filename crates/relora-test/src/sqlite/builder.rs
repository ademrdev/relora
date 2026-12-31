//! [`SqliteTestDbBuilder`]: location choice, path guard, and
//! race-free file reservation during setup.

use std::path::PathBuf;

use relora_core::AssertSqlSafe;
use relora_migrate::Migrator;
use relora_sqlite::Database;

use super::SqliteTestDb;
use super::files::{
    FileIdentity, check_path_guard, existing_file_identity, refresh_sidecar_identities,
    remove_empty_reserved_sidecars, remove_reserved, reserve_new_file, reserve_sidecars,
    reserve_temp_file, stem_label, vet_or_reserve_sidecars,
};
use crate::error::{Error, Result};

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
