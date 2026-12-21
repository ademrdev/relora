//! Type-erased relation loaders: the executor erasure, the
//! loader trait `IncludeQuery` holds, the concrete loader
//! (carrying its nested loaders), and the duplicate-include
//! check. The loading engine itself is in the parent module.

use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;

use super::load_relation_slots;
use super::validate::validate_relation;
use crate::dialect::Dialect;
use crate::error::{Error, Result};
use crate::executor::Executor;
use crate::loaded::RelationSlot;
use crate::model::Model;
use crate::relation::RelationMeta;
use crate::value::Value;

/// The boxed future [`ErasedExecutor::fetch_values_erased`]
/// returns.
type ValuesFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<Vec<Value>>>> + Send + 'a>>;

/// An [`Executor`] erased to its index-decode value fetch, so
/// loaders for different target models can live in one
/// `IncludeQuery` without the executor type appearing in its
/// signature. Rows decode through `Model::from_values` after
/// dialect coercion (identity on Postgres, storage-class
/// mapping on SQLite), matching `fetch_models` semantics.
/// Not public API.
#[doc(hidden)]
pub trait ErasedExecutor: Send + Sync {
    /// The executor's SQL dialect, so relation loading renders
    /// and decodes for the right backend.
    fn dialect_erased(&self) -> Dialect;
    /// Runs `sql` with bound `params`, returning each row's
    /// values in column order (no column names; the loader
    /// knows the target model's column order).
    fn fetch_values_erased(&self, sql: String, params: Vec<Value>) -> ValuesFuture<'_>;
}

impl<E: Executor> ErasedExecutor for E {
    fn dialect_erased(&self) -> Dialect {
        self.dialect()
    }

    fn fetch_values_erased(&self, sql: String, params: Vec<Value>) -> ValuesFuture<'_> {
        Box::pin(async move {
            self.fetch_values(crate::sql::Sql::from_generated(&sql), params)
                .await
        })
    }
}

/// Type-erased loader for one included relation, so
/// `IncludeQuery` can hold relations to different targets.
/// Not public API (it appears in the hidden
/// [`IncludeArg::into_loader`](crate::IncludeArg::into_loader)
/// signature only).
#[doc(hidden)]
pub trait RelationLoader<S>: Send + Sync {
    /// Loads this relation for every parent, returning one slot
    /// per parent in parent order.
    fn load<'a>(
        &'a self,
        parents: &'a [S],
        executor: &'a (dyn ErasedExecutor + Send + Sync),
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RelationSlot>>> + Send + 'a>>;

    /// Validates this loader and its nested loaders against
    /// the source model before any query runs: descriptor
    /// metadata must match its marker and the declared
    /// relations, and no nested level may include a relation
    /// twice. Not public API.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for a duplicate or
    /// invalid include.
    fn validate(&self) -> Result<()>;

    /// Clones the loader (metadata only) for `IncludeQuery::clone`.
    fn clone_loader(&self) -> Box<dyn RelationLoader<S>>;

    /// The relation's metadata, for duplicate-include checks.
    fn meta(&self) -> RelationMeta;
}

/// Rejects including the same relation twice at one level
/// (plain, nested, or both): the accessor would be ambiguous,
/// so fetching errors before any query runs instead of loading
/// the relation twice. Distinct relations never share full
/// metadata (the name differs at least). Nested levels are
/// checked through [`RelationLoader::validate`], which the
/// include terminals run over the whole tree upfront.
pub(crate) fn check_no_duplicates<S>(loaders: &[Box<dyn RelationLoader<S>>]) -> Result<()> {
    for (index, loader) in loaders.iter().enumerate() {
        if loaders[..index]
            .iter()
            .any(|seen| seen.meta() == loader.meta())
        {
            return Err(Error::invalid_query(format!(
                "relation {} is included twice at the same level; \
                 merge nested relations into one spec with `and`",
                loader.meta().name
            )));
        }
    }
    Ok(())
}

/// [`RelationLoader`] for a concrete target model. `Nested` is
/// the nested include set loaded on each target row (`()` for a
/// plain include); it types the slots this loader builds
/// (`Vec<Loaded<T, Nested>>` / `Option<Loaded<T, Nested>>`) so
/// generated accessors downcast to exactly the type they return.
pub(crate) struct GenericLoader<T, Nested = ()> {
    meta: RelationMeta,
    /// The marker's own metadata, which `meta` must equal:
    /// binds the descriptor to its marker so a forged pairing
    /// (descriptor metadata for one relation, marker/accessor
    /// for another) errors instead of loading wrong rows into
    /// the wrong slot.
    expected: RelationMeta,
    nested: Vec<Box<dyn RelationLoader<T>>>,
    marker: PhantomData<fn() -> (T, Nested)>,
}

impl<T, Nested> GenericLoader<T, Nested> {
    /// Creates a loader with no nested relations. Engine tests
    /// only: the metadata is its own expectation.
    #[cfg(test)]
    pub(crate) fn new(meta: RelationMeta) -> Self {
        Self::from_descriptor(meta, meta, Vec::new())
    }

    /// Creates a loader from a descriptor/spec, carrying the
    /// marker's metadata as the expectation `meta` is validated
    /// against, plus the nested loaders for each target row.
    pub(crate) fn from_descriptor(
        meta: RelationMeta,
        expected: RelationMeta,
        nested: Vec<Box<dyn RelationLoader<T>>>,
    ) -> Self {
        Self {
            meta,
            expected,
            nested,
            marker: PhantomData,
        }
    }
}

impl<S: Model, T: Model + 'static, Nested: crate::include_set::IncludeSet + 'static>
    RelationLoader<S> for GenericLoader<T, Nested>
{
    fn load<'a>(
        &'a self,
        parents: &'a [S],
        executor: &'a (dyn ErasedExecutor + Send + Sync),
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RelationSlot>>> + Send + 'a>> {
        Box::pin(load_relation_slots::<S, T, Nested>(
            self.meta,
            self.expected,
            &self.nested,
            parents,
            executor,
        ))
    }

    fn meta(&self) -> RelationMeta {
        self.meta
    }

    fn validate(&self) -> Result<()> {
        validate_relation::<S, T>(self.meta, self.expected)?;
        check_no_duplicates(&self.nested)?;
        for loader in &self.nested {
            loader.validate()?;
        }
        Ok(())
    }

    fn clone_loader(&self) -> Box<dyn RelationLoader<S>> {
        Box::new(Self::from_descriptor(
            self.meta,
            self.expected,
            self.nested
                .iter()
                .map(|loader| loader.clone_loader())
                .collect(),
        ))
    }
}
