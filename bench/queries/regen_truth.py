#!/usr/bin/env python3
"""Optional: rebuilds truth/<repo>.json from a rust-analyzer SCIP index.

Do not run this on a development laptop. rust-analyzer needs gigabytes of memory and minutes
of CPU per revision (about 8 minutes and 10 GB peak for reth). Run it on a cloud machine. The
scorer never calls it.

usage: regen_truth.py --repo NAME --checkout PATH --sample sample-NAME.tsv
                      [--scip FILE] [--rust-analyzer BIN] --out truth/NAME.json

  --checkout  a work tree of the repository at the revision to freeze; its HEAD is the revision
  --scip      an existing SCIP index of that work tree; without it, the script runs
              `rust-analyzer scip <checkout>` first
  --sample    lines `name<TAB>category<TAB>symbol suffix`; the suffix must select exactly one
              rust-analyzer symbol that has a definition

The output has exact references for every identifier: `refs_lines` holds rust-analyzer's
occurrences at line granularity, the definition included, and `refs_count` is their number.
`indexed_files` lists the documents in the index. Python 3 standard library only.
"""

import argparse
import json
import os
import re
import subprocess
import sys
from collections import defaultdict

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import benchlib  # noqa: E402


def qualified(symbol, name):
    """`Type::name` for a method symbol, else None."""
    m = re.search(r"impl#\[`?([A-Za-z_0-9]+)[^\]]*\](?:\[[^\]]*\])?" + re.escape(name)
                  + r"\(\)\.$", symbol)
    if m:
        return f"{m.group(1)}::{name}"
    m = re.search(r"/?([A-Za-z_0-9]+)#" + re.escape(name) + r"\(\)\.$", symbol)
    return f"{m.group(1)}::{name}" if m else None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--checkout", required=True)
    ap.add_argument("--sample", required=True)
    ap.add_argument("--scip")
    ap.add_argument("--rust-analyzer", default="rust-analyzer")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    rev = subprocess.run(["git", "-C", args.checkout, "rev-parse", "HEAD"], check=True,
                         capture_output=True, text=True).stdout.strip()
    scip = args.scip
    if scip is None:
        scip = os.path.abspath(f"{args.repo}-{rev[:10]}.scip")
        subprocess.run([args.rust_analyzer, "scip", ".", "--output", scip], check=True,
                       cwd=args.checkout)
    docs = benchlib.read_scip(scip)

    occ, defs = defaultdict(set), defaultdict(set)
    for rel, occs, _ in docs:
        for sym, (line, _, _, _), roles in occs:
            if not sym or sym.startswith("local "):
                continue
            occ[sym].add((rel, line + 1))
            if roles & 1:  # SymbolRole.Definition
                defs[sym].add((rel, line + 1))

    out = []
    with open(args.sample) as f:
        sample = [l.rstrip("\n").split("\t") for l in f if l.strip() and not l.startswith("#")]
    for name, category, suffix in sample:
        cands = [s for s in defs if s.endswith(suffix)]
        if len(cands) != 1:
            sys.exit(f"{name}: suffix {suffix!r} selects {len(cands)} symbols: {cands[:5]}")
        sym = cands[0]
        truth = sorted(defs[sym])
        refs = sorted(occ[sym])
        # The --from file is a use site, in another file than the definition when one exists.
        uses = [r for r in refs if r not in defs[sym]]
        other = [u for u in uses if u[0] not in {p for p, _ in truth}]
        site = (other or uses or truth)[0]
        lines = defaultdict(list)
        for p, line in refs:
            lines[p].append(line)
        out.append(dict(name=name, category=category, symbol=sym,
                        qualified=qualified(sym, name), defs=[list(d) for d in truth],
                        from_file=site[0], refs_count=len(refs), refs_lines=dict(lines)))

    c = lambda v: json.dumps(v, separators=(",", ":"))  # noqa: E731
    with open(args.out, "w") as f:
        f.write("{\n")
        f.write(f' "repo": {c(args.repo)},\n "rev": {c(rev)},\n')
        f.write(f' "indexed_files": {c(sorted(rel for rel, _, _ in docs))},\n "identifiers": [\n')
        f.write(",\n".join("  " + c(x) for x in out))
        f.write("\n ]\n}\n")
    print(f"wrote {args.out}: {len(out)} identifiers at {rev}")


if __name__ == "__main__":
    main()
