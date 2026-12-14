#!/usr/bin/env python3
"""Cold `index HEAD` of each repository with two binaries, in turns, each into a fresh store:
median wall and CPU time (the process and its parse processes), peak RSS, store size, and
whether the root digests agree. Prints a markdown table.

usage: cold.py --before BIN --after BIN --runs N REPO...

Linux only (GNU time for the peak RSS). Python 3 standard library only.
"""

import argparse
import os
import resource
import shutil
import statistics
import subprocess
import sys
import tempfile
import time


def du(path):
    return sum(
        os.path.getsize(os.path.join(d, f)) for d, _, fs in os.walk(path) for f in fs
    )


def run(binary, repo):
    store = tempfile.mkdtemp(prefix="nanoanalyzer-cold-")
    try:
        before = resource.getrusage(resource.RUSAGE_CHILDREN)
        start = time.monotonic()
        p = subprocess.run(
            ["timeout", "-s", "KILL", "600", "/usr/bin/time", "-f", "%M", binary, "-C", repo, "index", "HEAD"],
            env={**os.environ, "NANOANALYZER_STORE": store, "GIT_NO_LAZY_FETCH": "1"},
            capture_output=True,
            text=True,
        )
        wall = time.monotonic() - start
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        if p.returncode != 0:
            sys.exit(f"{binary} {repo}: {p.stderr}")
        cpu = (after.ru_utime - before.ru_utime) + (after.ru_stime - before.ru_stime)
        rss = int(p.stderr.strip().splitlines()[-1])
        return p.stdout.strip(), wall, cpu, rss, du(store)
    finally:
        shutil.rmtree(store)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--before", required=True)
    ap.add_argument("--after", required=True)
    ap.add_argument("--runs", type=int, default=7)
    ap.add_argument("repos", nargs="+")
    args = ap.parse_args()
    print("| Repository | Wall s, before / after | CPU s, before / after | Peak RSS MB | Store MB | Digests equal |")
    print("| --- | --- | --- | --- | --- | --- |")
    for repo in args.repos:
        rows = {"before": [], "after": []}
        for _ in range(args.runs):
            for side in ("before", "after"):
                rows[side].append(run(getattr(args, side), repo))
        med = {s: [statistics.median(r[i] for r in rows[s]) for i in (1, 2, 3, 4)] for s in rows}
        digests = {r[0] for s in rows for r in rows[s]}
        b, a = med["before"], med["after"]
        print(
            f"| {os.path.basename(repo.rstrip('/'))} | {b[0]:.2f} / {a[0]:.2f} ({100 * (a[0] / b[0] - 1):+.1f}%) "
            f"| {b[1]:.2f} / {a[1]:.2f} ({100 * (a[1] / b[1] - 1):+.1f}%) "
            f"| {b[2] / 1024:.0f} / {a[2] / 1024:.0f} | {b[3] / 1e6:.1f} / {a[3] / 1e6:.1f} | {len(digests) == 1} |",
            flush=True,
        )


if __name__ == "__main__":
    main()
