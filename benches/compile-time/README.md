# Compile-time benchmarks

Equivalent 10-model and 50-model apps for Relora, SeaORM, and
Diesel, measuring clean build time, incremental rebuild time
(touch one model file), and binary size. These apps are detached
from the Relora workspace (own `[workspace]` table,
`publish = false`) and never enter any published crate.

SeaORM appears twice: `seaorm-{10,50}` use the dense 2.x entity
format (`#[sea_orm::model]`) with `runtime-tokio-rustls`, and
`seaorm-classic-{10,50}` are the sensitivity variant — classic
entity format (plain `DeriveEntityModel` + empty `Relation`
enum, as sea-orm-cli generated before 2.0) with `runtime-tokio`
(no rustls TLS stack, which a SQLite build does not need). Quote
SeaORM compile numbers from the classic variant, or disclose the
dense+rustls configuration when quoting the original apps.

- `generate.py` — regenerates all eight apps (`relora-10`,
  `seaorm-10`, `seaorm-classic-10`, `diesel-10`, and the `-50`
  set).
- `run.py` — fetches dependencies, then times 3 clean builds and
  3 incremental builds per app, sequentially, rotating the app
  order each round so no app always builds first or last under
  machine drift. Writes `results/raw.json` (checkpointed after
  every build; `BENCH_RESUME=1` resumes an interrupted run;
  `--apps`/`--out` run a subset, e.g. the classic sensitivity
  variant into `results/raw-seaorm-classic.json`). New raw files
  embed a `metadata` block (date, rustc, platform, per-round
  order); the original 2026-12-21 `raw.json` predates it and
  holds timings/sizes only — its machine/version/order metadata
  is in `results/compile-time.md` and `results/run.log`.
- `results/compile-time.md` — recorded raw numbers, methodology,
  and caveats from the 2026-12-21 run, including the classic
  sensitivity results.

```sh
python3 generate.py
python3 run.py
# sensitivity variant only:
python3 run.py --apps seaorm-classic-10,seaorm-classic-50 \
    --out results/raw-seaorm-classic.json
```

See `results/compile-time.md` for methodology before quoting
numbers: backend is SQLite for all three, feature sets are
minimal-equivalent, the original run used a fixed build order
(relora, seaorm, diesel every round — later apps build under
more machine drift), and absolute times are machine-specific.
