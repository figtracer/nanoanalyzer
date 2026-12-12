#!/usr/bin/env python3
"""Scores `nanoanalyzer defs` and `refs` against frozen rust-analyzer answers in `truth/`.

For each repository, the scorer derives the pinned revision in a new private store, then runs
for each identifier `defs NAME`, `defs NAME --from FILE`, `defs Type::NAME` (methods only) and
`refs NAME`, all with `--format json`. It prints each identifier's ranks and refs scores, then
the totals and the cost counters of the derivation.

usage: score.py [--reth PATH] [--stateless PATH] [--bin PATH] [--check | --update] [-q]

  --check    exit 1 if a hit rate or the refs precision or recall drops by more than 0.005
             against baseline.json, or if the derivation counters change
  --update   rewrite baseline.json from this run
  -q         print the totals only

Truth format (truth/<repo>.json): `defs` are rust-analyzer's definition sites. `refs_lines`
maps each file to lines; `refs_count` is the number of rust-analyzer references. If the two
sizes are equal, `refs_lines` is rust-analyzer's exact answer. Otherwise it is a superset of
it: nanoanalyzer's answer when the truth was frozen, which then contained every rust-analyzer
reference. Refs scores for those identifiers are lower bounds. They are exact while the
answer still contains the whole superset.

Python 3 standard library only.
"""

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import benchlib  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
BASELINE = os.path.join(HERE, "baseline.json")
TOLERANCE = 0.005
# A definition matches when the file is the same and rust-analyzer's line (the name token) is
# 0 to 2 lines after nanoanalyzer's line (the first token after attributes).
SLACK = 2
COUNTERS = ("blobs_parsed", "blobs_reused", "nodes_built", "nodes_reused")
DEFS_MODES = ("plain", "from", "qualified")


def rank(hits, truth, indexed):
    """1-based rank of the first hit at a true definition, or None. Hits outside the files
    rust-analyzer indexed are dropped first, because rust-analyzer cannot confirm them."""
    hits = [h for h in hits if indexed is None or h["path"] in indexed]
    for i, h in enumerate(hits):
        if any(h["path"] == p and h["line"] <= line <= h["line"] + SLACK for p, line in truth):
            return i + 1, len(hits)
    return None, len(hits)


def refs_score(files, ident, indexed):
    """`(reported, tp, exact)`. `tp` is exact when the truth is exact or when the answer
    contains the whole frozen superset; otherwise it is a lower bound."""
    got = {(f["path"], l["line"]) for f in files for l in f["lines"]
           if indexed is None or f["path"] in indexed}
    within = {(p, line) for p, lines in ident["refs_lines"].items() for line in lines}
    n = ident["refs_count"]
    if len(within) == n:
        return len(got), len(got & within), True
    missing = len(within - got)
    return len(got), max(0, n - missing), missing == 0


def score_repo(binary, path, truth, quiet):
    indexed = set(truth["indexed_files"]) if truth["indexed_files"] is not None else None
    rev = truth["rev"]
    rows = []
    with benchlib.private_store() as store:
        index = benchlib.run_json(binary, path, ["index", rev], store)
        for ident in truth["identifiers"]:
            name = ident["name"]
            row = dict(name=name, category=ident["category"])
            queries = {"plain": [name], "from": [name, "--from", ident["from_file"]]}
            if ident["qualified"]:
                queries["qualified"] = [ident["qualified"]]
            for mode, q in queries.items():
                d = benchlib.run_json(binary, path, ["defs", rev, *q], store)
                row[mode], row[f"{mode}_results"] = rank(d["hits"], ident["defs"], indexed)
            refs = benchlib.run_json(binary, path, ["refs", rev, name], store)
            row["refs_reported"], row["refs_tp"], row["refs_exact"] = refs_score(
                refs["files"], ident, indexed)
            row["refs_truth"] = ident["refs_count"]
            rows.append(row)
            if not quiet:
                ranks = "  ".join(f"{m} {row[m]}/{row[m + '_results']}" for m in DEFS_MODES
                                  if m in row)
                bound = "" if row["refs_exact"] else " (lower bound)"
                p = benchlib.ratio(row["refs_tp"], row["refs_reported"])
                r = benchlib.ratio(row["refs_tp"], row["refs_truth"])
                print(f"  {name:40} {row['category']:12} defs {ranks}  |  refs P {p:.2f} "
                      f"R {r:.2f}{bound}")
    return rows, {k: index["stats"][k] for k in COUNTERS}


def totals(rows):
    t = {}
    for m in DEFS_MODES:
        asked = [r for r in rows if m in r]
        t[f"defs_{m}_n"] = len(asked)
        t[f"defs_{m}_hit1"] = round(benchlib.ratio(sum(r[m] == 1 for r in asked), len(asked)), 4)
        t[f"defs_{m}_hit_any"] = round(
            benchlib.ratio(sum(r[m] is not None for r in asked), len(asked)), 4)
    tp = sum(r["refs_tp"] for r in rows)
    t["refs_precision_micro"] = round(benchlib.ratio(tp, sum(r["refs_reported"] for r in rows)), 4)
    t["refs_recall_micro"] = round(benchlib.ratio(tp, sum(r["refs_truth"] for r in rows)), 4)
    t["refs_precision_macro"] = round(benchlib.ratio(
        sum(benchlib.ratio(r["refs_tp"], r["refs_reported"]) for r in rows), len(rows)), 4)
    t["refs_recall_macro"] = round(benchlib.ratio(
        sum(benchlib.ratio(r["refs_tp"], r["refs_truth"]) for r in rows), len(rows)), 4)
    t["refs_lower_bounds"] = sum(not r["refs_exact"] for r in rows)
    return t


def print_totals(label, t):
    print(f"{label}:")
    for m in DEFS_MODES:
        print(f"  defs {m:9} n {t[f'defs_{m}_n']:3}  hit@1 {t[f'defs_{m}_hit1']:.4f}  "
              f"hit@any {t[f'defs_{m}_hit_any']:.4f}")
    print(f"  refs precision {t['refs_precision_micro']:.4f} micro, "
          f"{t['refs_precision_macro']:.4f} macro; recall {t['refs_recall_micro']:.4f} micro, "
          f"{t['refs_recall_macro']:.4f} macro; {t['refs_lower_bounds']} lower bounds")


CHECKED = [f"defs_{m}_{h}" for m in DEFS_MODES for h in ("hit1", "hit_any")] + [
    "refs_precision_micro", "refs_recall_micro"]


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
        with open(os.path.join(HERE, "truth", f"{repo}.json")) as f:
            truth = json.load(f)
        if not benchlib.has_commit(path, truth["rev"]):
            sys.exit(f"{path} has no commit {truth['rev']}")
        if not args.q:
            print(f"{repo} at {truth['rev'][:10]}")
        rows, counters = score_repo(args.bin, path, truth, args.q)
        t = totals(rows)
        results[repo] = dict(identifiers=rows, counters=counters, totals=t)
        print_totals(repo, t)
        print("  index counters: " + ", ".join(f"{k} {v}" for k, v in counters.items()))

    if args.update:
        base = benchlib.load_baseline(BASELINE) or {}
        base.update(results)
        benchlib.save_baseline(BASELINE, base)
        print(f"wrote {BASELINE}")
    if args.check:
        sys.exit(check(results))


def check(results):
    base = benchlib.load_baseline(BASELINE)
    failures = []
    for repo, now in results.items():
        if base is None or repo not in base:
            failures.append(f"{repo}: not in baseline.json; run with --update")
            continue
        old = base[repo]
        for k in COUNTERS:
            if old["counters"][k] != now["counters"][k]:
                failures.append(f"{repo}: counter {k} {old['counters'][k]} -> {now['counters'][k]}")
        for k in CHECKED:
            if now["totals"][k] < old["totals"][k] - TOLERANCE:
                failures.append(f"{repo}: {k} dropped: {old['totals'][k]:.4f} -> "
                                f"{now['totals'][k]:.4f}")
    for f in failures:
        print(f"CHECK FAILED: {f}")
    if not failures:
        print("check passed: no score dropped by more than "
              f"{TOLERANCE}, counters unchanged")
    return 1 if failures else 0


if __name__ == "__main__":
    main()
