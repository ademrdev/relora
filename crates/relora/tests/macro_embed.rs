//! Facade `relora::migrations!` embeds paired files at compile time.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[test]
fn facade_migrations_macro_embeds_fixture() {
    let embedded = relora::migrations!("../relora-migrate/tests/fixtures/migrations");
    assert_eq!(embedded.len(), 1);
    let migrator = relora::migrate::Migrator::embedded(embedded).unwrap();
    assert_eq!(migrator.migrations()[0].name, "create_fixture");
}
