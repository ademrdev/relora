//! Session-state `PRAGMA` assignment detection for SQLite migrations.

use super::lex::{strip_word, take_word, top_level_statements};
use super::{trim_sql, trim_sql_start};

/// Session-state pragmas a SQLite migration may not set.
/// The runner owns the connection for the whole run, so a
/// migration setting one of these would poison every later
/// migration (and the tracking bookkeeping) in the run —
/// `foreign_keys = OFF` in a `no-transaction` file,
/// `ignore_check_constraints = ON`, a changed
/// `busy_timeout`, and so on. Read-only pragma queries
/// (`PRAGMA foreign_keys;`) and persistent header pragmas
/// (`user_version`, `application_id`) are not session state
/// and stay allowed. The runner also resets these to its
/// baseline after every migration, so a form this lexical
/// scan cannot see still cannot leak into the next one —
/// except the process-global/per-file directory pragmas
/// (`temp_store_directory`, `data_store_directory`,
/// `lock_proxy_file`), which clear only outside a
/// transaction (audit8 M1: clearing inside the run's
/// transaction can fail when a second connection set
/// the global value mid-run), so a mid-run set is
/// deferred to the next outside-transaction reset.
///
/// Audit5: the list was re-audited against the full
/// `PRAGMA pragma_list` of the bundled SQLite (3.54.1 via
/// libsqlite3-sys 0.40). `checkpoint_fullsync` was a
/// misspelling of `checkpoint_fullfsync` — an unknown
/// pragma SQLite silently ignores, so neither the scan nor
/// the resets ever did anything for it. Also added:
/// `fullfsync`, `empty_result_callbacks`,
/// `default_cache_size` (persistent header cookie plus the
/// session `cache_size`; the resets clear the cookie),
/// `hard_heap_limit` (process-global, and the pragma can
/// only lower it, never raise or deactivate it — a reset
/// cannot undo it, so rejecting it here is the only
/// defense), `auto_vacuum` / `page_size` / `encoding`
/// (session "next" values a later `VACUUM` or database
/// creation would silently apply), `temp_store_directory`
/// / `data_store_directory` / `lock_proxy_file`
/// (process-global or per-file state), and `schema_version`
/// (persistent, but subverting the schema cookie is
/// dangerous and no reset can know the original value).
/// `activate_extensions`, `parser_trace`, `sql_trace`, and
/// the `vdbe_*` traces exist only in CEROD/debug builds,
/// not the bundled release build; they are rejected anyway
/// so a foreign SQLite cannot smuggle session state past
/// the scan, and both reset batches (pool and migrator)
/// set them `OFF` for the same reason (audit6 L1:
/// `activate_extensions` was missing from the batches). `legacy_file_format` likewise no longer
/// exists in the bundled build and is kept for older
/// SQLite versions.
///
/// Everything else in the bundled list is deliberately
/// allowed: read-only reports (`collation_list`,
/// `compile_options`, `data_version`, `database_list`,
/// `foreign_key_check`, `foreign_key_list`,
/// `freelist_count`, `function_list`, `index_info`,
/// `index_list`, `index_xinfo`, `integrity_check`,
/// `module_list`, `page_count` — its setter form is
/// ignored by SQLite — `pragma_list`, `quick_check`,
/// `table_info`, `table_list`, `table_xinfo`), one-shot
/// actions with no session state (`incremental_vacuum`,
/// `optimize`, `shrink_memory`, `wal_checkpoint`), and the
/// persistent header values above.
const SESSION_PRAGMAS: &[&str] = &[
    "activate_extensions",
    "analysis_limit",
    "auto_vacuum",
    "automatic_index",
    "busy_timeout",
    "cache_size",
    "cache_spill",
    "case_sensitive_like",
    "cell_size_check",
    "checkpoint_fullfsync",
    "count_changes",
    "data_store_directory",
    "default_cache_size",
    "defer_foreign_keys",
    "empty_result_callbacks",
    "encoding",
    "foreign_keys",
    "full_column_names",
    "fullfsync",
    "hard_heap_limit",
    "ignore_check_constraints",
    "journal_mode",
    "journal_size_limit",
    "legacy_alter_table",
    "legacy_file_format",
    "lock_proxy_file",
    "locking_mode",
    "max_page_count",
    "mmap_size",
    "page_size",
    "parser_trace",
    "query_only",
    "read_uncommitted",
    "recursive_triggers",
    "reverse_unordered_selects",
    "schema_version",
    "secure_delete",
    "short_column_names",
    "soft_heap_limit",
    "sql_trace",
    "synchronous",
    "temp_store",
    "temp_store_directory",
    "threads",
    "trusted_schema",
    "vdbe_addoptrace",
    "vdbe_debug",
    "vdbe_eqp",
    "vdbe_listing",
    "vdbe_trace",
    "wal_autocheckpoint",
    "writable_schema",
];

/// Finds a session-state `PRAGMA` assignment (see
/// [`SESSION_PRAGMAS`]) in SQLite migration SQL, in any of
/// its spellings: `PRAGMA name = value`, `PRAGMA name(value)`,
/// schema-qualified (`PRAGMA main.name = value`), and with a
/// quoted name (`PRAGMA "foreign_keys" = OFF`). Returns the
/// canonical pragma name.
///
/// Audit7 M1: SQLite also accepts a single-quoted string
/// literal where the pragma name (or schema) belongs —
/// `PRAGMA 'foreign_keys' = OFF`, `PRAGMA main.'foreign_keys'
/// = OFF`, `PRAGMA 'main'.foreign_keys = OFF` all execute —
/// so [`super::lex::blank_comments_and_literals`] keeps a single-quoted
/// token in that position visible instead of blanking it
/// like an ordinary literal.
///
/// Audit6 M1: an `EXPLAIN` / `EXPLAIN QUERY PLAN` prefix
/// does not make a pragma assignment inert — SQLite
/// applies the assignment while preparing the statement,
/// so `EXPLAIN PRAGMA foreign_keys = OFF` really turns
/// foreign keys off (and `EXPLAIN QUERY PLAN PRAGMA
/// hard_heap_limit = ...` would lower the process-global
/// limit no reset can undo). The prefix is stripped
/// before scanning. A UTF-8 BOM is likewise stripped
/// wherever whitespace may appear ([`trim_sql_start`]):
/// SQLite skips it before a statement, so
/// `\u{feff}PRAGMA ...` executes too.
#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
pub(crate) fn find_session_pragma(sql: &str) -> Option<&'static str> {
    for statement in top_level_statements(sql) {
        let mut rest = trim_sql_start(&statement);
        // Optional EXPLAIN [QUERY PLAN] prefix (see above).
        // The grammar is exact: `EXPLAIN QUERY PRAGMA ...`
        // without PLAN is a SQLite syntax error that never
        // executes, so it needs no rejection.
        if let Some(after_explain) = strip_word(rest, "EXPLAIN") {
            rest = trim_sql_start(after_explain);
            if let Some(after_query) = strip_word(rest, "QUERY") {
                let after_query = trim_sql_start(after_query);
                if let Some(after_plan) = strip_word(after_query, "PLAN") {
                    rest = trim_sql_start(after_plan);
                }
            }
        }
        let Some(after_pragma) = strip_word(rest, "PRAGMA") else {
            continue;
        };
        rest = trim_sql_start(after_pragma);
        let Some((first, after_first)) = take_word(rest) else {
            continue;
        };
        // An assignment (`=` or a parenthesized value) sets
        // session state; a bare name only reads it.
        let name = if trim_sql_start(after_first).starts_with(['=', '(']) {
            first
        } else {
            // Schema-qualified: `main.foreign_keys = OFF`.
            // The schema may itself be a quoted name whose
            // blanked text spans several words (`'my
            // schema'.'foreign_keys'`, `'ma.in'.…` with the
            // inner dot blanked), so the pragma name is the
            // word after the last `.` before the assignment,
            // and it must immediately precede that assignment
            // (a bare qualified name is only a read). Any
            // `=`/`(` inside a quoted schema/name was blanked
            // with the quoting, so the first one here is the
            // real assignment.
            let Some(assign) = rest.find(['=', '(']) else {
                continue;
            };
            let Some(dot) = rest[..assign].rfind('.') else {
                continue;
            };
            let Some((name, after_name)) = take_word(trim_sql_start(&rest[dot + 1..assign])) else {
                continue;
            };
            if !trim_sql(after_name).is_empty() {
                continue;
            }
            name
        };
        if let Some(canonical) = SESSION_PRAGMAS
            .iter()
            .find(|pragma| pragma.eq_ignore_ascii_case(name))
        {
            return Some(canonical);
        }
    }
    None
}
