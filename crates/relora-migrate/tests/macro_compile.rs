//! A2-M2 regression: `migrations!` validates calendar/slug at
//! compile time and supports absolute directory paths. Uses a
//! throwaway crate and nested `cargo check`.
//!
//! Ignored by default (audit A3-M2): three nested `cargo check`
//! runs took ~295s and dominated the workspace suite. CI runs it
//! explicitly in the `macro-probe` job; locally:
//! `cargo test -p relora-migrate --test macro_compile -- --ignored`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn write_crate(root: &Path, migrations_dir: &Path) {
    std::fs::create_dir_all(root.join("src")).unwrap();
    let migrate_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    std::fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"macro-probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
             [dependencies]\nrelora-migrate = {{ path = {:?} }}\n\n[workspace]\n",
            migrate_path.to_string_lossy()
        ),
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        format!(
            "pub const M: &[relora_migrate::EmbeddedMigration] = \
             relora_migrate::migrations!({:?});\n",
            migrations_dir.to_string_lossy()
        ),
    )
    .unwrap();
}

fn check(root: &Path) -> (bool, String) {
    let output = Command::new(env!("CARGO"))
        .args(["check", "--offline", "--quiet"])
        .current_dir(root)
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn write_pair(dir: &Path, stem: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(format!("{stem}.up.sql")), "SELECT 1;").unwrap();
    std::fs::write(dir.join(format!("{stem}.down.sql")), "SELECT 1;").unwrap();
}

#[test]
#[ignore = "nested cargo check probe (~minutes); run in CI macro-probe job or with --ignored"]
fn macro_validates_and_supports_absolute_paths() {
    let base = std::env::temp_dir().join(format!("relora-macro-probe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let crate_root = base.join("probe");

    // Absolute path with a valid pair compiles.
    let good = base.join("good");
    write_pair(&good, "20261220220000_create_users");
    write_crate(&crate_root, &good);
    let (ok, stderr) = check(&crate_root);
    assert!(ok, "absolute path should compile: {stderr}");

    // Month 13 must fail at compile time.
    let bad_month = base.join("bad_month");
    write_pair(&bad_month, "20261301220000_create_users");
    write_crate(&crate_root, &bad_month);
    let (ok, stderr) = check(&crate_root);
    assert!(!ok, "month 13 should not compile");
    assert!(stderr.contains("not a valid UTC timestamp"), "{stderr}");

    // Bad slug must fail at compile time.
    let bad_slug = base.join("bad_slug");
    write_pair(&bad_slug, "20261220220000_BadName");
    write_crate(&crate_root, &bad_slug);
    let (ok, stderr) = check(&crate_root);
    assert!(!ok, "BadName slug should not compile");
    assert!(stderr.contains("invalid migration name"), "{stderr}");

    let _ = std::fs::remove_dir_all(&base);
}
