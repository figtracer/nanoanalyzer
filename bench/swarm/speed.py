#!/usr/bin/env python3
"""Times `nanoanalyzer swarm` over 40 PR heads of `pairs.tsv` against one main commit.

The base is the squash commit of the last PR in `prs.tsv`; the branches are the first 40
distinct heads of `pairs.tsv`. The first run fills a private store; the next runs are warm.
The script prints each run's wall time and the counters of the last one. Timings depend on
the machine: run it on a quiet one.

usage: speed.py --reth PATH [--bin PATH] [--branches N] [--runs N]
"""

import argparse
import json
import os
import statistics
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import benchlib  # noqa: E402
from truth import pairs  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--reth", required=True)
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    ap.add_argument("--branches", type=int, default=40)
    ap.add_argument("--runs", type=int, default=5)
    args = ap.parse_args()
    base = benchlib.read_tsv(os.path.join(HERE, "prs.tsv"))[-1][4]
    heads = []
    for row in pairs():
        for h in (row[2], row[3]):
            if h not in heads:
                heads.append(h)
    heads = heads[:args.branches]
    with benchlib.private_store() as store:
        env = dict(os.environ, NANOANALYZER_STORE=store)
        times = []
        for i in range(args.runs + 1):
            start = time.monotonic()
            p = subprocess.run([args.bin, "-C", args.reth, "--format", "json", "swarm", base,
                                *heads], capture_output=True, env=env, timeout=3600)
            times.append(time.monotonic() - start)
            if p.returncode != 0:
                sys.exit(p.stderr.decode(errors="replace"))
            out = json.loads(p.stdout)
            print(f"run {i} ({'cold' if i == 0 else 'warm'}): {times[-1]:.3f} s, "
                  f"stats {json.dumps(out['stats'], sort_keys=True)}")
    print(f"{len(heads)} branches, {len(out['items'])} items, {len(out['collisions'])} "
          f"collisions; warm median {statistics.median(times[1:]):.3f} s")


if __name__ == "__main__":
    main()
