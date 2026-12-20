//! Include-tree validation, loader execution, and assembly
//! of per-relation slots into per-parent [`Loaded`] rows.

use super::{Loaded, RelationSlot};
use crate::error::Result;
use crate::executor::Executor;
use crate::include_set::IncludeSet;
use crate::model::Model;
use crate::relation_load::{ErasedExecutor, RelationLoader, check_no_duplicates};

/// Validates the whole include tree before any query runs:
/// no relation included twice at one level (at any depth) and
/// every descriptor's metadata matches its marker and the
/// source model's declarations. Runs even when the parent set
/// turns out empty, so a duplicate/invalid include never
/// silently succeeds on an empty result.
pub(super) fn check_loaders<M: Model>(loaders: &[Box<dyn RelationLoader<M>>]) -> Result<()> {
    check_no_duplicates(loaders)?;
    for loader in loaders {
        loader.validate()?;
    }
    Ok(())
}

/// Runs each loader once over the whole parent set, in include
/// order. Sequential on purpose: the executor may be a
/// transaction on one connection. Callers validate first with
/// [`check_loaders`]; loaders re-check duplicates defensively.
pub(super) async fn load_all<M: Model>(
    loaders: &[Box<dyn RelationLoader<M>>],
    parents: &[M],
    executor: &impl Executor,
) -> Result<Vec<Vec<RelationSlot>>> {
    check_no_duplicates(loaders)?;
    let erased: &(dyn ErasedExecutor + Send + Sync) = executor;
    let mut slots = Vec::with_capacity(loaders.len());
    for loader in loaders {
        slots.push(loader.load(parents, erased).await?);
    }
    Ok(slots)
}

/// Transposes per-relation slot lists into per-parent rows,
/// checking each slot's type against its marker as typed
/// storage is assembled. Every loader returns exactly one slot
/// per parent.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] when a loader returned the
/// wrong number of slots or a slot of the wrong type (an
/// internal invariant violation, surfaced instead of an empty
/// accessor result).
pub(crate) fn assemble<M, I: IncludeSet>(
    parents: Vec<M>,
    slots: Vec<Vec<RelationSlot>>,
) -> Result<Vec<Loaded<M, I>>> {
    if slots.len() != I::LEN {
        return Err(crate::error::Error::invalid_query(format!(
            "internal relation loading error: expected {} relation loaders, found {}",
            I::LEN,
            slots.len()
        )));
    }
    let mut per_loader: Vec<std::vec::IntoIter<RelationSlot>> =
        slots.into_iter().map(Vec::into_iter).collect();
    parents
        .into_iter()
        .map(|parent| {
            let relations: Vec<RelationSlot> =
                per_loader.iter_mut().filter_map(Iterator::next).collect();
            Ok(Loaded::from_parts(parent, I::from_slots(relations)?))
        })
        .collect()
}
