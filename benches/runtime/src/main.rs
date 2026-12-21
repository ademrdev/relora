//! Runtime CRUD benchmark harness: Relora vs SeaORM vs
//! Diesel-async vs raw sqlx, same Postgres, same schema, same
//! seeded data, same operations. See ../README.md for methodology.
//!
//! Usage: DATABASE_URL=postgres://... relora-runtime-bench
//!        [--rounds 5] [--out results/raw.json] [--quick]
//!
//! --quick scales iteration counts down for a smoke test only;
//! never quote numbers from a --quick run (it is recorded in the
//! output JSON).

mod common;
mod diesel_impl;
mod relora_impl;
mod seaorm_impl;
mod sqlx_impl;

use std::hint::black_box;
use std::time::Instant;

use common::{Op, SEED_POSTS, SEED_USERS};
use serde_json::{Value, json};
use sqlx::postgres::{PgPool, PgPoolOptions};

const LIBS: [&str; 4] = ["relora", "sea-orm", "diesel-async", "sqlx"];

const SCHEMA: &[&str] = &[
    "DROP TABLE IF EXISTS posts",
    "DROP TABLE IF EXISTS users",
    "CREATE TABLE users (\
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
        email TEXT NOT NULL UNIQUE, \
        name TEXT NOT NULL, \
        age INTEGER NOT NULL)",
    "CREATE TABLE posts (\
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
        author_id BIGINT NOT NULL REFERENCES users(id), \
        title TEXT NOT NULL, \
        body TEXT NOT NULL)",
    "CREATE INDEX posts_author_id_idx ON posts (author_id)",
];

/// Deterministic seed: users 1..=10_000
/// (email user{g}@bench.io, age 18 + g % 50), posts for users
/// 1..=100 x 10 (body 100 chars). Identical for every library,
/// operation, and round because the tables are truncated with
/// RESTART IDENTITY and re-seeded before each measured block.
const SEED: &[&str] = &[
    "TRUNCATE posts, users RESTART IDENTITY",
    "INSERT INTO users (email, name, age) \
     SELECT 'user' || g || '@bench.io', 'User ' || g, 18 + (g % 50) \
     FROM generate_series(1, 10000) AS g",
    "INSERT INTO posts (author_id, title, body) \
     SELECT u, 'Post ' || u || '-' || p, repeat('x', 100) \
     FROM generate_series(1, 100) AS u, generate_series(1, 10) AS p",
    "ANALYZE users",
    "ANALYZE posts",
];

const TRUNCATE: &str = "TRUNCATE posts, users RESTART IDENTITY";

struct Handles {
    relora: relora::Database,
    seaorm: sea_orm::DatabaseConnection,
    diesel: diesel_impl::DieselPool,
    sqlx: PgPool,
}

impl Handles {
    async fn run(&self, lib: &str, op: Op, seq: usize) -> i64 {
        match lib {
            "relora" => relora_impl::run(&self.relora, op, seq).await,
            "sea-orm" => seaorm_impl::run(&self.seaorm, op, seq).await,
            "diesel-async" => diesel_impl::run(&self.diesel, op, seq).await,
            "sqlx" => sqlx_impl::run(&self.sqlx, op, seq).await,
            _ => unreachable!(),
        }
    }
}

async fn exec_all(admin: &PgPool, statements: &[&'static str]) {
    for statement in statements {
        sqlx::query(*statement)
            .execute(admin)
            .await
            .unwrap_or_else(|e| panic!("admin statement failed: {statement}: {e}"));
    }
}

async fn row_counts(admin: &PgPool) -> (i64, i64) {
    let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(admin)
        .await
        .expect("count users");
    let posts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM posts")
        .fetch_one(admin)
        .await
        .expect("count posts");
    (users, posts)
}

fn median(sorted: &[f64]) -> f64 {
    let n = sorted.len();
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx]
}

struct Args {
    rounds: usize,
    out: String,
    quick: bool,
}

fn parse_args() -> Args {
    let mut args = Args {
        rounds: 5,
        out: "results/raw.json".to_owned(),
        quick: false,
    };
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--rounds" => {
                args.rounds = iter
                    .next()
                    .expect("--rounds needs a value")
                    .parse()
                    .expect("--rounds must be a number");
            }
            "--out" => args.out = iter.next().expect("--out needs a value"),
            "--quick" => args.quick = true,
            other => panic!("unknown argument: {other}"),
        }
    }
    args
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args = parse_args();
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let scale = if args.quick { 20 } else { 1 };

    let admin = PgPoolOptions::new()
        .max_connections(2)
        .min_connections(1)
        .connect(&url)
        .await
        .expect("admin connect");
    let pg_version: String = sqlx::query_scalar("SHOW server_version")
        .fetch_one(&admin)
        .await
        .expect("server_version");
    let mut pg_settings = serde_json::Map::new();
    for setting in [
        "fsync",
        "synchronous_commit",
        "shared_buffers",
        "work_mem",
        "max_connections",
        "autovacuum",
    ] {
        let value: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SHOW {setting}")))
            .fetch_one(&admin)
            .await
            .expect("show setting");
        pg_settings.insert(setting.to_owned(), json!(value));
    }

    exec_all(&admin, SCHEMA).await;

    let handles = Handles {
        relora: relora_impl::connect(&url).await,
        seaorm: seaorm_impl::connect(&url).await,
        diesel: diesel_impl::connect(&url).await,
        sqlx: sqlx_impl::connect(&url).await,
    };

    // Per (lib, op) round records and pooled latencies. Loop
    // order is op -> round -> library, with the library order
    // rotated each round, so slow machine drift is spread across
    // libraries instead of systematically favouring the first.
    type Key = (&'static str, &'static str);
    let mut round_records: std::collections::HashMap<Key, Vec<Value>> =
        std::collections::HashMap::new();
    let mut pooled: std::collections::HashMap<Key, Vec<f64>> = std::collections::HashMap::new();
    // checksum[op][round] must agree across libraries.
    let mut checksums: std::collections::HashMap<(&str, usize), i64> =
        std::collections::HashMap::new();
    let mut verifications: Vec<Value> = Vec::new();

    for op in Op::ALL {
        let iterations = (op.iterations() / scale).max(3);
        let warmup = (op.warmup() / scale).max(2);
        for round in 0..args.rounds {
            for offset in 0..LIBS.len() {
                let lib = LIBS[(round + offset) % LIBS.len()];
                if op.truncate_before_each() {
                    exec_all(&admin, &[TRUNCATE]).await;
                } else {
                    exec_all(&admin, SEED).await;
                }
                // Warmup (untimed), same code path and sequence
                // numbering as the timed iterations that follow.
                for seq in 0..warmup {
                    if op.truncate_before_each() {
                        exec_all(&admin, &[TRUNCATE]).await;
                    }
                    black_box(handles.run(lib, op, seq).await);
                }
                let mut latencies_us: Vec<f64> = Vec::with_capacity(iterations);
                let mut checksum: i64 = 0;
                for i in 0..iterations {
                    if op.truncate_before_each() {
                        exec_all(&admin, &[TRUNCATE]).await;
                    }
                    let seq = warmup + i;
                    let start = Instant::now();
                    let contribution = handles.run(lib, op, seq).await;
                    latencies_us.push(start.elapsed().as_secs_f64() * 1e6);
                    checksum = checksum.wrapping_add(black_box(contribution));
                }
                // Cross-library checksum agreement.
                match checksums.get(&(op.name(), round)) {
                    None => {
                        checksums.insert((op.name(), round), checksum);
                    }
                    Some(expected) => assert_eq!(
                        *expected,
                        checksum,
                        "checksum mismatch: {} round {round} lib {lib}",
                        op.name()
                    ),
                }
                // Row-count verification after the block.
                let (users, posts) = row_counts(&admin).await;
                let (expected_users, expected_posts) = match op {
                    Op::InsertSingle => (SEED_USERS + (warmup + iterations) as i64, SEED_POSTS),
                    Op::BulkInsert1000 => (1_000, 0),
                    _ => (SEED_USERS, SEED_POSTS),
                };
                assert_eq!(
                    (users, posts),
                    (expected_users, expected_posts),
                    "row counts after {} {lib} round {round}",
                    op.name()
                );
                verifications.push(json!({
                    "op": op.name(), "lib": lib, "round": round,
                    "users": users, "posts": posts, "checksum": checksum,
                }));

                let mut sorted = latencies_us.clone();
                sorted.sort_by(f64::total_cmp);
                pooled
                    .entry((lib, op.name()))
                    .or_default()
                    .extend_from_slice(&latencies_us);
                eprintln!(
                    "{:38} {:13} round {round} median {:10.1} us",
                    op.name(),
                    lib,
                    median(&sorted)
                );
                round_records
                    .entry((lib, op.name()))
                    .or_default()
                    .push(json!({
                        "round": round,
                        "iterations": iterations,
                        "median_us": median(&sorted),
                        "mean_us": latencies_us.iter().sum::<f64>() / iterations as f64,
                        "min_us": sorted[0],
                        "max_us": sorted[sorted.len() - 1],
                        "p95_us": percentile(&sorted, 0.95),
                        "checksum": checksum,
                    }));
            }
        }
    }

    let mut results: Vec<Value> = Vec::new();
    for op in Op::ALL {
        let iterations = (op.iterations() / scale).max(3);
        let warmup = (op.warmup() / scale).max(2);
        for lib in LIBS {
            let records = round_records.remove(&(lib, op.name())).unwrap();
            let mut round_medians: Vec<f64> = records
                .iter()
                .map(|r| r["median_us"].as_f64().unwrap())
                .collect();
            round_medians.sort_by(f64::total_cmp);
            let median_us = median(&round_medians);
            let mut pool = pooled.remove(&(lib, op.name())).unwrap();
            pool.sort_by(f64::total_cmp);
            results.push(json!({
                "op": op.name(),
                "lib": lib,
                "iterations_per_round": iterations,
                "warmup_iterations": warmup,
                "rounds": records,
                "median_us": median_us,
                "round_median_min_us": round_medians[0],
                "round_median_max_us": round_medians[round_medians.len() - 1],
                "spread_pct": (round_medians[round_medians.len() - 1] - round_medians[0])
                    / median_us * 100.0,
                "pooled_p95_us": percentile(&pool, 0.95),
                "ops_per_sec": 1e6 / median_us,
            }));
        }
    }

    let cpu_model = std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|text| {
            text.lines()
                .find(|l| l.starts_with("model name"))
                .map(|l| l.split(':').nth(1).unwrap_or("").trim().to_owned())
        })
        .unwrap_or_else(|| "unknown".to_owned());
    let mem_total_kb: u64 = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| {
            text.lines()
                .find(|l| l.starts_with("MemTotal"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse().ok())
        })
        .unwrap_or(0);

    let output = json!({
        "benchmark": "relora-runtime-crud",
        "quick_smoke_run": args.quick,
        "rounds": args.rounds,
        "postgres_version": pg_version,
        "postgres_settings": pg_settings,
        "machine": {
            "cpu_model": cpu_model,
            "available_parallelism": std::thread::available_parallelism()
                .map(|n| n.get()).unwrap_or(0),
            "mem_total_kb": mem_total_kb,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        },
        "config": {
            "pool_max_connections": 5,
            "pool_min_connections": 1,
            "seed_users": SEED_USERS,
            "seed_posts": SEED_POSTS,
            "tokio_runtime": "current_thread",
            "execution": "strictly sequential, one operation at a time",
        },
        "results": results,
        "verifications": verifications,
    });

    if let Some(parent) = std::path::Path::new(&args.out).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).expect("create output dir");
        }
    }
    std::fs::write(
        &args.out,
        serde_json::to_string_pretty(&output).expect("serialize"),
    )
    .expect("write output");
    eprintln!("wrote {}", args.out);

    // Markdown table to stdout.
    println!(
        "| Operation | Library | Median (us) | Round medians min-max (us) | Spread | p95 pooled (us) | ops/sec |"
    );
    println!("|---|---|---:|---:|---:|---:|---:|");
    for op in Op::ALL {
        for result in output["results"].as_array().unwrap() {
            if result["op"] == op.name() {
                println!(
                    "| {} | {} | {:.1} | {:.1}-{:.1} | {:.1}% | {:.1} | {:.0} |",
                    op.name(),
                    result["lib"].as_str().unwrap(),
                    result["median_us"].as_f64().unwrap(),
                    result["round_median_min_us"].as_f64().unwrap(),
                    result["round_median_max_us"].as_f64().unwrap(),
                    result["spread_pct"].as_f64().unwrap(),
                    result["pooled_p95_us"].as_f64().unwrap(),
                    result["ops_per_sec"].as_f64().unwrap(),
                );
            }
        }
    }
}
