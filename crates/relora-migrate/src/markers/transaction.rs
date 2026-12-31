//! Transaction-control detection for SQLite migrations.

use super::lex::{statement_words, top_level_statements};

/// Finds transaction-control SQL the SQLite runner must
/// reject before executing a migration: `BEGIN`, `COMMIT`,
/// `END`, `ROLLBACK`, `SAVEPOINT`, `RELEASE` in any
/// migration (the runner owns the transaction and its
/// tracking bookkeeping; a stray `COMMIT` would commit the
/// tracking state early and make the runner's own commit
/// fail after the migration actually applied), plus —
/// unless `allow_outside_transaction` (a `no-transaction`
/// migration) — `VACUUM`, `ATTACH`, and `DETACH`, which
/// cannot run inside a transaction at all.
///
/// Lexical scan only: comments and string literals are
/// blanked first, so `'COMMIT'` in a string never matches.
/// A BOM before a keyword is already handled here:
/// [`statement_words`] splits on it like any other
/// non-identifier character, so `\u{feff}COMMIT;` is
/// caught (audit6 verified; the session-pragma scan,
/// which anchors at the statement start, needed an
/// explicit strip). `EXPLAIN COMMIT` and friends are
/// deliberately not flagged: unlike a `PRAGMA`
/// assignment, transaction control under `EXPLAIN` is
/// only listed as bytecode, never executed.
/// and `CREATE TRIGGER ... BEGIN ... END` bodies are not
/// mistaken for transaction control. Returns the offending
/// keyword.
#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
pub(crate) fn find_transaction_control(
    sql: &str,
    allow_outside_transaction: bool,
) -> Option<&'static str> {
    for statement in top_level_statements(sql) {
        let Some(first) = statement_words(&statement).next() else {
            continue;
        };
        match first.to_ascii_uppercase().as_str() {
            "BEGIN" => return Some("BEGIN"),
            "COMMIT" => return Some("COMMIT"),
            "END" => return Some("END"),
            "ROLLBACK" => return Some("ROLLBACK"),
            "SAVEPOINT" => return Some("SAVEPOINT"),
            "RELEASE" => return Some("RELEASE"),
            "VACUUM" if !allow_outside_transaction => return Some("VACUUM"),
            "ATTACH" if !allow_outside_transaction => return Some("ATTACH"),
            "DETACH" if !allow_outside_transaction => return Some("DETACH"),
            _ => {}
        }
    }
    None
}
