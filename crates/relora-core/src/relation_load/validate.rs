//! Relation metadata validation: descriptor metadata must
//! match its marker and the source model's declarations, the
//! target table must match, and both key columns must exist.

use crate::error::{Error, Result};
use crate::meta::ColumnType;
use crate::model::Model;
use crate::relation::{RelationKind, RelationMeta};

/// A fetched target row whose key matches no parent key (or is
/// null): surfaced, never dropped. Names the relation and
/// tables only, never key values.
pub(super) fn unmatched_error<T: Model>(meta: RelationMeta) -> Error {
    Error::invalid_query(format!(
        "relation {} fetched a row from table {} whose key matches no parent key; \
         key column types may compare differently in Postgres than they group \
         (for example BPCHAR trailing spaces or a nondeterministic collation)",
        meta.name,
        T::TABLE.name
    ))
}

/// Column positions/names a relation load needs, after checking
/// the metadata against both models.
pub(super) struct RelationKeys {
    /// Index of the key column in the source model's values.
    pub(super) parent_index: usize,
    /// Index of the key column in the target model's values.
    pub(super) target_index: usize,
    /// Key column name on the target table (for the `IN` list).
    pub(super) target_column: &'static str,
    /// Target primary-key column (deterministic ordering).
    pub(super) target_pk: &'static str,
    /// Declared type of the parent key column, for canonical
    /// key conversion (see [`crate::key_map`]).
    pub(super) parent_ty: ColumnType,
    /// Declared type of the target key column, for canonical
    /// key conversion (see [`crate::key_map`]).
    pub(super) target_ty: ColumnType,
}

/// Validates relation metadata against the source/target
/// models before any query runs (the include terminals call
/// this over the whole spec tree upfront, even for an empty
/// parent set).
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] when the metadata does not
/// match its marker, is not declared, or does not fit the
/// models.
pub(crate) fn validate_relation<S: Model, T: Model>(
    meta: RelationMeta,
    expected: RelationMeta,
) -> Result<()> {
    validate_basic::<S, T>(meta, expected).map(|_| ())
}

/// The checks shared by relation loading and joins: metadata
/// must equal its marker's, be declared on the source with
/// exactly this metadata, the target table must match, and
/// both key columns must exist. Returns the key column names
/// as `(source_column, target_column)`. Unlike [`validate`],
/// no target primary key is required (joins do not order by
/// it).
pub(super) fn validate_basic<S: Model, T: Model>(
    meta: RelationMeta,
    expected: RelationMeta,
) -> Result<(&'static str, &'static str)> {
    if meta != expected {
        return Err(Error::invalid_query(format!(
            "relation descriptor {} does not match its marker metadata ({}); \
         descriptors come from #[derive(Model)] and cannot be paired \
         with another relation's marker",
            meta.name, expected.name
        )));
    }
    if !S::RELATIONS.contains(&meta) {
        return Err(Error::invalid_query(format!(
            "relation {} is not declared on table {}",
            meta.name,
            S::TABLE.name
        )));
    }
    if meta.target_table != T::TABLE.name {
        return Err(Error::invalid_query(format!(
            "relation {} targets table {}, not {}",
            meta.name,
            meta.target_table,
            T::TABLE.name
        )));
    }
    let (parent_column, target_column) = match meta.kind {
        RelationKind::HasMany | RelationKind::HasOne => (meta.local_key, meta.foreign_key),
        RelationKind::BelongsTo => (meta.foreign_key, meta.local_key),
    };
    column_index(&S::TABLE, parent_column, meta)?;
    column_index(&T::TABLE, target_column, meta)?;
    Ok((parent_column, target_column))
}

/// Validates relation metadata against the source/target models:
/// it must equal its marker's metadata (guarding forged
/// descriptor/marker pairings), be a declared relation of the
/// source with exactly this metadata, the target table must
/// match, both key columns must exist, and the target must
/// have a primary key to order by.
pub(super) fn validate<S: Model, T: Model>(
    meta: RelationMeta,
    expected: RelationMeta,
) -> Result<RelationKeys> {
    let (parent_column, target_column) = validate_basic::<S, T>(meta, expected)?;
    let parent_index = column_index(&S::TABLE, parent_column, meta)?;
    let target_index = column_index(&T::TABLE, target_column, meta)?;
    let target_pk = T::TABLE
        .primary_key()
        .map(|column| column.name)
        .ok_or_else(|| {
            Error::invalid_query(format!(
                "relation {} target table {} has no primary-key column to order by",
                meta.name,
                T::TABLE.name
            ))
        })?;
    let parent_ty = S::TABLE.columns[parent_index].ty;
    let target_ty = T::TABLE.columns[target_index].ty;
    Ok(RelationKeys {
        parent_index,
        target_index,
        target_column,
        target_pk,
        parent_ty,
        target_ty,
    })
}

/// Position of `column` in `table`'s metadata.
fn column_index(table: &crate::meta::TableMeta, column: &str, meta: RelationMeta) -> Result<usize> {
    table
        .columns
        .iter()
        .position(|candidate| candidate.name == column)
        .ok_or_else(|| {
            Error::invalid_query(format!(
                "relation {} key column {column} does not exist on table {}",
                meta.name, table.name
            ))
        })
}
