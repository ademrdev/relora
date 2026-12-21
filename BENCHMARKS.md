# Benchmarks

Compile-time and runtime comparisons of Relora against SeaORM and
Diesel (plus raw sqlx as a runtime floor), run on 2026-12-21.
Note the Diesel split: compile time is synchronous Diesel;
runtime is diesel-async (via tokio-postgres), so runtime numbers
say nothing about synchronous Diesel's latency.
This page interprets the raw results; the raw data, full
methodology, and caveats live with each benchmark:

- Compile time: [`benches/compile-time/results/compile-time.md`](benches/compile-time/results/compile-time.md)
  (including the SeaORM classic-format sensitivity section),
  [`raw.json`](benches/compile-time/results/raw.json),
  [`raw-seaorm-classic.json`](benches/compile-time/results/raw-seaorm-classic.json),
  [`raw-relora-anchor.json`](benches/compile-time/results/raw-relora-anchor.json),
  [`run.log`](benches/compile-time/results/run.log),
  methodology in [`benches/compile-time/README.md`](benches/compile-time/README.md)
- Runtime: [`benches/runtime/results/runtime.md`](benches/runtime/results/runtime.md),
  [`raw.json`](benches/runtime/results/raw.json),
  methodology in [`benches/runtime/README.md`](benches/runtime/README.md)

> **Read the caveats before quoting any number.** Both runs were on
> a shared, CPU-throttled VM (4 visible vCPUs, ~1.5-CPU quota,
> ~6 GiB memory limit; other work shares the machine). Absolute
> times are machine-and-moment specific and not portable — clean
> builds of the same app varied ~2x across rounds. Ratios measured
> in the same round, and the incremental and runtime medians,
> are the meaningful part — but incremental spreads in the later
> sensitivity session were wide (see below), so incremental
> ratios from that session are approximate, not precise. Small differences
> within the reported spread are noise. Re-run on a quiet,
> dedicated machine before making absolute claims.

## Summary

Where Relora does well in these runs:

- **Incremental rebuilds were the fastest of the three**:
  touching one model file rebuilt in a median 3.4 s (10 models) /
  13.2 s (50 models) in the original session, vs Diesel 2.4x /
  2.7x slower. For SeaORM the fair comparison is the classic
  entity format without rustls (see below): approximately
  4.4x slower at 10 models and approximately 2.4x slower at 50
  than a Relora anchor (medians 16.2 s / 27.3 s vs 3.7 s /
  11.2 s). The anchor was timed sequentially in a separate
  invocation immediately after the classic runs, not interleaved
  round-by-round with them, so load drift between the two blocks
  is not controlled; anchor runs also spread widely
  (1.86–3.70 s at 10 models, 6.30–14.80 s at 50), hence
  "approximately". The
  originally reported SeaORM ratios (8.5x / 4.8x) were for the
  dense `#[sea_orm::model]` format plus a rustls TLS stack a
  SQLite build does not need, and overstate the gap — classic
  SeaORM rebuilds roughly 2x faster than dense at 50 models.
- **Small binaries**: 0.56 MiB at 10 models and 0.67 MiB at
  50 models — comparable to Diesel at 10 models, smaller than
  Diesel at 50, and roughly 4x smaller than SeaORM in both
  (classic-format SeaORM: 2.28 / 2.57 MiB, so this gap is not a
  dense-format or rustls artifact). (Indicative only; see
  caveats.)
- **Runtime CRUD is comparable** to SeaORM and raw sqlx on
  single-row insert/find/update, bulk insert, and aggregate count,
  and faster than diesel-async on single-row insert and update in
  this run.

Where Relora loses in these runs:

- **Eager loading was the slowest**: loading 100 users with
  10 posts each took a median 5,730.6 µs — about 2.0x diesel-async
  (2,919.5 µs), 1.7x raw sqlx (3,462.2 µs), and 1.2x SeaORM
  (4,718.2 µs). Caveat on the sqlx figure: the hand-written sqlx
  version only counted posts per user in a `HashMap` instead of
  building the per-user `Vec<Post>` grouping the ORMs return, so
  it did strictly less in-memory work and is a floor, not an
  equivalent implementation; the diesel-async and SeaORM gaps
  are like-for-like. This is a real gap, not noise (round
  spreads 3.4–10.7%).
- **Filtered list was the slowest by median**: `age >= 40 ORDER
  BY id LIMIT 100` took a median 775.0 µs vs diesel-async
  566.9 µs, sqlx 665.5 µs, and SeaORM 692.3 µs. The gap to
  diesel-async and sqlx is outside the round-median ranges, but
  Relora's range (758.9–810.7 µs) overlaps SeaORM's
  (675.8–787.1 µs), so "slower than SeaORM" on this operation is
  within noise in this run.
- **Clean builds were slower than Diesel's**: Diesel's clean build
  took 0.55–0.76x (10 models) and 0.72–0.93x (50 models) of
  Relora's time in the same round — and Diesel built last each
  round under upward drift, so that win is not an order artifact.
  Diesel — synchronous, no tokio, far fewer dependencies — wins
  clean builds outright. Against SeaORM there is **no fair
  clean-build ratio in these runs**: the same-round ratios
  (SeaORM 1.36–1.74x of Relora) are for the dense+rustls
  configuration, and the classic variant got only one clean run
  per app in a later session (412 s / 428 s), which is not
  comparable to the original session's absolutes. Do not quote a
  Relora-vs-SeaORM clean-build ratio from this data.

Nothing here shows Relora is the fastest ORM at runtime. It shows
comparable CRUD latency, the fastest incremental rebuilds in this
comparison, and two runtime operations (eager load, filtered list)
where it is currently behind.

## Versions and machine

| | Compile-time run | Runtime run |
| --- | --- | --- |
| Date | 2026-12-21 (Asia/Jakarta) | 2026-12-21T10:19:37+00:00 |
| Relora | 0.1.0, local workspace at commit `ba87c4b` | 0.1.0, local workspace at commit `ba87c4b` |
| SeaORM | 2.0.4 | 2.0.4 |
| Diesel | 2.4.1 | 2.4.1, via diesel-async 0.10.1 |
| sqlx | 0.9.1 (transitive) | 0.9.1 |
| tokio | 1.55.0 | 1.55.0 |
| rustc / cargo | 1.100.1 | (repo toolchain pin) |
| Backend | SQLite (all three) | Postgres 16.16, default settings |
| Machine as recorded | AMD EPYC 9D25 host, Linux x86_64, shared VM, 4 visible vCPUs, 1.5-CPU quota, ~6 GiB limit | Intel(R) Xeon(R) Platinum 8321HC CPU @ 1.40GHz, 4 CPUs visible, 7998 MiB RAM, linux/x86_64, shared VM |

The two runs recorded different host CPU strings (the shared VM's
host as reported at run time); both are reproduced as recorded in
the raw results rather than reconciled. Relora was built from the
local path at `ba87c4b` (0.1.0 plus dependabot bumps), not the
exact crates.io 0.1.0 artifact.

## Compile time

### Methodology (summary)

Equivalent generated apps with 10 and 50 models (one model per
file, identical 9 fields, no relations), each `main()` building one
filtered/ordered/limited query per model so all generated code is
reachable. SQLite backend for all three (the only backend all
three can build on this machine — no libpq for Diesel+Postgres),
minimal-equivalent feature sets, exact-pinned versions. Diesel is
synchronous (no tokio); Relora and SeaORM pull tokio — that is
inherent to the libraries and was not normalized away. Dependency
counts in each app's `Cargo.lock`: Relora 136, SeaORM 246,
Diesel 77.

**SeaORM configuration (important).** The original `seaorm-10` /
`seaorm-50` apps use SeaORM 2.x's dense entity format
(`#[sea_orm::model]`) and the `runtime-tokio-rustls` feature — a
rustls TLS stack a SQLite build does not need. That was not
disclosed in the first version of this report and it inflates
SeaORM's numbers. A sensitivity variant was therefore run later
the same day: `seaorm-classic-10` / `seaorm-classic-50`, classic
entity format (plain `DeriveEntityModel` + empty `Relation`
enum, as sea-orm-cli generated before 2.0) with `runtime-tokio`
(227 packages, no rustls/ring), incremental x3 plus one clean
build per app, with a Relora incremental anchor (x3) for ratio
purposes, timed sequentially in a separate invocation
immediately after the classic runs — not interleaved
round-by-round with them, so load drift between the classic
block and the anchor block is not controlled. Headline SeaORM compile ratios below
use the classic variant; dense numbers are kept, labelled, for
the record.

Clean build = `rm -rf target` then
`cargo build --release --locked --offline`, dependencies
pre-fetched but not pre-compiled, no sccache, default release
profile. Original session: 3 rounds, fixed app order every round
(relora, seaorm, diesel — see the fixed-order caveat).
Sensitivity session: order rotated each round. Incremental =
touch one model file (mtime only) and rebuild, x3; only the app
crate recompiles, so this is also the app-only compile cost.
Medians reported, except classic clean builds (single runs).
Full details:
[`benches/compile-time/results/compile-time.md`](benches/compile-time/results/compile-time.md).

### Results (median of 3, except †)

Absolute seconds are **not portable** (see caveats); they are
shown for completeness, with ratios as the quotable part.

| App | Clean build (s) | Incremental, touch 1 model file (s) | Binary | Binary stripped |
| --- | ---: | ---: | ---: | ---: |
| relora-10 | 271.1 | 3.4 | 0.56 MiB (584,920 B) | 0.41 MiB (434,456 B) |
| seaorm-10 (dense + rustls) | 465.1 | 28.5 | 2.35 MiB (2,467,280 B) | 1.72 MiB (1,807,072 B) |
| seaorm-classic-10 † | 412.1 † | 16.2 | 2.28 MiB (2,395,792 B) | 1.69 MiB (1,769,104 B) |
| diesel-10 | 193.5 | 7.9 | 0.55 MiB (577,008 B) | 0.39 MiB (411,624 B) |
| relora-50 | 320.6 | 13.2 | 0.67 MiB (706,824 B) | 0.51 MiB (533,752 B) |
| seaorm-50 (dense + rustls) | 498.9 | 63.6 | 2.64 MiB (2,770,152 B) | 1.97 MiB (2,064,720 B) |
| seaorm-classic-50 † | 428.3 † | 27.3 | 2.57 MiB (2,699,936 B) | 1.93 MiB (2,026,768 B) |
| diesel-50 | 229.2 | 35.2 | 0.90 MiB (940,632 B) | 0.61 MiB (635,432 B) |

† Classic rows are the later sensitivity session: incremental is
a median of 3, clean is a **single run** (†) under different
load — not comparable to the original session's clean absolutes,
shown only so the raw value is on record. Same-session Relora
incremental anchor medians were 3.7 s (10 models; runs
1.86–3.70 s) and 11.2 s (50; runs 6.30–14.80 s), close to the
original 3.4 s / 13.2 s medians but with wide spreads, and the
anchor block ran sequentially after the classic block rather
than interleaved with it.

### Ratios (the meaningful comparison)

Clean-build wall time drifted upward across rounds on this shared
machine, so clean builds are compared **within the same round**,
relative to Relora = 1.00. The SeaORM column is the dense+rustls
configuration only — there is no same-round classic clean ratio
(single later-session runs, see † above), so the Diesel column
is the quotable clean comparison and the SeaORM column is
configuration-specific record, not a headline:

| Models | Round | Relora | SeaORM (dense + rustls) | Diesel |
| ---: | ---: | ---: | ---: | ---: |
| 10 | 1 | 1.00 | 1.50 | 0.60 |
| 10 | 2 | 1.00 | 1.72 | 0.76 |
| 10 | 3 | 1.00 | 1.36 | 0.55 |
| 50 | 1 | 1.00 | 1.56 | 0.93 |
| 50 | 2 | 1.00 | 1.74 | 0.76 |
| 50 | 3 | 1.00 | 1.56 | 0.72 |

Incremental medians were more stable than clean-build times in
the original session, but the sensitivity session's spreads were
wide for both sides (classic: 12.2–16.8 s at 10 models,
19.7–33.7 s at 50; Relora anchor: 1.86–3.70 s and
6.30–14.80 s), and the anchor was timed sequentially after the
classic block, not interleaved round-by-round with it, so the
classic ratios below are approximate. Median incremental time
relative to Relora, with the fair (classic, no-rustls) SeaORM
configuration as the headline — classic ratios use the Relora
anchor medians (3.7 s / 11.2 s); Diesel and dense ratios use the
original session's Relora medians (3.4 s / 13.2 s):

| Models | Relora | SeaORM classic (fair) | SeaORM dense + rustls (record) | Diesel |
| ---: | ---: | ---: | ---: | ---: |
| 10 | 1.0x | **~4.4x** (16.2 s) | 8.5x (28.5 s) | 2.4x (7.9 s) |
| 50 | 1.0x | **~2.4x** (27.3 s) | 4.8x (63.6 s) | 2.7x (35.2 s) |

So classic SeaORM rebuilds roughly 2x faster than the dense
configuration at 50 models (27.3 s vs 63.6 s median,
cross-session with anchor medians close across sessions), and
at 50 models its median is below Diesel's original-session
median (35.2 s), while at 10 models it remains above Diesel's
(7.9 s). Relora is still fastest incrementally in both, but by
approximately 2.4–4.4x over SeaORM, not 4.8–8.5x.

Dependency compilation dominates clean builds: clean median minus
incremental median (a rough deps-only estimate, link counted in
both) is ~268 s / ~307 s for Relora (10/50 models), ~437 s /
~435 s for SeaORM in the dense+rustls configuration, and
~186 s / ~194 s for Diesel on this machine. That is mostly a
dependency-tree-size story (136 vs 246 dense / 227 classic vs 77
packages), which is also why Diesel's clean build wins while its
incremental rebuild does not.

Raw per-round timings are in
[`benches/compile-time/results/compile-time.md`](benches/compile-time/results/compile-time.md),
[`raw.json`](benches/compile-time/results/raw.json),
[`raw-seaorm-classic.json`](benches/compile-time/results/raw-seaorm-classic.json),
and [`raw-relora-anchor.json`](benches/compile-time/results/raw-relora-anchor.json).
Every binary was executed once after building and exited 0
(classic apps printed the same SQL-length totals as dense:
2710 / 13550).

## Runtime (Postgres CRUD)

### Methodology (summary)

Relora vs SeaORM vs diesel-async vs raw sqlx on the same Postgres
16.16 (default durability: `fsync=on`, `synchronous_commit=on`,
default `shared_buffers`), same schema (`users`, `posts` with an
index on `author_id`), same deterministic seed (10,000 users,
1,000 posts) re-applied with `ANALYZE` before every measured
block. All four libraries compiled into one release binary
(opt-level 3, no LTO), measured strictly sequentially
(single-threaded Tokio, concurrency 1, localhost TCP, pool
max 5 / min 1 for every library, pool checkout inside the timed
region, each library's default prepared-statement behaviour).
5 rounds per operation, library order rotated each round; reported
latency is the median of per-round medians. Every iteration
asserted result shape, and checksums/row counts were verified
across libraries. One non-default beyond pool size: SeaORM was
connected with `sqlx_logging(false)`, disabling its default sqlx
statement logging (on at `Info` level by default); Relora, raw
sqlx, and diesel-async kept their logging defaults and the
harness installs no logger, so nothing was emitted — disclosed
because it deviates from "defaults as shipped", magnitude not
measured separately. Full details:
[`benches/runtime/README.md`](benches/runtime/README.md).

Operations: `insert_single` (one user, `RETURNING` full row),
`find_by_pk` (full row by id), `filtered_list_limit_100`
(`age >= 40 ORDER BY id LIMIT 100`), `update_by_pk`
(`SET age = ? WHERE id = ? RETURNING`), `bulk_insert_1000` (one
multi-row insert of 1,000 users with `RETURNING`, table truncated
untimed before each iteration), `eager_load_100_users_x_10_posts`
(first 100 users with their 10 posts each, batched 2-query eager
loading in every library — never N+1; caveat: the hand-written
sqlx version only counts posts per user in a `HashMap` instead of
building the per-user `Vec<Post>` grouping the ORMs return, so
its eager number does strictly less in-memory work and is a
floor, not an equivalent implementation), and `aggregate_count`
(`COUNT(*)` over users).

### Results (median latency, µs; lower is better)

| Operation | Relora | SeaORM | diesel-async | raw sqlx | Relora vs fastest |
| --- | ---: | ---: | ---: | ---: | ---: |
| insert_single | 294.8 | 308.7 | 566.7 | 272.2 | 1.08x |
| find_by_pk | 193.5 | 215.1 | 213.7 | 170.0 | 1.14x |
| filtered_list_limit_100 | 775.0 | 692.3 | 566.9 | 665.5 | 1.37x |
| update_by_pk | 334.6 | 339.6 | 628.1 | 304.4 | 1.10x |
| bulk_insert_1000 | 20,042.2 | 19,331.5 | 20,082.0 | 17,583.8 | 1.14x |
| eager_load_100_users_x_10_posts | 5,730.6 | 4,718.2 | 2,919.5 | 3,462.2 | 1.96x |
| aggregate_count | 1,596.7 | 1,627.9 | 1,605.3 | 1,619.2 | 1.00x |

Per-round medians, spread, pooled p95, and ops/sec for every cell
are in [`benches/runtime/results/runtime.md`](benches/runtime/results/runtime.md);
per-iteration data and verifications are in
[`raw.json`](benches/runtime/results/raw.json).

### Reading these numbers

- **Comparable CRUD**: single-row insert, find, and update sit
  within ~8–14% of raw sqlx and close to SeaORM; bulk insert
  within ~14% of sqlx and ~4% of SeaORM; aggregate count is
  effectively tied across all four (server-bound). Round spreads
  of 4.2–28.7% on the single-row operations (insert/find/update,
  across all four libraries) mean the small gaps
  between Relora, SeaORM, and sqlx there should be read as
  "same ballpark", not as a ranking.
- **Faster than diesel-async on single-row writes** in this run
  (insert 294.8 vs 566.7 µs, update 334.6 vs 628.1 µs). Note
  diesel-async talks to Postgres via tokio-postgres while the
  other three use sqlx; driver differences are part of what is
  measured, and this says nothing about synchronous Diesel.
- **Slowest on filtered list by median** (775.0 µs, 1.37x
  diesel-async; round-median ranges do not overlap diesel-async
  or sqlx, but do overlap SeaORM's, so the SeaORM gap there is
  within noise) and
  **slowest on eager load by a wide margin** (5,730.6 µs, 1.96x
  diesel-async, 1.66x raw sqlx, 1.21x SeaORM — with the sqlx
  grouping caveat above: sqlx counted posts per user rather than
  building the grouped vectors, so part of that particular gap
  is work sqlx did not do; the diesel-async and SeaORM gaps are
  like-for-like). Both used the same
  batched, non-N+1 strategy as the others (2 queries for eager
  load), so the gap is in per-row/per-relation processing
  overhead, and it is the clearest optimization target these
  benchmarks found. Until it is fixed and re-measured, do not
  choose Relora for eager-load-heavy workloads on performance
  grounds.

## Caveats

- **Shared, throttled VM.** Absolute numbers are
  machine-and-moment specific. Clean-build times for the same app
  varied ~2x across rounds and drifted upward (the compile runner
  was also killed once by a service restart after round 1 and
  resumed; round order and raw values are unaffected). Prefer
  same-round ratios and medians; treat differences within the
  reported spread as noise.
- **Fixed build order in the original compile run.** Every clean
  round built in the same order (relora, seaorm, diesel; 10-model
  apps then 50-model apps), and incremental runs likewise went
  app by app in that order. With times drifting upward, apps
  later in the order systematically built under worse conditions
  — that biases against SeaORM and Diesel relative to Relora in
  the original numbers, by an unmeasured amount. `run.py` now
  rotates the order each round; the SeaORM classic sensitivity
  run used the rotating runner within its own apps, but the
  Relora anchor was a separate sequential invocation after the
  classic block, not interleaved round-by-round with it, so the
  ~4.4x / ~2.4x classic ratios carry uncontrolled load drift
  between blocks plus wide anchor spreads (1.86–3.70 s /
  6.30–14.80 s).
- **Compile benchmark scope**: SQLite backend for all three (a
  Postgres comparison could differ, especially Diesel+libpq and
  Relora's default Postgres feature set); minimal-equivalent
  feature sets, not each project's defaults; no relations,
  migrations, or live queries — model-definition + query-building
  codegen only. SeaORM entity format matters a lot: dense
  `#[sea_orm::model]` apps rebuild ~2x slower than classic-format
  apps at 50 models in these runs, and the original apps also
  carried an unneeded rustls stack — quote the classic numbers
  (or disclose the configuration). Binary size reflects what `main()` reaches
  (query building); unused driver/pool code may be dead-stripped
  differently per ORM, so sizes are indicative, not full-app
  sizes.
- **Runtime benchmark scope**: one schema, one data size,
  concurrency 1, client and server on the same machine over
  loopback. Nothing here measures concurrent throughput, pool
  behaviour under load, or large-result streaming. Insert/update
  latencies include WAL fsync under default durability. Library
  defaults beyond pool size (statement-cache size,
  ping-on-checkout, driver) were left as shipped and disclosed,
  not tuned — with one exception: SeaORM's
  `sqlx_logging(false)` (see runtime methodology).
- Relora was measured from the local workspace at `ba87c4b`
  (0.1.0 plus dependabot bumps), not the exact crates.io 0.1.0
  artifact. Competitor versions are the latest on crates.io at
  run time, exact-pinned in each benchmark's manifests/lockfiles.

## Reproducing

Both benchmarks are detached from the Relora workspace (own
`[workspace]` table, `publish = false`) and never enter any
published crate.

Compile time (regenerates the eight apps — including the SeaORM
classic-format sensitivity variant — then times 3 clean builds
and 3 incremental builds per app, sequentially, rotating the app
order each round; expect a long run — clean builds compile full
dependency trees):

```sh
cd benches/compile-time
python3 generate.py
python3 run.py
# SeaORM classic sensitivity variant only:
python3 run.py --apps seaorm-classic-10,seaorm-classic-50 \
    --out results/raw-seaorm-classic.json
```

Runtime (starts a throwaway Postgres cluster, builds with
`cargo build --release --locked`, runs 5 rounds; `--quick` is a
smoke test whose numbers are not quotable):

```sh
cd benches/runtime
python3 run.py
```

> **Warning:** the runtime harness is destructive against an
> existing database. The default throwaway cluster is safe, but
> with `--database-url` (or `DATABASE_URL` set) it runs
> `DROP TABLE IF EXISTS posts` / `DROP TABLE IF EXISTS users`,
> recreates those tables, and repeatedly `TRUNCATE`s them. Only
> point it at a disposable database.

Each writes `results/raw.json` (plus a rendered markdown summary).
Metadata note: the runtime `raw.json` embeds machine/Postgres/
config metadata; the original compile-time `raw.json` does not —
it holds timings and binary sizes only, with machine, version,
and build-order metadata recorded in
`benches/compile-time/results/compile-time.md` and `run.log`
instead. `run.py` now embeds a `metadata` block (date, rustc,
platform, per-round order) in new compile-time raw files,
including `raw-seaorm-classic.json`.
Numbers will differ on your machine; compare ratios, and re-run
on a quiet machine for anything you intend to quote.
