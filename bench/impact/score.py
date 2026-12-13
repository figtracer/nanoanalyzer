#!/usr/bin/env python3
"""Runs `impact` and `tests` on the stateless commits of `commits.tsv`, each against its first
parent, and compares what they select with `baseline.json`.

Per commit it records the changed and reached items, the selected tests, the whole packages,
whether everything is selected, and the walk's counters. The safety proof is `mutate.py`;
this scorer pins the output so that a change to it is seen.

usage: score.py --stateless PATH [--bin PATH] [--check | --update]
"""

import argparse
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import benchlib  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
BASELINE = os.path.join(HERE, "baseline.json")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--stateless", required=True)
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--update", action="store_true")
    args = ap.parse_args()
    rows = {}
    seconds = 0.0
    with benchlib.private_store() as store:
        for (commit,) in benchlib.read_tsv(os.path.join(HERE, "commits.tsv")):
            if not benchlib.has_commit(args.stateless, commit):
                sys.exit(f"{commit} is not in {args.stateless}")
            span = [f"{commit}^..{commit}"]
            start = time.monotonic()
            imp = benchlib.run_json(args.bin, args.stateless, ["impact", *span], store)
            sel = benchlib.run_json(args.bin, args.stateless, ["tests", *span], store)
            seconds += time.monotonic() - start
            certain = sum(r["certain"] for r in imp["reached"])
            rows[commit[:10]] = {
                "changed": len(imp["changed"]),
                "reached_certain": certain,
                "reached_possible": len(imp["reached"]) - certain,
                "tests": sorted(f"{t['package']} {t['target']} {t['select']} {t['name']}"
                                for t in sel["tests"]),
                "whole": sorted(w["package"] for w in sel["whole"]),
                "all": sel["all"] is not None,
                "counters": {k: sel["stats"][k] for k in ("names", "tokens", "sites", "edges")},
            }
    n = len(rows)
    every = sum(r["all"] for r in rows.values())
    whole = sum(bool(r["whole"]) and not r["all"] for r in rows.values())
    picked = sum(bool(r["tests"]) and not r["whole"] and not r["all"] for r in rows.values())
    none = n - every - whole - picked
    print(f"{n} commits: {every} select every package, {whole} whole packages, "
          f"{picked} only tests by name, {none} nothing")
    print(f"items reached: {sum(r['reached_certain'] for r in rows.values())} certain, "
          f"{sum(r['reached_possible'] for r in rows.values())} possible")
    print(f"time: {seconds:.1f} s for {2 * n} runs (not checked)")
    result = {"commits": rows}
    if args.update:
        benchlib.save_baseline(BASELINE, result)
    elif args.check:
        base = benchlib.load_baseline(BASELINE)
        if base != result:
            for k in sorted(set(base["commits"]) | set(rows)) if base else rows:
                if not base or base["commits"].get(k) != rows.get(k):
                    print(f"  differs: {k}")
            sys.exit("differs from baseline.json; record an intended change with --update")
        print("matches baseline.json")


if __name__ == "__main__":
    main()
