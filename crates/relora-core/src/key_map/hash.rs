//! A small FxHash-style hasher for canonical-key maps.
//!
//! Relation loading hashes one canonical key per parent and
//! per fetched row; the standard library's `SipHash` is
//! DoS-resistant but comparatively slow for these short,
//! already-canonical keys. This is the rotate-xor-multiply
//! construction
//! rustc uses for its own internal maps (FxHash): each word
//! is folded in with a rotation, an xor, and a multiply by
//! an odd constant, which spreads sequential integer keys
//! (the common relation key) well across buckets.
//!
//! Trade-off, stated plainly: `FxHash` is **not** a
//! hash-flooding-resistant hash function, and database keys
//! are not automatically trusted — a text, byte, JSON, or
//! array key column can hold attacker-chosen values stored
//! earlier. Two bounds keep that from being an unbounded
//! denial-of-service surface here. First, each map is seeded
//! from the standard library's randomized `RandomState`
//! (one `SipHash` per map, not per key; see
//! [`fx_hash_map_with_capacity`]), so a collision set crafted
//! offline against a fixed seed does not transfer to a given
//! load's map. That is a mitigation, not a proof: it does
//! not make `FxHash` a DoS-resistant hash, and an attacker who
//! can adaptively probe a live process is outside what this
//! claims. Second, the exposure is bounded by one load: the
//! map holds only the distinct non-null parent keys of that
//! load, is dropped when the load finishes, and fetched rows
//! only look up in it. In the worst case collisions degrade
//! that one load's grouping; they cannot poison a
//! long-lived map or accumulate across requests. Do not
//! reuse this hasher for long-lived maps or maps whose size
//! an attacker controls without bound.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};

/// The `FxHash` multiplier (an odd constant with good bit
/// dispersion, as used by rustc-hash).
const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

/// `FxHash`-style hasher; see the module docs for the
/// construction and its limits. The running hash starts at
/// a per-map seed (zero only for the deterministic default
/// used in tests).
#[derive(Debug, Default)]
pub(crate) struct FxHasher {
    hash: u64,
}

impl FxHasher {
    /// A hasher whose running hash starts at `seed`.
    fn with_seed(seed: u64) -> Self {
        Self { hash: seed }
    }

    /// Folds one word into the running hash.
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(SEED);
    }
}

impl Hasher for FxHasher {
    fn finish(&self) -> u64 {
        self.hash
    }

    fn write(&mut self, mut bytes: &[u8]) {
        // Fold whole words first, then the tail in shrinking
        // pieces, so every byte influences the result exactly
        // once regardless of length.
        while bytes.len() >= 8 {
            let (word, rest) = bytes.split_at(8);
            self.add(u64::from_le_bytes(word.try_into().unwrap_or([0; 8])));
            bytes = rest;
        }
        if bytes.len() >= 4 {
            let (word, rest) = bytes.split_at(4);
            self.add(u64::from(u32::from_le_bytes(
                word.try_into().unwrap_or([0; 4]),
            )));
            bytes = rest;
        }
        if bytes.len() >= 2 {
            let (word, rest) = bytes.split_at(2);
            self.add(u64::from(u16::from_le_bytes(
                word.try_into().unwrap_or([0; 2]),
            )));
            bytes = rest;
        }
        if let Some((&byte, _)) = bytes.split_first() {
            self.add(u64::from(byte));
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    fn write_u16(&mut self, value: u16) {
        self.add(u64::from(value));
    }

    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }

    fn write_usize(&mut self, value: usize) {
        self.add(u64::try_from(value).unwrap_or(u64::MAX));
    }

    fn write_i8(&mut self, value: i8) {
        self.add(u64::from(value.cast_unsigned()));
    }

    fn write_i16(&mut self, value: i16) {
        self.add(u64::from(value.cast_unsigned()));
    }

    fn write_i32(&mut self, value: i32) {
        self.add(u64::from(value.cast_unsigned()));
    }

    fn write_i64(&mut self, value: i64) {
        self.add(value.cast_unsigned());
    }

    fn write_isize(&mut self, value: isize) {
        self.add(u64::try_from(value.cast_unsigned()).unwrap_or(u64::MAX));
    }

    fn write_u128(&mut self, value: u128) {
        let bytes = value.to_le_bytes();
        let (low, high) = bytes.split_at(8);
        self.add(u64::from_le_bytes(low.try_into().unwrap_or([0; 8])));
        self.add(u64::from_le_bytes(high.try_into().unwrap_or([0; 8])));
    }

    fn write_i128(&mut self, value: i128) {
        self.write_u128(value.cast_unsigned());
    }
}

/// Builds [`FxHasher`]s sharing one per-map seed; see the
/// module docs for why the seed is randomized and what that
/// does and does not guarantee.
#[derive(Debug, Clone)]
pub(crate) struct FxBuildHasher {
    seed: u64,
}

impl FxBuildHasher {
    /// A builder with an explicit seed (tests).
    #[cfg(test)]
    fn with_seed(seed: u64) -> Self {
        Self { seed }
    }

    /// A builder seeded from [`RandomState`]'s randomized
    /// keys: hashing a fixed word with a fresh `RandomState`
    /// costs one `SipHash` per map, negligible next to hashing
    /// every key in the load, and makes the seed
    /// unpredictable to anyone crafting keys offline.
    fn randomized() -> Self {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(0x7265_6c6f_7261_6678); // "relorafx"
        Self {
            seed: hasher.finish(),
        }
    }
}

impl BuildHasher for FxBuildHasher {
    type Hasher = FxHasher;

    fn build_hasher(&self) -> FxHasher {
        FxHasher::with_seed(self.seed)
    }
}

/// A `HashMap` with the `FxHash`-style hasher; see the module
/// docs for where this is and is not appropriate.
pub(crate) type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;

/// An [`FxHashMap`] pre-sized for `capacity` entries (so it
/// does not rehash while filling up to that many) with a
/// fresh randomized seed; see the module docs.
pub(crate) fn fx_hash_map_with_capacity<K, V>(capacity: usize) -> FxHashMap<K, V> {
    HashMap::with_capacity_and_hasher(capacity, FxBuildHasher::randomized())
}

#[cfg(test)]
mod tests {
    use std::hash::Hash as _;

    use super::*;
    use crate::dialect::Dialect;
    use crate::key_map::CanonicalKey;
    use crate::meta::ColumnType;
    use crate::value::Value;

    fn hash_of(key: &CanonicalKey) -> u64 {
        let mut hasher = FxHasher::default();
        key.hash(&mut hasher);
        hasher.finish()
    }

    fn int_key(value: i64) -> CanonicalKey {
        CanonicalKey::new(
            Dialect::Postgres,
            &Value::I64(value),
            ColumnType::I64,
            ColumnType::I64,
        )
    }

    #[test]
    fn equal_keys_hash_equal_and_sequential_ints_spread() {
        assert_eq!(hash_of(&int_key(42)), hash_of(&int_key(42)));
        // Sequential ids are the common relation key: they
        // must not cluster into a few buckets. 1,000 keys
        // into 1,024 low-bit buckets (hashbrown indexes by
        // low bits) should stay near the uniform expectation
        // (max load ~6-8); a degenerate hasher would pile
        // dozens into one bucket.
        let mut buckets = [0_usize; 1024];
        let mut distinct_hashes = std::collections::HashSet::new();
        for id in 1..=1000_i64 {
            let hash = hash_of(&int_key(id));
            buckets[(hash & 1023) as usize] += 1;
            distinct_hashes.insert(hash);
        }
        let max_load = buckets.iter().copied().max().unwrap_or(0);
        assert!(max_load <= 12, "max bucket load {max_load}");
        assert!(
            distinct_hashes.len() >= 990,
            "only {} distinct hashes",
            distinct_hashes.len()
        );
        // Negative and zero keys spread too, and differ from
        // their positive counterparts.
        assert_ne!(hash_of(&int_key(-1)), hash_of(&int_key(1)));
        assert_ne!(hash_of(&int_key(0)), hash_of(&int_key(1)));
    }

    #[test]
    fn seed_changes_hash_and_randomized_seeds_vary() {
        // Same seed, same hash; a different seed rehashes the
        // same key differently, so collisions crafted for one
        // seed are not collisions under another. (Checked on
        // a text key: the non-scalar shape an attacker could
        // actually store in a key column.)
        let key = CanonicalKey::new(
            Dialect::Postgres,
            &Value::Text("alpha".to_owned()),
            ColumnType::Text,
            ColumnType::Text,
        );
        let seeded = |seed: u64| FxBuildHasher::with_seed(seed).hash_one(&key);
        assert_eq!(seeded(1), seeded(1));
        assert_ne!(seeded(1), seeded(2));
        assert_ne!(seeded(0), seeded(1));
        // Randomized builders do not all share one seed.
        let seeds: std::collections::HashSet<u64> =
            (0..16).map(|_| FxBuildHasher::randomized().seed).collect();
        assert!(seeds.len() > 1, "randomized seeds must vary");
        // A map built the production way still groups by key.
        let mut map: FxHashMap<CanonicalKey, usize> = fx_hash_map_with_capacity(2);
        map.insert(int_key(7), 7);
        assert_eq!(map.get(&int_key(7)), Some(&7));
        assert_eq!(map.get(&int_key(8)), None);
    }

    #[test]
    fn text_and_byte_keys_hash_by_content() {
        let text = |value: &str| {
            CanonicalKey::new(
                Dialect::Postgres,
                &Value::Text(value.to_owned()),
                ColumnType::Text,
                ColumnType::Text,
            )
        };
        assert_eq!(hash_of(&text("alpha")), hash_of(&text("alpha")));
        assert_ne!(hash_of(&text("alpha")), hash_of(&text("beta")));
        assert_ne!(hash_of(&text("a")), hash_of(&text("aa")));
        assert_ne!(hash_of(&text("")), hash_of(&text("a")));
    }
}
