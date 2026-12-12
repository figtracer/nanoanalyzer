#!/usr/bin/env python3
"""Scores `nanoanalyzer defs` on the holdout use sites in this directory.

The holdout is kept apart from `sample-<repo>.tsv`, which ranking changes were tuned on. Each
line of `<repo>.tsv` is a use site and its definition, resolved by hand. For each, the scorer
runs `defs NAME --from FILE` and `defs NAME` with `--format json` in a new private store, and
reports hit@1 and hit@any. A hit matches when its path is the definition's path and the
definition's line is 0 to 2 lines after the hit's line, as in `../score.py`.

usage: score.py [--reth PATH] [--stateless PATH] [--bin PATH] [--check | --update] [-q]

  --check    exit 1 if a hit rate drops by more than 0.005 against baseline.json
  --update   rewrite baseline.json from this run

Python 3 standard library only.
"""

import argparse
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
import benchlib  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
BASELINE = os.path.join(HERE, "baseline.json")
REVS = {"reth": "808f8352dd817d6f7ed9b5479f178477c5f16375",
        "stateless": "b7c14668085547113a2715979fc20300d26cdb3f"}
TOLERANCE = 0.005
SLACK = 2
MODES = ("from", "plain")


def rank(hits, path, line):
    for i, h in enumerate(hits):
        if h["path"] == path and h["line"] <= line <= h["line"] + SLACK:
            return i + 1
    return None


def score_repo(binary, repo, path, quiet):
    rows = benchlib.read_tsv(os.path.join(HERE, f"{repo}.tsv"))
    rev = REVS[repo]
    ranks = {m: [] for m in MODES}
    with benchlib.private_store() as store:
        for name, src, _use_line, def_path, def_line, _why in rows:
            queries = {"from": [name, "--from", src], "plain": [name]}
            got = {}
            for mode, q in queries.items():
                hits = benchlib.run_json(binary, path, ["defs", rev, *q], store)["hits"]
                got[mode] = rank(hits, def_path, int(def_line))
                ranks[mode].append(got[mode])
            if not quiet:
                print(f"  {name:40} from {got['from']}  plain {got['plain']}")
    totals = {}
    for m in MODES:
        n = len(ranks[m])
        totals[f"defs_{m}_n"] = n
        totals[f"defs_{m}_hit1"] = round(benchlib.ratio(sum(r == 1 for r in ranks[m]), n), 4)
        totals[f"defs_{m}_hit_any"] = round(
            benchlib.ratio(sum(r is not None for r in ranks[m]), n), 4)
    return totals


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--reth")
    ap.add_argument("--stateless")
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    mode = ap.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true")
    mode.add_argument("--update", action="store_true")
    ap.add_argument("-q", action="store_true")
    args = ap.parse_args()
    repos = {k: v for k, v in (("reth", args.reth), ("stateless", args.stateless)) if v}
    if not repos:
        ap.error("give --reth, --stateless or both")
    if not os.access(args.bin, os.X_OK):
        ap.error(f"no binary at {args.bin}; build it with `cargo build --release --locked`")
    results = {}
    for repo, path in repos.items():
        if not benchlib.has_commit(path, REVS[repo]):
            sys.exit(f"{path} has no commit {REVS[repo]}")
        if not args.q:
            print(f"{repo} at {REVS[repo][:10]}")
        t = score_repo(args.bin, repo, path, args.q)
        results[repo] = t
        for m in MODES:
            print(f"{repo:9} defs {m:5} n {t[f'defs_{m}_n']:3}  hit@1 {t[f'defs_{m}_hit1']:.4f}  "
                  f"hit@any {t[f'defs_{m}_hit_any']:.4f}")
    if args.update:
        base = benchlib.load_baseline(BASELINE) or {}
        base.update(results)
        benchlib.save_baseline(BASELINE, base)
        print(f"wrote {BASELINE}")
    if args.check:
        base = benchlib.load_baseline(BASELINE) or {}
        failures = []
        for repo, now in results.items():
            if repo not in base:
                failures.append(f"{repo}: not in baseline.json; run with --update")
                continue
            for k, v in now.items():
                if k.endswith("_n") and v != base[repo][k]:
                    failures.append(f"{repo}: {k} {base[repo][k]} -> {v}")
                elif not k.endswith("_n") and v < base[repo][k] - TOLERANCE:
                    failures.append(f"{repo}: {k} dropped: {base[repo][k]:.4f} -> {v:.4f}")
        for f in failures:
            print(f"CHECK FAILED: {f}")
        if not failures:
            print(f"check passed: no hit rate dropped by more than {TOLERANCE}")
        sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
