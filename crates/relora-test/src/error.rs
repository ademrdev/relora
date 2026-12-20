//! Typed errors for test-database setup.
//!
//! Like `relora-core` errors, these never echo the connection URL
//! (which may contain a password) or data values. The database
//! *name* is included for the safety guard, since that is exactly
//! what the user needs to fix.

use std::fmt;

/// Errors returned by `relora-test` setup and teardown.
///
/// `Debug` is manual and redacted like `Display`: setup sources
/// and rejected identifiers are never printed.
#[non_exhaustive]
pub enum Error {
    /// No URL was given and `RELORA_TEST_DATABASE_URL` is not set
    /// (or is empty). `DATABASE_URL` is deliberately not consulted.
    MissingDatabaseUrl,
    /// The target database name has no `test` token, so setup
    /// was refused before connecting. Pass
    /// [`allow_unsafe`](crate::TestDbBuilder::allow_unsafe) to
    /// override explicitly.
    UnsafeDatabase {
        /// Database name parsed from the URL, if any.
        database: Option<String>,
    },
    /// Malformed URL or invalid builder option. The message never
    /// contains the URL itself.
    InvalidConfig(String),
    /// A schema or table name that is not a plain SQL identifier.
    InvalidIdentifier(String),
    /// A setup/teardown statement failed. Only the operation label
    /// is shown; the driver error is kept in the source chain.
    Setup {
        /// What was being attempted, e.g. `"create test schema"`.
        operation: &'static str,
        /// Underlying driver error (not printed by `Display` or
        /// `Debug`, since driver messages can embed values).
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// Cleanup refused: objects outside the isolated schema
    /// depend on objects inside it (for example a `public` view
    /// or foreign key referencing a test table), or a partition/
    /// inheritance tree crosses the schema boundary, so dropping
    /// the schema would cascade outside the test schema. The schema
    /// was left untouched; drop the external dependents first,
    /// then drop the schema (its name is in `schema`).
    ExternalDependents {
        /// The isolated schema that was not dropped.
        schema: String,
        /// How many external dependent objects were found.
        dependents: i64,
    },
    /// Truncate refused: a listed table is part of a partition
    /// or inheritance tree that crosses the isolated schema
    /// boundary (an internal partition/child of an external
    /// parent, or an internal parent with external
    /// partitions/children). Truncating it would delete rows
    /// visible through relations outside the test schema, so
    /// nothing was truncated. Detach/drop the cross-schema
    /// links first, or truncate a table that is not in such a
    /// tree.
    CrossSchemaInheritance {
        /// The isolated schema.
        schema: String,
        /// How many relations outside the schema are in the
        /// listed tables' partition/inheritance trees.
        external_relations: i64,
    },
    /// An error from `relora-core` / the Postgres driver.
    Core(relora_core::Error),
    /// An error from running migrations.
    Migrate(relora_migrate::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingDatabaseUrl => write!(
                f,
                "no test database URL: pass one to the builder or set \
                 RELORA_TEST_DATABASE_URL"
            ),
            Self::UnsafeDatabase { database } => match database {
                Some(name) => write!(
                    f,
                    "refusing to use database {name:?} for tests: the name \
                     has no \"test\" token (expected a segment equal to \
                     \"test\", starting with \"test_\", or ending with \
                     \"_test\"); rename it or call allow_unsafe() to \
                     override explicitly"
                ),
                None => write!(
                    f,
                    "refusing to use a database URL with no database name \
                     for tests; call allow_unsafe() to override explicitly"
                ),
            },
            Self::InvalidConfig(message) => write!(f, "invalid test database config: {message}"),
            Self::InvalidIdentifier(_) => {
                // Never echo the rejected identifier: it is
                // caller input and may be arbitrary text.
                write!(f, "invalid SQL identifier for test setup")
            }
            Self::Setup { operation, .. } => write!(f, "test database setup failed: {operation}"),
            Self::ExternalDependents { schema, dependents } => write!(
                f,
                "refusing to drop test schema {schema:?}: {dependents} object(s)                  outside the schema depend on objects inside it, and dropping                  would cascade outside the test schema; drop those dependents                  first, then drop the schema"
            ),
            Self::CrossSchemaInheritance {
                schema,
                external_relations,
            } => write!(
                f,
                "refusing to truncate in test schema {schema:?}: the listed                  table(s) belong to a partition/inheritance tree with                  {external_relations} relation(s) outside the schema, and                  truncating would delete rows visible outside the test                  schema; detach or drop the cross-schema links first"
            ),
            Self::Core(err) => write!(f, "{err}"),
            Self::Migrate(err) => write!(f, "migration failed during test setup: {err}"),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingDatabaseUrl => f.write_str("MissingDatabaseUrl"),
            Self::UnsafeDatabase { database } => f
                .debug_struct("UnsafeDatabase")
                .field("database", database)
                .finish(),
            Self::InvalidConfig(message) => f.debug_tuple("InvalidConfig").field(message).finish(),
            Self::InvalidIdentifier(_) => f
                .debug_tuple("InvalidIdentifier")
                .field(&"<redacted>")
                .finish(),
            Self::Setup { operation, .. } => f
                .debug_struct("Setup")
                .field("operation", operation)
                .field("source", &"<redacted driver error>")
                .finish(),
            Self::ExternalDependents { schema, dependents } => f
                .debug_struct("ExternalDependents")
                .field("schema", schema)
                .field("dependents", dependents)
                .finish(),
            Self::CrossSchemaInheritance {
                schema,
                external_relations,
            } => f
                .debug_struct("CrossSchemaInheritance")
                .field("schema", schema)
                .field("external_relations", external_relations)
                .finish(),
            Self::Core(err) => f.debug_tuple("Core").field(err).finish(),
            Self::Migrate(err) => f.debug_tuple("Migrate").field(err).finish(),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Setup { source, .. } => Some(source.as_ref()),
            Self::Core(err) => Some(err),
            Self::Migrate(err) => Some(err),
            _ => None,
        }
    }
}

impl From<relora_core::Error> for Error {
    fn from(err: relora_core::Error) -> Self {
        Self::Core(err)
    }
}

impl From<relora_migrate::Error> for Error {
    fn from(err: relora_migrate::Error) -> Self {
        Self::Migrate(err)
    }
}

/// Result type for `relora-test` operations.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_display_redact_identifiers_and_sources() {
        let err = Error::InvalidIdentifier("users; DROP TABLE secret".to_owned());
        assert!(!err.to_string().contains("secret"), "{err}");
        assert!(!format!("{err:?}").contains("secret"), "{err:?}");
        let err = Error::Setup {
            operation: "create test schema",
            source: Box::new(std::io::Error::other("host secret-password")),
        };
        assert!(!err.to_string().contains("secret-password"), "{err}");
        assert!(!format!("{err:?}").contains("secret-password"), "{err:?}");
        // Source remains available on explicit opt-in.
        assert!(std::error::Error::source(&err).is_some());
    }

    #[test]
    fn unsafe_database_message_names_database_not_url() {
        let err = Error::UnsafeDatabase {
            database: Some("production".to_owned()),
        };
        let text = err.to_string();
        assert!(text.contains("production"), "{text}");
        assert!(text.contains("allow_unsafe"), "{text}");
    }
}
