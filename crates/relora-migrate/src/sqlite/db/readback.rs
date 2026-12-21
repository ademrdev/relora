//! Audit5 read-back pragma resets for [`super::reset_session`],
//! split from `db` for the file-size standard.

use sqlx::AssertSqlSafe;
use sqlx::sqlite::SqliteConnection;

use super::exec;
use crate::error::{Error, Result};

/// The audit5 read-back resets for [`super::reset_session`]
/// (see its doc comment): current-value restores and
/// conditional clears that cannot be expressed in the
/// fixed pragma batch. The directory/file clears run
/// only with `outside_transaction` (audit8 M1, see
/// [`super::reset_session`]): inside the run's transaction they
/// are deferred to the next outside-transaction reset.
pub(super) async fn reset_readback_pragmas(
    conn: &mut SqliteConnection,
    outside_transaction: bool,
) -> Result<()> {
    let page_size: Option<i64> = sqlx::query_scalar("PRAGMA page_size")
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| Error::database("read page_size for session reset", e))?;
    if let Some(page_size) =
        page_size.filter(|size| (512..=65_536).contains(size) && size.count_ones() == 1)
    {
        exec(
            conn,
            &format!("PRAGMA page_size = {page_size}"),
            "reset migrator page_size pragma",
        )
        .await?;
    }
    let auto_vacuum: Option<i64> = sqlx::query_scalar("PRAGMA auto_vacuum")
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| Error::database("read auto_vacuum for session reset", e))?;
    if let Some(auto_vacuum) = auto_vacuum.filter(|mode| (0..=2).contains(mode)) {
        // On an auto-vacuum database this rewrites the
        // header meta, so it can hit lock contention at
        // entry (before `BEGIN IMMEDIATE`) when a
        // concurrent migrator holds the write lock. The
        // busy error propagates unmapped (audit12 M2):
        // every caller runs the reset inside a retry
        // loop bounded by `lock_timeout`, which waits
        // the contention out and only then surfaces
        // `LockTimeout` — mapping it here returned an
        // instant `LockTimeout` regardless of the
        // configured timeout.
        exec(
            conn,
            &format!("PRAGMA auto_vacuum = {auto_vacuum}"),
            "reset migrator auto_vacuum pragma",
        )
        .await?;
    }
    if outside_transaction {
        // Audit8 M1: `temp_store_directory` is
        // process-global, so a second connection can set
        // it mid-run; clearing it inside the run's
        // transaction then fails ("temporary storage
        // cannot be changed from within a transaction")
        // once this connection has temp storage open,
        // failing an otherwise-applied migration.
        // `lock_proxy_file` (locking-style builds) can
        // likewise fail to clear on an open, locked file,
        // and `data_store_directory` is the Windows-only
        // process-global twin of `temp_store_directory`
        // (its clear cannot fail, but stomping a mid-run
        // set inside the transaction is the same race).
        // All three clear only outside a transaction —
        // entry and no-transaction resets — and a
        // mid-run set is deferred to the next such reset.
        for pragma in [
            "temp_store_directory",
            "lock_proxy_file",
            "data_store_directory",
        ] {
            let value: Option<Option<String>> =
                sqlx::query_scalar(AssertSqlSafe(format!("PRAGMA {pragma}")))
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(|e| Error::database(format!("read {pragma} for session reset"), e))?;
            if value.flatten().is_some_and(|text| !text.is_empty()) {
                exec(
                    conn,
                    &format!("PRAGMA {pragma} = ''"),
                    "clear migrator directory pragma",
                )
                .await?;
            }
        }
    }
    let default_cache_size: Option<i64> = sqlx::query_scalar("PRAGMA default_cache_size")
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| Error::database("read default_cache_size for session reset", e))?;
    if default_cache_size.is_some_and(|size| size != -2000) {
        // Header-writing like `auto_vacuum` above: busy
        // propagates for the caller's retry loop.
        exec(
            conn,
            "PRAGMA default_cache_size = 0; PRAGMA cache_size = -2000;",
            "clear migrator default_cache_size cookie",
        )
        .await?;
    }
    Ok(())
}
