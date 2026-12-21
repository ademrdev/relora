#!/usr/bin/env python3
"""Reproducible runtime-benchmark runner.

Starts a throwaway Postgres cluster (system PostgreSQL binaries,
default durability settings), builds the harness in release mode,
runs it sequentially, and renders results/runtime.md from
results/raw.json. The cluster is stopped again unless --keep-pg.

Usage:
    python3 run.py [--rounds 5] [--quick] [--keep-pg]
                   [--database-url postgres://...]  # use existing PG

Environment:
    BENCH_PG_DIR   cluster directory (default ~/.cache/relora-bench-pg,
                   or /var/lib/postgresql/relora-bench-pg when running
                   as root, since Postgres runs as the postgres user
                   and cannot traverse a private home directory; must
                   be on a real disk, not tmpfs, so WAL/fsync
                   behaviour is representative and space suffices)
    BENCH_PG_PORT  cluster port (default 55433)
    CARGO          cargo binary (default: cargo on PATH, else ~/.cargo/bin/cargo)
"""

import argparse
import datetime
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parents[1]


def run(cmd, **kwargs):
    print("+", " ".join(str(c) for c in cmd), flush=True)
    return subprocess.run(cmd, check=True, **kwargs)


def pg_bin(name):
    # Prefer the versioned Ubuntu layout, fall back to PATH.
    candidates = sorted(pathlib.Path("/usr/lib/postgresql").glob(f"*/bin/{name}"))
    if candidates:
        return str(candidates[-1])
    found = shutil.which(name)
    if not found:
        sys.exit(f"Postgres binary {name} not found")
    return found


def as_postgres(cmd):
    """Postgres refuses to run as root; drop to the postgres user."""
    if os.geteuid() == 0:
        return ["runuser", "-u", "postgres", "--", *cmd]
    return cmd


def start_cluster(pg_dir, port):
    data = pg_dir / "data"
    sock = pg_dir / "run"
    sock.mkdir(parents=True, exist_ok=True)
    data.mkdir(parents=True, exist_ok=True)
    if os.geteuid() == 0:
        subprocess.run(["chown", "-R", "postgres:postgres", str(pg_dir)], check=True)
        data.chmod(0o700)
    if not (data / "PG_VERSION").exists():
        run(as_postgres([
            pg_bin("initdb"), "-D", str(data), "-A", "trust",
            "-U", "bench", "--encoding=UTF8", "--locale=C.UTF-8",
        ]))
    status = subprocess.run(
        as_postgres([pg_bin("pg_ctl"), "-D", str(data), "status"]),
        capture_output=True,
    )
    if status.returncode != 0:
        run(as_postgres([
            pg_bin("pg_ctl"), "-D", str(data),
            "-l", str(pg_dir / "log.txt"),
            "-o", f"-p {port} -k {sock} -c listen_addresses=127.0.0.1",
            "-w", "start",
        ]))
        return True  # we started it
    return False


def stop_cluster(pg_dir):
    data = pg_dir / "data"
    subprocess.run(
        as_postgres([pg_bin("pg_ctl"), "-D", str(data), "-m", "fast", "-w", "stop"]),
        check=False,
    )


def locked_versions():
    lock = (HERE / "Cargo.lock").read_text()
    versions = {}
    for name, version in re.findall(
        r'\[\[package\]\]\nname = "([^"]+)"\nversion = "([^"]+)"', lock
    ):
        versions.setdefault(name, []).append(version)
    wanted = ["relora", "sea-orm", "diesel", "diesel-async", "sqlx", "tokio", "bb8"]
    return {name: versions.get(name, ["?"]) for name in wanted}


def render_markdown(raw, versions, git_rev, when):
    lines = []
    lines.append("# Runtime CRUD benchmark results (raw run)")
    lines.append("")
    lines.append(f"Run: {when}  ")
    lines.append(f"Relora commit (working tree may differ): `{git_rev}`  ")
    lines.append(
        f"Postgres: {raw['postgres_version']} "
        f"(settings: {json.dumps(raw['postgres_settings'])})  "
    )
    machine = raw["machine"]
    lines.append(
        f"Machine: {machine['cpu_model']}, "
        f"{machine['available_parallelism']} CPUs visible, "
        f"{machine['mem_total_kb'] // 1024} MiB RAM, "
        f"{machine['os']}/{machine['arch']} (shared VM; see README caveats)  "
    )
    lines.append(
        "Versions (Cargo.lock): "
        + ", ".join(f"{k} {','.join(v)}" for k, v in versions.items())
        + "  "
    )
    lines.append(
        f"Rounds: {raw['rounds']}, pool max/min "
        f"{raw['config']['pool_max_connections']}/"
        f"{raw['config']['pool_min_connections']}, "
        f"seed {raw['config']['seed_users']} users / "
        f"{raw['config']['seed_posts']} posts, "
        f"quick smoke run: {raw['quick_smoke_run']}"
    )
    lines.append("")
    lines.append(
        "| Operation | Library | Median (us) | Round medians min-max (us) "
        "| Spread | p95 pooled (us) | ops/sec |"
    )
    lines.append("|---|---|---:|---:|---:|---:|---:|")
    ops = []
    for result in raw["results"]:
        if result["op"] not in ops:
            ops.append(result["op"])
    for op in ops:
        for result in raw["results"]:
            if result["op"] != op:
                continue
            lines.append(
                f"| {op} | {result['lib']} | {result['median_us']:.1f} "
                f"| {result['round_median_min_us']:.1f}-"
                f"{result['round_median_max_us']:.1f} "
                f"| {result['spread_pct']:.1f}% "
                f"| {result['pooled_p95_us']:.1f} "
                f"| {result['ops_per_sec']:.0f} |"
            )
    lines.append("")
    lines.append(
        "Median = median of per-round medians. ops/sec = 1e6 / median us "
        "(for bulk_insert_1000 this is batches/sec; rows/sec is 1000x). "
        "Every block was checksum- and row-count-verified across "
        "libraries (see verifications in raw.json). Methodology and "
        "caveats: ../README.md."
    )
    lines.append("")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--quick", action="store_true",
                        help="smoke test only; numbers are not quotable")
    parser.add_argument("--keep-pg", action="store_true")
    parser.add_argument("--database-url", default=os.environ.get("DATABASE_URL"))
    args = parser.parse_args()

    default_pg_dir = (
        "/var/lib/postgresql/relora-bench-pg"
        if os.geteuid() == 0
        else str(pathlib.Path.home() / ".cache/relora-bench-pg")
    )
    pg_dir = pathlib.Path(os.environ.get("BENCH_PG_DIR", default_pg_dir))
    port = os.environ.get("BENCH_PG_PORT", "55433")
    started = False
    url = args.database_url
    if not url:
        started = start_cluster(pg_dir, port)
        url = f"postgres://bench@127.0.0.1:{port}/postgres"

    cargo = os.environ.get("CARGO") or shutil.which("cargo") or str(
        pathlib.Path.home() / ".cargo/bin/cargo"
    )
    env = dict(os.environ)
    env.setdefault("CARGO_BUILD_JOBS", "2")
    try:
        run([cargo, "build", "--release", "--locked"], cwd=HERE, env=env)
        binary = HERE / "target/release/relora-runtime-bench"
        cmd = [str(binary), "--rounds", str(args.rounds),
               "--out", str(HERE / "results/raw.json")]
        if args.quick:
            cmd.append("--quick")
        run(cmd, cwd=HERE, env={**env, "DATABASE_URL": url})
    finally:
        if started and not args.keep_pg:
            stop_cluster(pg_dir)

    raw = json.loads((HERE / "results/raw.json").read_text())
    git_rev = subprocess.run(
        ["git", "-C", str(REPO), "rev-parse", "--short", "HEAD"],
        capture_output=True, text=True,
    ).stdout.strip() or "unknown"
    when = datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")
    markdown = render_markdown(raw, locked_versions(), git_rev, when)
    (HERE / "results/runtime.md").write_text(markdown)
    print(markdown)


if __name__ == "__main__":
    main()
