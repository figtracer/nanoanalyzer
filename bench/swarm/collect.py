#!/usr/bin/env python3
"""Builds the pinned pair list `pairs.tsv` from `prs.tsv`. Run once; the scorer and the
truth script read only `pairs.tsv`.

`prs.tsv` lists merged reth PRs: number, created and merged times, the head commit
(`refs/pull/<n>/head` on GitHub) and the squash commit on main. Two PRs form a pair when they
were open at the same time and both change `.rs` files. The PR that landed first is taken at
its head. The other is taken at the newest commit of its first-parent chain that does not
hold the first PR's squash commit: a head that merged main after the first PR landed already
holds its changes, and the commit before that merge is the state that met them. The base of a
pair is the later of the two merge bases with main. Both PRs are replayed onto it with
`git merge-tree`, so they start from the same commit. A pair whose replay conflicts is
skipped. Pairs that change a common `.rs` file are all kept; pairs that do not are sampled
with a fixed seed.

usage: collect.py --reth PATH --main REF [--disjoint N]
"""

import argparse
import os
import random
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import benchlib  # noqa: E402
from swarmlib import git, rebase  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--reth", required=True)
    ap.add_argument("--main", required=True)
    ap.add_argument("--disjoint", type=int, default=60)
    args = ap.parse_args()
    repo = args.reth
    prs = []
    for number, created, merged, head, landed in benchlib.read_tsv(os.path.join(HERE, "prs.tsv")):
        # The PR's own commits on its first-parent chain, newest first.
        _, chain = git(repo, "rev-list", "--first-parent", head, f"^{args.main}")
        if chain.split():
            prs.append((int(number), created, merged, chain.split(), landed))
    prs.sort(key=lambda p: p[2])
    files = {}

    def rs_files(head):
        if head not in files:
            _, mb = git(repo, "merge-base", args.main, head)
            _, out = git(repo, "diff", "--name-only", mb.strip(), head, "--", "*.rs")
            files[head] = (mb.strip(), set(out.split()))
        return files[head]

    def ancestor(a, b):
        return git(repo, "merge-base", "--is-ancestor", a, b, ok=(0, 1))[0] == 0

    shared, disjoint = [], []
    for i, a in enumerate(prs):
        for b in prs[i + 1:]:
            if b[1] >= a[2]:
                continue
            # `a` landed first. `b` before it merged main past `a`'s squash commit.
            state = next((c for c in b[3] if not ancestor(a[4], c)), None)
            if state is None:
                continue
            fa, fb = rs_files(a[3][0])[1], rs_files(state)[1]
            if fa and fb:
                (shared if fa & fb else disjoint).append((a, a[3][0], b, state))
    random.Random(7).shuffle(disjoint)
    rows = []
    for (a, ha, b, hb), kind in [(p, "shared") for p in shared] + [(p, "disjoint") for p in disjoint]:
        if kind == "disjoint" and sum(r[-1] == "disjoint" for r in rows) >= args.disjoint:
            break
        ma, mb = rs_files(ha)[0], rs_files(hb)[0]
        base = mb if ancestor(ma, mb) else ma
        if not ancestor(ma, base) or not ancestor(mb, base):
            continue
        if any(ancestor(p[4], base) for p in (a, b)):
            continue
        ra = rebase(repo, base, ha, f"pr {a[0]}")
        rb = rebase(repo, base, hb, f"pr {b[0]}")
        if ra is None or rb is None:
            continue
        rows.append((a[0], b[0], ha, hb, base, ra, rb, kind))
    with open(os.path.join(HERE, "pairs.tsv"), "w") as f:
        f.write("# pr_a\tpr_b\thead_a\thead_b\tbase\trebased_a\trebased_b\tkind\n")
        for r in rows:
            f.write("\t".join(map(str, r)) + "\n")
    print(f"{len(rows)} pairs: {sum(r[-1] == 'shared' for r in rows)} shared, "
          f"{sum(r[-1] == 'disjoint' for r in rows)} disjoint")


if __name__ == "__main__":
    main()
