#!/usr/bin/env python3
"""Compile-time benchmark runner: Relora vs SeaORM vs Diesel.

Methodology (see results/compile-time.md for the recorded run):
  * `cargo fetch` first: dependencies are downloaded but NOT compiled.
  * Clean build: `rm -rf target`, then `cargo build --release
    --locked --offline`, wall-clock timed. 3 rounds, round-robin
    across apps; median reported. The app order is ROTATED each
    round (round r starts at offset r-1) so no app always builds
    first/last under machine drift. (The original 2026-12-21 run
    used a fixed relora/seaorm/diesel order every round; see the
    caveat in results/compile-time.md.)
  * Incremental: after the last clean build, touch
    src/models/model_01.rs (mtime only) and rebuild; x3 rounds,
    order rotated the same way, median. This recompiles only the
    app crate (+ link), so it doubles as the app-only compile cost.
  * Binary size: target/release/<bin> bytes, plus stripped copy.
  * Each binary is run once to prove it works.

Writes results/raw.json by default, including a "metadata" block
(date, rustc version, platform, per-round app order). The original
2026-12-21 raw.json predates that block and holds timings/sizes
only; its machine/version/order metadata is in
results/compile-time.md and run.log. Use --apps/--out for a subset
run (e.g. the SeaORM classic-format sensitivity variant):

    python3 run.py --apps seaorm-classic-10,seaorm-classic-50 \
        --out results/raw-seaorm-classic.json

Sequential by design (parallel builds would contend for CPU/RAM
and distort timings).
"""

import argparse
import datetime
import json
import os
import platform
import shutil
import statistics
import subprocess
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent
APPS = [
    "relora-10",
    "seaorm-10",
    "seaorm-classic-10",
    "diesel-10",
    "relora-50",
    "seaorm-50",
    "seaorm-classic-50",
    "diesel-50",
]
ROUNDS = 3
ENV = {**os.environ, "PATH": f"{Path.home()}/.cargo/bin:{os.environ['PATH']}"}
ENV.pop("RUSTC_WRAPPER", None)


def run(cmd: list[str], cwd: Path) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, cwd=cwd, env=ENV, capture_output=True, text=True)


def timed_build(app: Path) -> float:
    start = time.perf_counter()
    proc = run(["cargo", "build", "--release", "--locked", "--offline"], app)
    elapsed = time.perf_counter() - start
    if proc.returncode != 0:
        raise RuntimeError(f"build failed in {app.name}:\n{proc.stderr[-4000:]}")
    return elapsed


def rotated(apps: list[str], rnd: int) -> list[str]:
    """App order for a 1-based round: rotate left by rnd-1."""
    if not apps:
        return apps
    offset = (rnd - 1) % len(apps)
    return apps[offset:] + apps[:offset]


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--apps",
        default=",".join(APPS),
        help="comma-separated app dirs to time (default: all)",
    )
    parser.add_argument(
        "--out",
        default="results/raw.json",
        help="output JSON path, relative to benches/compile-time/",
    )
    parser.add_argument("--rounds", type=int, default=ROUNDS)
    parser.add_argument(
        "--clean-rounds",
        type=int,
        default=None,
        help="clean rounds (default: --rounds); e.g. 1 for a "
        "sensitivity run where incremental medians matter most",
    )
    parser.add_argument(
        "--incremental-rounds", type=int, default=None,
        help="incremental rounds (default: --rounds)",
    )
    args = parser.parse_args()
    apps = [a.strip() for a in args.apps.split(",") if a.strip()]
    clean_rounds = args.rounds if args.clean_rounds is None else args.clean_rounds
    incremental_rounds = (
        args.rounds if args.incremental_rounds is None else args.incremental_rounds
    )
    out_path = ROOT / args.out
    out_path.parent.mkdir(parents=True, exist_ok=True)

    def checkpoint(results: dict) -> None:
        out_path.write_text(json.dumps(results, indent=2) + "\n")

    # BENCH_RESUME=1 reuses the output file and skips finished rounds
    # (survives the runner being killed mid-run).
    if os.environ.get("BENCH_RESUME") == "1" and out_path.exists():
        results = json.loads(out_path.read_text())
        # Reflect the rounds actually being completed in this
        # invocation (a resumed run may finish with fewer clean
        # rounds than originally started).
        metadata = results.setdefault("metadata", {})
        metadata["clean_rounds"] = clean_rounds
        metadata["incremental_rounds"] = incremental_rounds
        metadata["clean_order_by_round"] = [
            rotated(apps, rnd) for rnd in range(1, clean_rounds + 1)
        ]
        metadata["incremental_order_by_round"] = [
            rotated(apps, rnd) for rnd in range(1, incremental_rounds + 1)
        ]
        metadata.pop("rounds", None)  # superseded by clean/incremental_rounds
        metadata["resumed"] = True
        print(f"resuming from {out_path}", flush=True)
    else:
        rustc = run(["rustc", "--version"], ROOT).stdout.strip()
        results = {
            "metadata": {
                "date": datetime.datetime.now(
                    datetime.timezone.utc
                ).isoformat(timespec="seconds"),
                "rustc": rustc,
                "platform": platform.platform(),
                "machine": platform.machine(),
                "cpu_count": os.cpu_count(),
                "apps": apps,
                "clean_rounds": clean_rounds,
                "incremental_rounds": incremental_rounds,
                "clean_order_by_round": [
                    rotated(apps, rnd)
                    for rnd in range(1, clean_rounds + 1)
                ],
                "incremental_order_by_round": [
                    rotated(apps, rnd)
                    for rnd in range(1, incremental_rounds + 1)
                ],
                "build_command": "cargo build --release --locked --offline",
            },
            "apps": {},
        }

    for name in apps:
        app = ROOT / name
        print(f"fetch {name}", flush=True)
        proc = run(["cargo", "fetch", "--locked"], app)
        if proc.returncode != 0:  # no lock yet: resolve, then fetch
            proc = run(["cargo", "fetch"], app)
        if proc.returncode != 0:
            raise RuntimeError(f"fetch failed in {name}:\n{proc.stderr[-2000:]}")
        results["apps"].setdefault(name, {"clean_s": [], "incremental_s": []})

    for rnd in range(1, clean_rounds + 1):
        for name in rotated(apps, rnd):
            if len(results["apps"][name]["clean_s"]) >= rnd:
                continue
            app = ROOT / name
            shutil.rmtree(app / "target", ignore_errors=True)
            t = timed_build(app)
            results["apps"][name]["clean_s"].append(round(t, 3))
            checkpoint(results)
            print(f"clean round {rnd} {name}: {t:.2f}s", flush=True)

    # Incremental rounds are round-robin too (rotated order), not
    # all-x3 for one app then the next, for the same drift reason.
    for rnd in range(1, incremental_rounds + 1):
        for name in rotated(apps, rnd):
            if len(results["apps"][name]["incremental_s"]) >= rnd:
                continue
            app = ROOT / name
            # Incremental needs a fully built target; rebuild once
            # (untimed) if resuming into an app whose target was
            # cleaned/partially rebuilt by an interrupted run.
            # Check the binary, not just target/release: a killed
            # clean build leaves target/release/build behind.
            binary = (
                app
                / "target"
                / "release"
                / f"{name.rsplit('-', 1)[0]}-bench-{name.rsplit('-', 1)[1]}"
            )
            if not binary.exists():
                print(f"rebuilding {name} untimed before incremental", flush=True)
                timed_build(app)
            (app / "src" / "models" / "model_01.rs").touch()
            t = timed_build(app)
            results["apps"][name]["incremental_s"].append(round(t, 3))
            checkpoint(results)
            print(f"incremental round {rnd} {name}: {t:.2f}s", flush=True)

    for name in apps:
        app = ROOT / name
        binary = (
            app
            / "target"
            / "release"
            / f"{name.rsplit('-', 1)[0]}-bench-{name.rsplit('-', 1)[1]}"
        )
        stripped = binary.with_suffix(".stripped")
        shutil.copy(binary, stripped)
        run(["strip", str(stripped)], app)
        out = run([str(binary)], app)
        entry = results["apps"][name]
        # A subset run may measure incremental only (--clean-rounds 0,
        # e.g. a same-session anchor for another app's numbers).
        entry["clean_median_s"] = (
            round(statistics.median(entry["clean_s"]), 3)
            if entry["clean_s"]
            else None
        )
        entry["incremental_median_s"] = (
            round(statistics.median(entry["incremental_s"]), 3)
            if entry["incremental_s"]
            else None
        )
        entry["binary_bytes"] = binary.stat().st_size
        entry["binary_stripped_bytes"] = stripped.stat().st_size
        entry["run_stdout"] = out.stdout.strip()
        entry["run_exit"] = out.returncode
        stripped.unlink()
        print(f"{name}: {entry}", flush=True)

    checkpoint(results)
    print(f"wrote {out_path}")


if __name__ == "__main__":
    main()
