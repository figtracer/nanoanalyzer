#!/usr/bin/env python3
"""Textual truth for the pairs of `pairs.tsv`: `git merge-tree` of the two rebased PRs.

For each pair, the script replays both PRs onto the pair's base (as `collect.py` did, with
fixed commit dates, so the commit ids must match the pinned ones), merges them with
`git merge-tree --write-tree --merge-base=<base>`, and lists the conflicted `.rs` files with
the conflict types and the line ranges of the conflict markers. It writes `truth.tsv`, or
with `--check` exits 1 if the result differs from it.

usage: truth.py --reth PATH [--check]
"""

import argparse
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import benchlib  # noqa: E402
from swarmlib import hunks, merge, rebase  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
TRUTH = os.path.join(HERE, "truth.tsv")
HEADER = "# pr_a\tpr_b\tpath\tconflict types\tmarker lines\n"


def pairs():
    return benchlib.read_tsv(os.path.join(HERE, "pairs.tsv"))


def replay(repo, row):
    """Rebuilds the rebased commits of a pair and checks them against the pinned ids."""
    a, b, head_a, head_b, base, ra, rb, _ = row
    for pr, head, pinned in ((a, head_a, ra), (b, head_b, rb)):
        got = rebase(repo, base, head, f"pr {pr}")
        if got != pinned:
            sys.exit(f"pair {a} {b}: replaying PR {pr} gave {got}, pinned {pinned}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--reth", required=True)
    ap.add_argument("--check", action="store_true")
    args = ap.parse_args()
    lines = [HEADER]
    conflicted = 0
    for row in pairs():
        replay(args.reth, row)
        a, b, base, ra, rb = row[0], row[1], row[4], row[5], row[6]
        conflicts, tree = merge(args.reth, base, ra, rb)
        rs = sorted(p for p in conflicts if p.endswith(".rs"))
        conflicted += bool(rs)
        for p in rs:
            marks = ",".join(hunks(args.reth, tree, p)) or "-"
            lines.append(f"{a}\t{b}\t{p}\t{','.join(sorted(set(conflicts[p]))) or '-'}\t{marks}\n")
    text = "".join(lines)
    print(f"{len(pairs())} pairs, {conflicted} with a .rs conflict")
    if args.check:
        with open(TRUTH) as f:
            if f.read() != text:
                sys.exit("truth.tsv differs from this run")
        print("truth.tsv matches")
    else:
        with open(TRUTH, "w") as f:
            f.write(text)


if __name__ == "__main__":
    main()
