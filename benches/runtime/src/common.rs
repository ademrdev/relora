//! Shared operation definitions and deterministic parameters.
//! Every library runs exactly the same operations with exactly the
//! same parameter values for a given iteration index, against the
//! same schema and the same seeded data (see `main.rs`).

/// Seeded user count (ids 1..=10_000 after each reset).
pub const SEED_USERS: i64 = 10_000;
/// Seeded posts: users 1..=100, ten posts each.
pub const SEED_POSTS: i64 = 1_000;

/// One benchmarked operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    InsertSingle,
    FindByPk,
    FilteredList,
    UpdateByPk,
    BulkInsert1000,
    EagerLoad,
    AggregateCount,
}

impl Op {
    pub const ALL: [Op; 7] = [
        Op::InsertSingle,
        Op::FindByPk,
        Op::FilteredList,
        Op::UpdateByPk,
        Op::BulkInsert1000,
        Op::EagerLoad,
        Op::AggregateCount,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Op::InsertSingle => "insert_single",
            Op::FindByPk => "find_by_pk",
            Op::FilteredList => "filtered_list_limit_100",
            Op::UpdateByPk => "update_by_pk",
            Op::BulkInsert1000 => "bulk_insert_1000",
            Op::EagerLoad => "eager_load_100_users_x_10_posts",
            Op::AggregateCount => "aggregate_count",
        }
    }

    /// Timed iterations per round (before any --quick scaling).
    pub fn iterations(self) -> usize {
        match self {
            Op::InsertSingle => 500,
            Op::FindByPk => 1_000,
            Op::FilteredList => 300,
            Op::UpdateByPk => 500,
            Op::BulkInsert1000 => 30,
            Op::EagerLoad => 200,
            Op::AggregateCount => 1_000,
        }
    }

    /// Untimed warmup iterations after each reset/seed, before the
    /// timed iterations of the same round. Warmup uses the same
    /// code path (and, for bulk insert, the same per-iteration
    /// truncate) as the timed section.
    pub fn warmup(self) -> usize {
        match self {
            Op::BulkInsert1000 => 3,
            _ => (self.iterations() / 10).max(5),
        }
    }

    /// Whether the table must be truncated (untimed) before every
    /// iteration so each bulk insert lands in an empty table.
    pub fn truncate_before_each(self) -> bool {
        matches!(self, Op::BulkInsert1000)
    }
}

/// Deterministic pseudo-random seeded user id for iteration `i`.
pub fn pk_for(i: usize) -> i64 {
    ((i as i64 * 7_919) % SEED_USERS) + 1
}

/// Deterministic age value written by insert/update at iteration `i`.
pub fn age_for(i: usize) -> i32 {
    20 + (i % 40) as i32
}

/// Email written by single-row insert at iteration `i`. Warmup and
/// timed iterations share one sequence per round (warmup first), so
/// pass a running sequence number, not the timed index alone.
pub fn insert_email(seq: usize) -> String {
    format!("ins{seq}@bench.io")
}

pub fn insert_name(seq: usize) -> String {
    format!("Inserted User {seq}")
}

/// One row of the 1,000-row bulk insert (same rows every iteration;
/// the table is truncated before each iteration).
pub fn bulk_row(j: usize) -> (String, String, i32) {
    (
        format!("bulk{j}@bench.io"),
        format!("Bulk User {j}"),
        age_for(j),
    )
}
