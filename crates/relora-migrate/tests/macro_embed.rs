//! `migrations!` macro embeds paired files at compile time.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[test]
fn migrations_macro_embeds_fixture() {
    let embedded = relora_migrate::migrations!("tests/fixtures/migrations");
    assert_eq!(embedded.len(), 1);
    assert_eq!(embedded[0].version, 20_261_220_220_000);
    assert_eq!(embedded[0].name, "create_fixture");
    assert!(embedded[0].up_sql.contains("CREATE TABLE fixture_t"));
    let migrator = relora_migrate::Migrator::embedded(embedded).unwrap();
    assert_eq!(migrator.migrations()[0].irreversible_reason(), None);
}
