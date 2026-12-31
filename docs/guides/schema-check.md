---
title: Schema-drift checking (relora check)
kind: guide
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Schema-drift checking (`relora check`)

Compile-time types do not check structs against the live database,
and the CLI cannot know your Rust models, so the expected schema
travels as a JSON manifest built from model metadata. Canonical
depth: the rustdoc guide at
<https://docs.rs/relora/latest/relora/guides/schema_check/index.html>.

```rust
// Fragment, assuming `User` and `Post` models.
let manifest = relora::SchemaManifest::builder()
    .model::<User>()
    .model::<Post>()
    .build()?;
std::fs::write("schema-manifest.json", manifest.to_json())?;
```

```text
relora check --manifest schema-manifest.json --database-url "$DATABASE_URL"
# options: --schema <name> (default public; search_path is not
# consulted), --format text|json. Exit 0 = no error-severity
# drift, 1 = drift found, 2 = the check itself failed.
```

`relora::check_schema(&db, &manifest, "public")` is the library
form. The check is Postgres-only for now and approximate by design:
it verifies tables, columns, nullability, primary keys,
single-column uniqueness (valid, non-partial, non-expression unique
index), and mapped types (`TIMESTAMPTZ`/`JSONB` only, as on decode;
domain types resolve recursively to their base type, including
domain `NOT NULL`/defaults; default *presence* is checked for
`#[relora(default)]`/`generated` columns but default expressions are
not compared; lengths/precisions, check constraints, foreign keys,
and non-unique indexes are not checked; custom-typed columns skip
the type check; views are not introspected, so a model mapped to a
view reports as a missing table). Drift that breaks model inserts —
an extra `NOT NULL` column with no default, or a missing
generated/default on a `NOT NULL` column — is error-severity
(exit `1`); other extra-column/default drift is a warning.
