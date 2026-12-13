#!/usr/bin/env python3
"""Scores `nanoanalyzer swarm` against the `git merge-tree` truth in `truth.tsv`.

For each pair of `pairs.tsv`, the scorer replays both PRs onto the pair's base (see
`truth.py`), runs `swarm --format json <base> <a> <b>` with one private store for all pairs,
and reads which collision classes it reports. A conflict in a file that a PR renamed counts as
flagged when a collision names the file's base-side path. A pair is flagged when it has a same-item
collision or a same-container one in an impl, trait, inline module or `use` group.
Same-file collisions (items of one file's module) are counted apart. It prints recall over
the pairs and the files where git conflicts, and the false alarms.

usage: score.py --reth PATH [--bin PATH] [--check | --update] [-q]

  --check    exit 1 if any number or flagged pair differs from baseline.json
  --update   rewrite baseline.json from this run
"""

import argparse
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import benchlib  # noqa: E402
from swarmlib import renames  # noqa: E402
from truth import TRUTH, pairs, replay  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
# Sets of classes whose flags the class table counts.
COMBOS = (("same_item",), ("same_container",), ("same_use",), ("same_file",), ("semantic",),
          ("same_item", "same_container"), ("same_item", "same_container", "same_use"),
          ("same_item", "same_container", "same_use", "same_file"))
BASELINE = os.path.join(HERE, "baseline.json")


def classes(out):
    """The collision classes of a swarm run: `same_item`, `same_container` (in an item),
    `same_use`, `same_file` and `semantic`, each with the set of paths it names."""
    scope = {}
    for it in out["items"]:
        scope[it["id"]] = it["scope"]
    found = {}
    for c in out["collisions"]:
        cls = c["class"]
        if cls == "same_container":
            cls = {"item": "same_container", "use": "same_use", "file": "same_file"}[
                scope[c["item_a"]]]
        found.setdefault(cls, set()).update([c["path_a"], c["path_b"]])
    return found


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--reth", required=True)
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--update", action="store_true")
    ap.add_argument("-q", action="store_true")
    args = ap.parse_args()
    truth = {}
    for a, b, path, _, _ in benchlib.read_tsv(TRUTH):
        truth.setdefault((a, b), set()).add(path)
    flagged_classes = ("same_item", "same_container", "same_use")
    n = {"pairs": 0, "conflict_pairs": 0, "conflict_pairs_flagged": 0,
         "conflict_pairs_flagged_with_file": 0, "conflict_files": 0, "conflict_files_flagged": 0,
         "clean_pairs": 0, "clean_pairs_flagged": 0, "clean_pairs_flagged_with_file": 0,
         "semantic_pairs": 0}
    per_pair = {}
    conflict_keys = {f"{a} {b}" for a, b in truth}
    misses = []
    seconds = 0.0
    with benchlib.private_store() as store:
        for row in pairs():
            replay(args.reth, row)
            a, b, base, ra, rb = row[0], row[1], row[4], row[5], row[6]
            start = time.monotonic()
            out = benchlib.run_json(args.bin, args.reth, ["swarm", base, ra, rb], store)
            seconds += time.monotonic() - start
            found = classes(out)
            flagged = any(c in found for c in flagged_classes)
            with_file = flagged or "same_file" in found
            # swarm names base-side paths; git names a conflict in a renamed file by its new
            # path.
            paths = set().union(*(found.get(c, set()) for c in flagged_classes))
            for head in (ra, rb):
                moved = renames(args.reth, base, head)
                paths |= {moved[p] for p in paths if p in moved}
            conflicts = truth.get((a, b), set())
            n["pairs"] += 1
            n["semantic_pairs"] += "semantic" in found
            if conflicts:
                n["conflict_pairs"] += 1
                n["conflict_pairs_flagged"] += flagged
                n["conflict_pairs_flagged_with_file"] += with_file
                n["conflict_files"] += len(conflicts)
                n["conflict_files_flagged"] += len(conflicts & paths)
                for p in sorted(conflicts - paths):
                    misses.append(f"{a} {b} {p}" + ("" if flagged else " (pair not flagged)"))
            else:
                n["clean_pairs"] += 1
                n["clean_pairs_flagged"] += flagged
                n["clean_pairs_flagged_with_file"] += with_file
            per_pair[f"{a} {b}"] = sorted(found)
    flagged_total = n["conflict_pairs_flagged"] + n["clean_pairs_flagged"]
    print(f"{n['pairs']} pairs, {n['conflict_pairs']} with a .rs conflict in git")
    print(f"recall (pairs):  {n['conflict_pairs_flagged']}/{n['conflict_pairs']} = "
          f"{benchlib.ratio(n['conflict_pairs_flagged'], n['conflict_pairs']):.3f}")
    print(f"recall (files):  {n['conflict_files_flagged']}/{n['conflict_files']} = "
          f"{benchlib.ratio(n['conflict_files_flagged'], n['conflict_files']):.3f}")
    print(f"false alarms:    {n['clean_pairs_flagged']} of {flagged_total} flagged pairs merge "
          f"cleanly; {n['clean_pairs_flagged']}/{n['clean_pairs']} clean pairs flagged")
    print(f"with same-file:  recall {n['conflict_pairs_flagged_with_file']}/{n['conflict_pairs']}, "
          f"clean pairs flagged {n['clean_pairs_flagged_with_file']}/{n['clean_pairs']}")
    print(f"semantic (heuristic) collisions in {n['semantic_pairs']} pairs")
    print("by class: pairs flagged, of them with a git conflict, and recall")
    for combo in COMBOS:
        hit = [k for k, v in per_pair.items() if set(v) & set(combo)]
        good = sum(k in conflict_keys for k in hit)
        print(f"  {'+'.join(combo):45} {len(hit):4} flagged, {good:4} conflict "
              f"({benchlib.ratio(good, len(hit)):.3f}), recall "
              f"{benchlib.ratio(good, len(conflict_keys)):.3f}")
    print(f"time: {seconds:.1f} s for {n['pairs']} swarm runs (not checked)")
    if not args.q:
        for m in misses:
            print(f"  missed: {m}")
    result = {"counts": n, "pairs": per_pair, "misses": misses}
    if args.update:
        benchlib.save_baseline(BASELINE, result)
    elif args.check:
        if benchlib.load_baseline(BASELINE) != result:
            sys.exit("differs from baseline.json; record an intended change with --update")
        print("matches baseline.json")


if __name__ == "__main__":
    main()
