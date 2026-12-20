//! Forged-descriptor/marker regressions (audit M1) and the
//! eight-relation include cap.
//!
//! Descriptors are derive-only and the include-set traits are
//! sealed (compile-fail doctests cover those), so the only way
//! to assemble an inconsistent descriptor is deliberate use of
//! the hidden derive plumbing (`Relation::__from_derive`).
//! These tests do exactly that and assert loading validates
//! descriptor metadata against the marker and the declared
//! relations: a forged pairing errors before any query, and a
//! forged marker with a lying slot type errors at assembly —
//! never wrong rows, never an empty accessor result.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use relora::Loaded;
use relora::Model as DeriveModel;
use relora::core::{Error, IncludeMarker, IncludeSet, Relation, RelationMarker, RelationMeta};

use crate::support::{Post, Profile, Stub, User, UserPosts, UserProfile, post, user};

#[tokio::test]
async fn descriptor_paired_with_wrong_marker_errors_before_query() {
    // Posts metadata + target, profile marker: including this
    // would record the profile marker while loading posts.
    let forged = Relation::<User, Post, UserProfile>::__from_derive(User::POSTS.meta());
    let stub = Stub::default();
    let err = User::query()
        .include(forged)
        .fetch_all(&stub)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert!(err.to_string().contains("marker"), "{err}");
    assert_eq!(stub.call_count(), 0, "validated before any query");

    // Profile metadata + target, posts marker: the mirror.
    let forged = Relation::<User, Profile, UserPosts>::__from_derive(User::PROFILE.meta());
    let stub = Stub::default();
    let err = User::query()
        .include(forged)
        .fetch_all(&stub)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 0);
}

#[tokio::test]
async fn forged_lazy_descriptor_errors_before_query() {
    let forged = Relation::<User, Post, UserProfile>::__from_derive(User::POSTS.meta());
    let stub = Stub::default();
    let err = relora::core::load_relation_many(&user(1), forged, &stub)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 0);
}

/// A hand-written marker claiming the posts metadata but a
/// profile slot shape. Manual marker implementations are
/// unsupported; this proves even they cannot produce a lying
/// accessor — assembly rejects the mistyped slot.
struct LyingMarker;

impl RelationMarker for LyingMarker {
    type Slot = Vec<Loaded<Profile>>;
    const META: RelationMeta = User::POSTS.meta();
}

impl IncludeMarker<()> for LyingMarker {
    type Entry = LyingMarker;
}

#[tokio::test]
async fn forged_marker_with_lying_slot_type_errors_at_assembly() {
    let forged = Relation::<User, Post, LyingMarker>::__from_derive(User::POSTS.meta());
    let stub = Stub::default();
    stub.queue(&[user(1)]);
    stub.queue(&[post(10, 1, None)]);
    let err = User::query()
        .include(forged)
        .fetch_all(&stub)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert!(err.to_string().contains("wrong type"), "{err}");
}

/// Parent with eight relations: the include-set cap.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(has_many(name = "a1", target = EightChild, foreign_key = "a1"))]
#[relora(has_many(name = "a2", target = EightChild, foreign_key = "a2"))]
#[relora(has_many(name = "a3", target = EightChild, foreign_key = "a3"))]
#[relora(has_many(name = "a4", target = EightChild, foreign_key = "a4"))]
#[relora(has_many(name = "a5", target = EightChild, foreign_key = "a5"))]
#[relora(has_many(name = "a6", target = EightChild, foreign_key = "a6"))]
#[relora(has_many(name = "a7", target = EightChild, foreign_key = "a7"))]
#[relora(has_many(name = "a8", target = EightChild, foreign_key = "a8"))]
pub struct EightParent {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
}

/// Target with eight foreign keys.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
pub struct EightChild {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Foreign key 1.
    pub a1: i64,
    /// Foreign key 2.
    pub a2: i64,
    /// Foreign key 3.
    pub a3: i64,
    /// Foreign key 4.
    pub a4: i64,
    /// Foreign key 5.
    pub a5: i64,
    /// Foreign key 6.
    pub a6: i64,
    /// Foreign key 7.
    pub a7: i64,
    /// Foreign key 8.
    pub a8: i64,
}

#[tokio::test]
async fn eight_relations_at_the_cap_include_and_load() {
    let stub = Stub::default();
    stub.queue(&[EightParent { id: 1 }]);
    for _ in 0..8 {
        stub.queue::<EightChild>(&[]);
    }
    let parents = EightParent::query()
        .include(EightParent::A1)
        .include(EightParent::A2)
        .include(EightParent::A3)
        .include(EightParent::A4)
        .include(EightParent::A5)
        .include(EightParent::A6)
        .include(EightParent::A7)
        .include(EightParent::A8)
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(stub.call_count(), 9, "parents + eight relations");
    assert_eq!(parents[0].included_count(), 8);
    assert!(parents[0].a1().is_empty());
    assert!(parents[0].a8().is_empty());
    // The include set itself reports the cap length.
    assert_eq!(
        include_set_len::<(
            EightParentA1,
            EightParentA2,
            EightParentA3,
            EightParentA4,
            EightParentA5,
            EightParentA6,
            EightParentA7,
            EightParentA8,
        )>(),
        8
    );
}

/// Length of an include set type.
fn include_set_len<I: IncludeSet>() -> usize {
    I::LEN
}
