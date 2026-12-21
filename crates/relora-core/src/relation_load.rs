//! The batched relation-loading engine shared by `include`
//! eager loading and the generated lazy accessor methods.
//!
//! One call loads one relation for a whole slice of parents with
//! a single `IN (...)` query over the deduplicated, non-null
//! parent keys (chunked only past the bound-parameter budget),
//! then groups the fetched targets by key in memory. Parents
//! sharing a key share one slot; null keys (a nullable
//! `belongs_to` foreign key, or a null referenced column) load
//! as empty/`None` without querying. Targets are fetched with
//! the same generated `SELECT` the query builder renders
//! (decoded by column index, no column-name materialization),
//! so soft-deleted targets are
//! excluded and identifiers are validated/quoted as usual;
//! ordering is target primary key ascending for determinism.
//!
//! Key matching canonicalizes keys the way the executor's
//! dialect compares them in the `IN` list (see
//! [`crate::key_map`]): on Postgres, integer and
//! float widths compare numerically (`i32` foreign key against
//! an `i64` or `f64` referenced column), `TIMESTAMPTZ`/`TIME`
//! keys floor to microsecond precision, `JSONB` numbers
//! compare numerically at any depth, and NaN array elements
//! match. Deduplication is one hash map from canonical key
//! to slot index; grouping after that is plain indexing. A fetched row whose key matches no parent
//! key is an error, never silently dropped: Postgres matched
//! it in the `IN` list, so dropping it would lose a row the
//! database said belongs to a parent (this also surfaces
//! custom executors returning rows outside the `IN` list, and
//! text keys Postgres matched only under `BPCHAR` trailing-
//! space or nondeterministic-collation equality, which exact-
//! string grouping cannot represent — see `key_map`).
//!
//! Descriptor metadata is validated against the marker's own
//! metadata and the source model's declared relations before
//! loading, so a forged descriptor/marker pairing (only
//! reachable through hidden derive plumbing) errors instead of
//! loading the wrong rows into the wrong slot.
//!
//! Nested includes (see [`crate::include_spec`]) recurse here:
//! after fetching one level's targets, each nested loader runs
//! once over *all* fetched targets of that level — batched per
//! level across every parent, never per parent row — and an
//! empty level (no rows fetched) runs no nested query at all.
//! To-one multiplicity is checked before descending, so a
//! violating level errors without deeper queries.

use std::collections::hash_map::Entry;
use std::sync::Arc;

use crate::condition::{Condition, Direction, Order};
use crate::error::{Error, Result};
use crate::executor::Executor;
use crate::include_set::IncludeSet;
use crate::key_map::{CanonicalKey, FxHashMap, fx_hash_map_with_capacity};
use crate::loaded::{Loaded, RelationSlot};
use crate::model::Model;
use crate::relation::{Relation, RelationKind, RelationMarker, RelationMeta};
use crate::statement::{SelectSpec, not_trashed_condition, select_locked_sql};
use crate::value::Value;

mod loader;
mod validate;

#[doc(hidden)]
pub use loader::{ErasedExecutor, RelationLoader};
pub(crate) use loader::{GenericLoader, check_no_duplicates};
pub(crate) use validate::validate_relation;
use validate::{RelationKeys, unmatched_error, validate};

/// Lazy `has_many` load for one parent; generated accessor
/// methods call this. Not public API.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] when the relation is not
/// `has_many` or its metadata does not match the models, or a
/// database/decode error.
#[doc(hidden)]
pub async fn load_relation_many<S: Model, T: Model + 'static, Marker: RelationMarker>(
    source: &S,
    relation: Relation<S, T, Marker>,
    executor: &impl Executor,
) -> Result<Vec<Loaded<T>>> {
    if relation.kind() != RelationKind::HasMany {
        return Err(kind_error(relation.meta(), "has_many"));
    }
    let slot = load_one_slot::<S, T>(relation.meta(), Marker::META, source, executor).await?;
    let rows = slot
        .downcast::<Vec<Loaded<T>>>()
        .map_err(|_| slot_error(relation.meta()))?;
    Arc::try_unwrap(rows).map_err(|_| slot_error(relation.meta()))
}

/// Lazy to-one load for one parent; generated accessor methods
/// call this. A null `belongs_to` foreign key (or no matching
/// row) is `Ok(None)` and runs no query in the null case. Not
/// public API.
///
/// # Errors
///
/// Returns [`Error::MultipleRows`] when more than one row
/// matches, [`Error::InvalidQuery`] when the relation is
/// `has_many` or its metadata does not match the models, or a
/// database/decode error.
#[doc(hidden)]
pub async fn load_relation_one<S: Model, T: Model + 'static, Marker: RelationMarker>(
    source: &S,
    relation: Relation<S, T, Marker>,
    executor: &impl Executor,
) -> Result<Option<Loaded<T>>> {
    if relation.kind() == RelationKind::HasMany {
        return Err(kind_error(relation.meta(), "has_one/belongs_to"));
    }
    let slot = load_one_slot::<S, T>(relation.meta(), Marker::META, source, executor).await?;
    let row = slot
        .downcast::<Option<Loaded<T>>>()
        .map_err(|_| slot_error(relation.meta()))?;
    Arc::try_unwrap(row).map_err(|_| slot_error(relation.meta()))
}

/// Loads one relation for one parent through the batched engine
/// (a parent slice of one), returning its slot.
async fn load_one_slot<S: Model, T: Model + 'static>(
    meta: RelationMeta,
    expected: RelationMeta,
    source: &S,
    executor: &impl Executor,
) -> Result<RelationSlot> {
    let erased: &(dyn ErasedExecutor + Send + Sync) = executor;
    let mut slots =
        load_relation_slots::<S, T, ()>(meta, expected, &[], std::slice::from_ref(source), erased)
            .await?;
    slots.pop().ok_or_else(|| slot_error(meta))
}

/// Wrong-kind lazy load; generated code never triggers this, it
/// guards forged descriptors.
fn kind_error(meta: RelationMeta, expected: &str) -> Error {
    Error::invalid_query(format!(
        "relation {} is {}, not {expected}",
        meta.name,
        meta.kind.as_str()
    ))
}

/// Unreachable slot-shape mismatch (engine/accessor invariant).
fn slot_error(meta: RelationMeta) -> Error {
    Error::invalid_query(format!("internal relation loading error for {}", meta.name))
}

/// Loads `meta`'s relation for all `parents`, one slot each,
/// then each `nested` loader once over all fetched targets.
pub(crate) async fn load_relation_slots<
    S: Model,
    T: Model + 'static,
    Nested: IncludeSet + 'static,
>(
    meta: RelationMeta,
    expected: RelationMeta,
    nested: &[Box<dyn RelationLoader<T>>],
    parents: &[S],
    executor: &(dyn ErasedExecutor + Send + Sync),
) -> Result<Vec<RelationSlot>> {
    load_relation_slots_chunked::<S, T, Nested>(
        meta,
        expected,
        nested,
        parents,
        executor,
        executor.dialect_erased().max_params(),
    )
    .await
}

/// [`load_relation_slots`] with an explicit `IN` chunk size, so
/// tests can exercise chunking without 60,000 parents.
async fn load_relation_slots_chunked<S: Model, T: Model + 'static, Nested: IncludeSet + 'static>(
    meta: RelationMeta,
    expected: RelationMeta,
    nested: &[Box<dyn RelationLoader<T>>],
    parents: &[S],
    executor: &(dyn ErasedExecutor + Send + Sync),
    chunk_size: usize,
) -> Result<Vec<RelationSlot>> {
    check_no_duplicates(nested)?;
    let keys = validate::<S, T>(meta, expected)?;
    let dialect = executor.dialect_erased();
    // Index-based grouping: each distinct parent key gets a
    // slot index (first-seen order); parents record only their
    // slot index (`None` for a null key, which loads empty
    // without querying), and fetched rows resolve to a slot
    // index once. Grouping is then plain `Vec` indexing —
    // beyond the one canonical key built per parent/fetched
    // row for the map, no further key clones and no
    // second/third hash maps for groups and slots. Only the
    // key column is converted per parent (`value_at`), never
    // every column.
    let mut parent_slots: Vec<Option<usize>> = Vec::with_capacity(parents.len());
    // Pre-size for the common case (most parents distinct)
    // but cap the guess: parents.len() is only an upper bound
    // on distinct keys, and a load of many parents sharing a
    // few keys (or mostly null) should not allocate a map and
    // vector sized for all of them. Past the cap both grow
    // amortized, which is noise next to the query itself.
    let distinct_guess = parents.len().min(1024);
    // Deduplicated keys to bind, in first-seen (slot) order,
    // keeping an original (uncanonicalized) value for binding
    // so the parameter type matches the parent column.
    let mut distinct: Vec<Value> = Vec::with_capacity(distinct_guess);
    // Canonical key -> slot index. The one hash map in the
    // load, FxHash-keyed with a per-load randomized seed
    // (keys can be attacker-influenced stored values; see
    // `key_map::hash` for the bounded trade-off).
    let mut index_of: FxHashMap<CanonicalKey, usize> = fx_hash_map_with_capacity(distinct_guess);
    for parent in parents {
        let slot = match parent.value_at(keys.parent_index) {
            Some(value) if !value.is_null() => {
                let canonical = CanonicalKey::new(dialect, &value, keys.parent_ty, keys.target_ty);
                Some(match index_of.entry(canonical) {
                    Entry::Occupied(entry) => *entry.get(),
                    Entry::Vacant(entry) => {
                        let index = distinct.len();
                        entry.insert(index);
                        distinct.push(value);
                        index
                    }
                })
            }
            _ => None,
        };
        parent_slots.push(slot);
    }
    if distinct.is_empty() {
        let empty = empty_slot::<T, Nested>(meta.kind);
        return Ok(parents.iter().map(|_| Arc::clone(&empty)).collect());
    }

    let distinct_len = distinct.len();
    let fetched = fetch_targets::<T>(meta, &keys, distinct, executor, chunk_size).await?;

    // Resolve every fetched row to its slot index. A row
    // whose key matches no parent key was matched by the
    // database (or returned by a custom executor outside the
    // `IN` list); dropping it would silently lose data, so it
    // is an error instead. Checked before multiplicity and
    // before descending into nested loaders. The per-slot
    // counts also pre-size the groups below.
    let mut counts: Vec<usize> = vec![0; distinct_len];
    let mut indexed: Vec<(usize, T)> = Vec::with_capacity(fetched.len());
    for (key, target) in fetched {
        let Some(&index) = index_of.get(&key) else {
            return Err(unmatched_error::<T>(meta));
        };
        counts[index] += 1;
        indexed.push((index, target));
    }
    // The canonical keys have done their work; free the map
    // before nested loading allocates its own.
    drop(index_of);

    // To-one multiplicity is checked before descending, so a
    // violating level errors without running nested queries.
    if !meta.kind.is_to_many() && counts.iter().any(|&count| count > 1) {
        return Err(Error::MultipleRows {
            table: T::TABLE.name.to_owned(),
        });
    }

    let loaded = attach_nested::<T, Nested>(indexed, nested, executor).await?;

    // Group by slot index (fetch order is primary-key order
    // within a key, as each key falls in one chunk), then one
    // slot per distinct key; parents sharing a key share the
    // same `Arc` slot.
    let mut groups: Vec<Vec<Loaded<T, Nested>>> = counts
        .iter()
        .map(|&count| Vec::with_capacity(count))
        .collect();
    for (index, row) in loaded {
        groups[index].push(row);
    }
    let mut slots: Vec<RelationSlot> = Vec::with_capacity(groups.len());
    for group in groups {
        slots.push(build_slot::<T, Nested>(meta, group)?);
    }
    let empty = empty_slot::<T, Nested>(meta.kind);
    Ok(parent_slots
        .iter()
        .map(|slot| match slot {
            Some(index) => Arc::clone(&slots[*index]),
            None => Arc::clone(&empty),
        })
        .collect())
}

/// Fetches target rows for the distinct parent keys in `IN`
/// chunks (soft-deleted targets excluded, primary-key order),
/// keeping each row's canonical key for grouping. A fetched
/// row with a null key cannot match any parent (`IN` never
/// matches NULL), so it is an unmatched-row error here rather
/// than a silently dropped row.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for a null-key fetched row,
/// or a database/decode error.
async fn fetch_targets<T: Model>(
    meta: RelationMeta,
    keys: &RelationKeys,
    distinct: Vec<Value>,
    executor: &(dyn ErasedExecutor + Send + Sync),
    chunk_size: usize,
) -> Result<Vec<(CanonicalKey, T)>> {
    let dialect = executor.dialect_erased();
    // One fetched row per distinct key is the to-one shape
    // and a reasonable floor for has-many; reserve that much
    // (capped, like the distinct-key guess, so a huge key set
    // with few matches does not over-allocate) and let the
    // vector grow amortized past it.
    let mut fetched: Vec<(CanonicalKey, T)> = Vec::with_capacity(distinct.len().min(1024));
    // Consume the bind values chunk by chunk through the
    // iterator, moving each into its `IN` condition instead
    // of cloning it there: rendering then clones each value
    // once into the parameter list (the condition API is
    // borrowed), not twice. Iterating is linear in the key
    // count; repeatedly draining the front of the vector
    // would shift the remainder every chunk (quadratic in
    // chunks), and `split_off` would copy the tail instead.
    // Each chunk collects into its own exactly-sized vector
    // (the take iterator's size hint is exact).
    let chunk_size = chunk_size.max(1);
    let mut distinct = distinct.into_iter();
    loop {
        let values: Vec<Value> = distinct.by_ref().take(chunk_size).collect();
        if values.is_empty() {
            break;
        }
        let mut conditions = vec![Condition::In {
            column: keys.target_column,
            values,
        }];
        // Soft-deleted targets are always excluded, exactly as
        // the query builder's default scope.
        if let Some(condition) = not_trashed_condition(&T::TABLE) {
            conditions.push(condition);
        }
        let order = [Order {
            column: keys.target_pk,
            direction: Direction::Asc,
        }];
        let (sql, params) = select_locked_sql(
            executor.dialect_erased(),
            &T::TABLE,
            &SelectSpec {
                conditions: &conditions,
                order: &order,
                limit: None,
                offset: None,
                lock: None,
            },
        )?;
        let rows = executor.fetch_values_erased(sql, params).await?;
        let targets: Vec<T> = rows
            .into_iter()
            .map(|raw| {
                let values = crate::model::coerce_model_values(dialect, &T::TABLE, raw)?;
                T::from_values(values)
            })
            .collect::<Result<Vec<_>>>()?;
        for target in targets {
            match target.value_at(keys.target_index) {
                Some(value) if !value.is_null() => {
                    fetched.push((
                        CanonicalKey::new(dialect, &value, keys.parent_ty, keys.target_ty),
                        target,
                    ));
                }
                _ => return Err(unmatched_error::<T>(meta)),
            }
        }
    }
    Ok(fetched)
}

/// Wraps fetched targets in [`Loaded`] rows carrying their
/// nested relations: each nested loader runs once over every
/// target fetched at this level (batched across all parents and
/// all `IN` chunks, never per parent), and not at all when
/// this level fetched no rows — an empty intermediate level
/// stops the descent.
async fn attach_nested<T: Model, Nested: IncludeSet>(
    fetched: Vec<(usize, T)>,
    nested: &[Box<dyn RelationLoader<T>>],
    executor: &(dyn ErasedExecutor + Send + Sync),
) -> Result<Vec<(usize, Loaded<T, Nested>)>> {
    if nested.is_empty() || fetched.is_empty() {
        // No nested relations (or no rows): typed storage is
        // assembled from zero slots, which `IncludeSet` checks
        // against the nested set — a non-empty nested set with
        // no rows still yields correctly typed empty storage
        // per row through the loader path below only when rows
        // exist; with no rows there is nothing to assemble.
        let mut loaded = Vec::with_capacity(fetched.len());
        for (key, target) in fetched {
            loaded.push((
                key,
                Loaded::from_parts(target, Nested::from_slots(Vec::new())?),
            ));
        }
        return Ok(loaded);
    }
    let (target_keys, targets): (Vec<usize>, Vec<T>) = fetched.into_iter().unzip();
    let mut per_loader = Vec::with_capacity(nested.len());
    for loader in nested {
        per_loader.push(loader.load(&targets, executor).await?);
    }
    Ok(target_keys
        .into_iter()
        .zip(crate::loaded::assemble::<T, Nested>(targets, per_loader)?)
        .collect())
}

/// Builds one parent's slot from its fetched target group.
/// To-one kinds reject more than one row instead of silently
/// picking the first: `has_one` uniqueness and `belongs_to`
/// referenced-column uniqueness are schema concerns, and a
/// violation must surface.
fn build_slot<T: Model + 'static, Nested: IncludeSet + 'static>(
    meta: RelationMeta,
    group: Vec<Loaded<T, Nested>>,
) -> Result<RelationSlot> {
    match meta.kind {
        RelationKind::HasMany => Ok(Arc::new(group)),
        RelationKind::HasOne | RelationKind::BelongsTo => {
            // Already checked before nested loading; kept so the
            // slot invariant does not depend on that ordering.
            if group.len() > 1 {
                return Err(Error::MultipleRows {
                    table: T::TABLE.name.to_owned(),
                });
            }
            Ok(Arc::new(group.into_iter().next()))
        }
    }
}

/// The shared empty slot for a kind: no rows / no row, typed
/// exactly as [`build_slot`] types populated slots so assembly
/// into typed storage succeeds.
fn empty_slot<T: Model + 'static, Nested: IncludeSet + 'static>(
    kind: RelationKind,
) -> RelationSlot {
    match kind {
        RelationKind::HasMany => Arc::new(Vec::<Loaded<T, Nested>>::new()),
        RelationKind::HasOne | RelationKind::BelongsTo => Arc::new(None::<Loaded<T, Nested>>),
    }
}

#[cfg(test)]
mod tests;
