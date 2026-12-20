//! The include-set type machinery: which relations a
//! [`Loaded`](crate::Loaded) row carries, tracked in its type.
//!
//! An include set is a tuple of generated per-relation marker
//! types in include order (`(UserPosts, UserProfile)`). A
//! marker is generic over its nested include set
//! (`UserPosts<(PostComments,)>` for a nested include, plain
//! `UserPosts` being `UserPosts<()>`), so the set records the
//! whole include tree in the type. [`Includes`] proves a marker
//! is in the set (generated accessors bound on it, so a
//! non-included accessor is a compile error) and
//! [`AppendInclude`] grows the set when `include` chains.
//! Tuples of up to eight markers are supported per level.
//!
//! [`Includes`], [`AppendInclude`], and [`IncludeSet`] are
//! sealed: they are implemented only for the tuple forms above,
//! so user code cannot forge an include set that claims a
//! relation was loaded when it was not:
//!
//! ```compile_fail
//! use relora_core::{IncludeZero, Includes, RelationKind, RelationMarker, RelationMeta};
//!
//! struct Fake;
//! impl RelationMarker for Fake {
//!     type Slot = ();
//!     const META: RelationMeta = RelationMeta::__from_derive(
//!         "fake",
//!         RelationKind::HasMany,
//!         "fakes",
//!         "owner_id",
//!         "id",
//!     );
//! }
//! // Sealed: `()` does not include `Fake`, and this cannot be
//! // implemented by hand.
//! impl Includes<Fake, IncludeZero> for () {
//!     const INDEX: usize = 0;
//! }
//! ```
//!
//! ```compile_fail
//! use relora_core::{AppendInclude, RelationKind, RelationMarker, RelationMeta};
//!
//! struct Fake;
//! impl RelationMarker for Fake {
//!     type Slot = ();
//!     const META: RelationMeta = RelationMeta::__from_derive(
//!         "fake",
//!         RelationKind::HasMany,
//!         "fakes",
//!         "owner_id",
//!         "id",
//!     );
//! }
//! // Sealed: appending is defined only by Relora's tuple impls.
//! impl AppendInclude<Fake> for () {
//!     type Output = (Fake,);
//! }
//! ```

use std::marker::PhantomData;
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::loaded::RelationSlot;
use crate::relation::RelationMarker;

/// Sealing for the include-set traits: implemented only for
/// `()` and tuples of up to eight markers.
mod sealed {
    /// Marker supertrait of the include-set traits.
    pub trait Sealed {}
    impl Sealed for () {}
}

/// A set of included relations: `()` (none) or a tuple of up to
/// eight generated relation markers.
///
/// Sealed and implemented only for those tuple forms. The
/// associated [`Storage`](IncludeSet::Storage) is the typed
/// tuple of loaded relation slots a
/// [`Loaded`](crate::Loaded) row carries — one
/// `Arc<Marker::Slot>` per marker, in include order — so an
/// accessor reads a slot whose type is fixed by the include
/// set itself, with no runtime downcast on the accessor path.
/// Slot types are checked once, when fetched rows are assembled
/// into [`Loaded`](crate::Loaded) rows; a mismatch there (only
/// reachable through Relora-internal bugs or deliberate use of
/// hidden derive-only plumbing with inconsistent metadata) is
/// an error from the fetch, never an empty accessor result.
pub trait IncludeSet: sealed::Sealed + 'static {
    /// Typed slot storage: `()` for no relations, otherwise a
    /// tuple of `Arc<Marker::Slot>` in include order.
    type Storage: Clone + Send + Sync;

    /// Number of relations in the set.
    const LEN: usize;

    /// Assembles typed storage from type-erased loader slots,
    /// checking each slot's type against its marker. Loader
    /// plumbing; not called by users.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] when the slot count or a
    /// slot type does not match the include set.
    #[doc(hidden)]
    fn from_slots(slots: Vec<RelationSlot>) -> Result<Self::Storage>;
}

impl IncludeSet for () {
    type Storage = ();
    const LEN: usize = 0;

    fn from_slots(slots: Vec<RelationSlot>) -> Result<Self::Storage> {
        if slots.is_empty() {
            Ok(())
        } else {
            Err(slot_count_error(0, slots.len()))
        }
    }
}

/// Slot-count mismatch while assembling a [`Loaded`] row.
///
/// [`Loaded`]: crate::Loaded
fn slot_count_error(expected: usize, found: usize) -> Error {
    Error::invalid_query(format!(
        "internal relation loading error: expected {expected} relation slots, found {found}"
    ))
}

/// Downcasts one erased loader slot to its marker's slot type.
fn downcast_slot<Marker: RelationMarker>(slot: Option<RelationSlot>) -> Result<Arc<Marker::Slot>> {
    slot.ok_or_else(|| slot_count_error(1, 0))?
        .downcast::<Marker::Slot>()
        .map_err(|_| {
            Error::invalid_query(format!(
                "internal relation loading error: slot for relation {} has the wrong type",
                Marker::META.name
            ))
        })
}

/// Proof that an include set contains `Marker`, at slot `INDEX`.
///
/// Generated accessors bound on this trait; the `Index` parameter
/// (a Peano numeral: [`IncludeZero`] / [`IncludeSucc`]) is what
/// lets one trait cover every tuple position without overlapping
/// implementations. Users never name `Index` — it is inferred —
/// but generic code may bound on `I: Includes<Marker, Idx>` to
/// require an included relation. Sealed: only Relora's tuple
/// implementations exist, so the proof cannot be forged.
pub trait Includes<Marker, Index>: IncludeSet
where
    Marker: RelationMarker,
{
    /// Slot position of `Marker` in the include set, matching
    /// include order.
    const INDEX: usize;

    /// The typed slot for `Marker` in `storage`. Generated
    /// accessor plumbing; not called by users.
    #[doc(hidden)]
    fn slot(storage: &Self::Storage) -> &Arc<Marker::Slot>;
}

/// Peano zero for [`Includes`] indices. Generated-code plumbing;
/// never named by users.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IncludeZero;

/// Peano successor for [`Includes`] indices. Generated-code
/// plumbing; never named by users.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IncludeSucc<I>(PhantomData<fn() -> I>);

/// Appending `Marker` to an include set. Implemented for tuples
/// of up to seven markers (eight included relations maximum).
/// Sealed, like [`Includes`].
pub trait AppendInclude<Marker>: IncludeSet
where
    Marker: RelationMarker,
{
    /// The include set with `Marker` appended.
    type Output: IncludeSet;
}

/// Generates the sealed / [`IncludeSet`] / [`Includes`] /
/// [`AppendInclude`] implementations for every tuple prefix of
/// the eight marker positions. Each entry is
/// `(marker, slot index, Peano index)`.
macro_rules! include_tuples {
    (@build [$($pre:ident, $pre_idx:tt, $pre_peano:ty;)*]
        ($next:ident, $next_idx:tt, $next_peano:ty)
        $(($rest:ident, $rest_idx:tt, $rest_peano:ty))*) => {
        // `AppendInclude` for the prefix tuple (arity < 8 here).
        impl<$($pre: RelationMarker,)* Marker: RelationMarker>
            AppendInclude<Marker> for ($($pre,)*)
        {
            type Output = ($($pre,)* Marker,);
        }
        // The prefix plus `$next`: sealed, storage, and one
        // `Includes` proof per position.
        impl<$($pre,)* $next> sealed::Sealed for ($($pre,)* $next,) {}
        impl<$($pre: RelationMarker,)* $next: RelationMarker>
            IncludeSet for ($($pre,)* $next,)
        {
            type Storage = ($(Arc<$pre::Slot>,)* Arc<$next::Slot>,);
            const LEN: usize = $next_idx + 1;

            fn from_slots(slots: Vec<RelationSlot>) -> Result<Self::Storage> {
                if slots.len() != Self::LEN {
                    return Err(slot_count_error(Self::LEN, slots.len()));
                }
                let mut iter = slots.into_iter();
                Ok((
                    $(downcast_slot::<$pre>(iter.next())?,)*
                    downcast_slot::<$next>(iter.next())?,
                ))
            }
        }
        include_tuples!(@includes
            [$($pre, $pre_idx, $pre_peano;)* $next, $next_idx, $next_peano;]
            [$($pre,)* $next,]);
        include_tuples!(@build
            [$($pre, $pre_idx, $pre_peano;)* $next, $next_idx, $next_peano;]
            $(($rest, $rest_idx, $rest_peano))*);
    };
    (@build [$($pre:ident, $pre_idx:tt, $pre_peano:ty;)*]) => {};
    (@includes
        [$marker:ident, $idx:tt, $peano:ty;
         $($rest:ident, $rest_idx:tt, $rest_peano:ty;)*]
        [$($all:ident,)*]) => {
        impl<$($all: RelationMarker),*> Includes<$marker, $peano>
            for ($($all,)*)
        {
            const INDEX: usize = $idx;

            fn slot(storage: &Self::Storage) -> &Arc<$marker::Slot> {
                &storage.$idx
            }
        }
        include_tuples!(@includes
            [$($rest, $rest_idx, $rest_peano;)*] [$($all,)*]);
    };
    (@includes [] [$($all:ident,)*]) => {};
}
include_tuples!(@build []
    (A, 0, IncludeZero)
    (B, 1, IncludeSucc<IncludeZero>)
    (C, 2, IncludeSucc<IncludeSucc<IncludeZero>>)
    (D, 3, IncludeSucc<IncludeSucc<IncludeSucc<IncludeZero>>>)
    (E, 4, IncludeSucc<IncludeSucc<IncludeSucc<IncludeSucc<IncludeZero>>>>)
    (F, 5, IncludeSucc<IncludeSucc<IncludeSucc<IncludeSucc<IncludeSucc<IncludeZero>>>>>)
    (G, 6, IncludeSucc<IncludeSucc<IncludeSucc<IncludeSucc<IncludeSucc<IncludeSucc<IncludeZero>>>>>>)
    (H, 7, IncludeSucc<IncludeSucc<IncludeSucc<IncludeSucc<IncludeSucc<IncludeSucc<IncludeSucc<IncludeZero>>>>>>>)
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relation::{RelationKind, RelationMeta};

    macro_rules! marker {
        ($name:ident, $relation:literal) => {
            struct $name;
            impl RelationMarker for $name {
                type Slot = usize;
                const META: RelationMeta = RelationMeta::__from_derive(
                    $relation,
                    RelationKind::HasMany,
                    "targets",
                    "owner_id",
                    "id",
                );
            }
        };
    }
    marker!(A, "a");
    marker!(B, "b");
    marker!(C, "c");
    marker!(D, "d");
    marker!(E, "e");
    marker!(F, "f");
    marker!(G, "g");
    marker!(H, "h");

    fn assert_append<T: AppendInclude<H, Output = (A, B, C, D, E, F, G, H)>>() {}

    #[test]
    fn indices_match_include_order_up_to_eight() {
        assert_eq!(<(A,) as Includes<A, IncludeZero>>::INDEX, 0);
        assert_eq!(
            <(A, B, C) as Includes<B, IncludeSucc<IncludeZero>>>::INDEX,
            1
        );
        assert_eq!(
            <(A, B, C, D, E, F, G, H) as Includes<
                H,
                IncludeSucc<
                    IncludeSucc<
                        IncludeSucc<
                            IncludeSucc<IncludeSucc<IncludeSucc<IncludeSucc<IncludeZero>>>>,
                        >,
                    >,
                >,
            >>::INDEX,
            7
        );
        // Append grows the tuple type, up to the eight cap.
        assert_append::<(A, B, C, D, E, F, G)>();
        assert_eq!(<(A, B, C, D, E, F, G, H) as IncludeSet>::LEN, 8);
        assert_eq!(<() as IncludeSet>::LEN, 0);
    }

    #[test]
    fn storage_is_typed_and_checked_at_assembly() {
        let storage = <(A, B) as IncludeSet>::from_slots(vec![
            Arc::new(10_usize) as RelationSlot,
            Arc::new(20_usize) as RelationSlot,
        ])
        .unwrap();
        assert_eq!(**<(A, B) as Includes<A, IncludeZero>>::slot(&storage), 10);
        assert_eq!(
            **<(A, B) as Includes<B, IncludeSucc<IncludeZero>>>::slot(&storage),
            20
        );
        // Wrong slot type / count are assembly errors, never a
        // silently empty accessor result.
        let err =
            <(A,) as IncludeSet>::from_slots(vec![Arc::new("wrong".to_owned()) as RelationSlot])
                .unwrap_err();
        assert!(err.to_string().contains("relation a"), "{err}");
        assert!(<(A, B) as IncludeSet>::from_slots(vec![]).is_err());
        assert!(<() as IncludeSet>::from_slots(vec![Arc::new(1_usize) as RelationSlot]).is_err());
    }
}
