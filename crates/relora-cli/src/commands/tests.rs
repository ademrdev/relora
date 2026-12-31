use super::*;

#[test]
fn sqlite_url_detection() {
    assert!(is_sqlite_url("sqlite:app.db"));
    assert!(is_sqlite_url("sqlite:///abs/path.db"));
    assert!(is_sqlite_url("sqlite::memory:"));
    assert!(is_sqlite_url("app.db"));
    assert!(is_sqlite_url("data.SQLITE3"));
    assert!(!is_sqlite_url("postgres://localhost/app"));
    assert!(!is_sqlite_url("postgresql://localhost/app.db"));
    // M3: query strings and scheme case do not break routing.
    assert!(is_sqlite_url("app.db?mode=ro"));
    assert!(is_sqlite_url("APP.DB?mode=rwc"));
    assert!(is_sqlite_url("SQLITE:app.db"));
    assert!(is_sqlite_url("Sqlite://app.db?cache=shared"));
    assert!(!is_sqlite_url("POSTGRES://localhost/app.db"));
    assert!(!is_sqlite_url("postgres://localhost/app?sslmode=require"));
    // Audit4 low: encoded in-memory spellings route too.
    assert!(is_sqlite_url(":memory:"));
    assert!(is_sqlite_url("%3Amemory%3A"));
    assert!(is_sqlite_url("file::memory:"));
    assert!(is_sqlite_url("file:%3Amemory%3A?cache=shared"));
}

#[test]
fn force_read_only_url_rewrites_mode() {
    assert_eq!(force_read_only_url("app.db"), "app.db?mode=ro");
    assert_eq!(
        force_read_only_url("sqlite:app.db?mode=rwc"),
        "sqlite:app.db?mode=ro"
    );
    assert_eq!(
        force_read_only_url("sqlite:app.db?cache=shared&mode=rw"),
        "sqlite:app.db?cache=shared&mode=ro"
    );
    assert_eq!(force_read_only_url("sqlite::memory:"), "sqlite::memory:");
    assert_eq!(
        force_read_only_url("sqlite:x?mode=memory"),
        "sqlite:x?mode=memory"
    );
    // Audit4 low: encoded in-memory spellings pass
    // through unchanged instead of gaining a
    // contradicting/duplicated `mode=ro`.
    for url in [
        "sqlite:%3Amemory%3A",
        "sqlite:file::memory:",
        "sqlite:file:%3Amemory%3A?cache=shared",
        "sqlite:%66ile%3A%3Amemory%3A",
        "sqlite:x?mode=%6Demory",
        "sqlite:x?%6Dode=memory&cache=shared",
        "%3Amemory%3A",
    ] {
        assert_eq!(force_read_only_url(url), url, "{url}");
    }
    // An encoded `mode=` key is stripped like a plain
    // one, and a filename merely ending in `:memory:`
    // is a file that still gets forced read-only.
    assert_eq!(
        force_read_only_url("sqlite:app.db?%6Dode=rwc"),
        "sqlite:app.db?mode=ro"
    );
    assert_eq!(
        force_read_only_url("sqlite:dir/:memory:"),
        "sqlite:dir/:memory:?mode=ro"
    );
}

/// H1 regression: a scaffolded migration must not be irreversible,
/// and after writing real down SQL it loads as revertible.
#[test]
fn scaffolded_migration_is_not_irreversible() {
    let dir = std::env::temp_dir().join(format!("relora-cli-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    new_migration(&dir, "create_users").unwrap();
    let entries: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(entries.len(), 2);
    let down_path = entries
        .iter()
        .find(|p| p.to_string_lossy().ends_with(".down.sql"))
        .unwrap();
    let template = std::fs::read_to_string(down_path).unwrap();
    assert_eq!(relora_migrate::irreversible_reason(&template), None);
    // A2-H2: untouched template must fail validation, not load
    // as a silent no-op revert.
    assert!(relora_migrate::Migrator::from_dir(&dir).is_err());
    // A3-H1: filling only the down still fails (empty up).
    std::fs::write(down_path, format!("{template}DROP TABLE users;\n")).unwrap();
    assert!(relora_migrate::Migrator::from_dir(&dir).is_err());
    // Filling only the up still fails (empty down).
    let up_path = entries
        .iter()
        .find(|p| p.to_string_lossy().ends_with(".up.sql"))
        .unwrap();
    let up_template = std::fs::read_to_string(up_path).unwrap();
    std::fs::write(
        up_path,
        format!("{up_template}CREATE TABLE users (id int);\n"),
    )
    .unwrap();
    std::fs::write(down_path, &template).unwrap();
    assert!(relora_migrate::Migrator::from_dir(&dir).is_err());
    // Both filled loads as revertible.
    std::fs::write(down_path, format!("{template}DROP TABLE users;\n")).unwrap();
    let migrator = relora_migrate::Migrator::from_dir(&dir).unwrap();
    assert_eq!(migrator.migrations()[0].irreversible_reason(), None);
    let _ = std::fs::remove_dir_all(&dir);
}
