#!/usr/bin/env python3
"""Times `tests <merge base>..<head>` on reth PR heads of `../swarm/pairs.tsv`.

The first run of each head uses an empty store (cold); the second the same store (warm).
Prints each run's wall time and the walk's counters. Timings depend on the machine: run it
on a quiet one.

usage: speed.py --reth PATH [--bin PATH] [--heads N]
"""

import argparse
import json
import os
import statistics
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import benchlib  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--reth", required=True)
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    ap.add_argument("--heads", type=int, default=10)
    args = ap.parse_args()
    rows = benchlib.read_tsv(os.path.join(HERE, "..", "swarm", "pairs.tsv"))
    heads = []
    for row in rows:
        if (row[5], row[4]) not in heads:
            heads.append((row[5], row[4]))
    times = {"cold": [], "warm": []}
    for head, base in heads[:args.heads]:
        with benchlib.private_store() as store:
            env = dict(os.environ, NANOANALYZER_STORE=store)
            for kind in ("cold", "warm"):
                start = time.monotonic()
                p = benchlib.run([args.bin, "-C", args.reth, "--format", "json", "tests",
                                  f"{base}..{head}"], env=env, deadline=3600)
                times[kind].append(time.monotonic() - start)
                if p.returncode != 0:
                    sys.exit(p.stderr.decode(errors="replace"))
                out = json.loads(p.stdout)
                print(f"{head[:10]} {kind}: {times[kind][-1]:.2f} s, {len(out['tests'])} tests, "
                      f"{len(out['whole'])} whole, all {out['all'] is not None}, "
                      f"stats {json.dumps(out['stats'], sort_keys=True)}", flush=True)
    for kind, t in times.items():
        print(f"{kind}: median {statistics.median(t):.2f} s, max {max(t):.2f} s over {len(t)}")


if __name__ == "__main__":
    main()
