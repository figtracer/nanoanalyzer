#!/usr/bin/env python3
"""Precision of `tests` without running a suite: over the commits that `mutate.py` takes, the
share of the test functions that `tests P..C` selects, and why (the census of `--stats`).

A test counts under each cause on its chain to a change that is not exact, or under the
widening that selects its package. Runs nothing but nanoanalyzer, so it is cheap to run
locally; `mutate.py` measures real tests on CI.

usage: census.py --repo PATH --rev REV [--commits N] [--skip K] [--bin PATH]
"""

import argparse
import collections
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import benchlib  # noqa: E402
from mutate import commits, git  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--rev", default="HEAD")
    ap.add_argument("--commits", type=int, default=10)
    ap.add_argument("--skip", type=int, default=0)
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    ap.add_argument("-q", action="store_true", help="totals only")
    a = ap.parse_args()
    known = selected = 0
    why = collections.Counter()
    with benchlib.private_store() as store:
        for commit in commits(a.repo, a.rev, a.commits, a.skip):
            parent = git(a.repo, "rev-parse", f"{commit}^")
            out = benchlib.run_json(a.bin, a.repo, ["tests", f"{parent}..{commit}"], store)
            st = out["stats"]
            known += st["tests_known"]
            selected += st["tests_selected"]
            why.update(st["why"])
            if not a.q:
                top = ", ".join(f"{k} {v}" for k, v in sorted(st["why"].items(),
                                                              key=lambda kv: -kv[1])[:4])
                print(f"{commit[:10]} {st['tests_selected']}/{st['tests_known']}  {top}")
    print(f"selected {selected} of {known} test runs ({100 * benchlib.ratio(selected, known):.1f}%)")
    for k, v in why.most_common():
        print(f"  {v:7d}  {k}")


if __name__ == "__main__":
    main()
