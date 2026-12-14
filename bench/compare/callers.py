#!/usr/bin/env python3
"""Compares `nanoanalyzer callers` with `sem find --callers` on functions of one repository.

The truth is a rust-analyzer SCIP index: the reference sites (file, line) of each sampled
function, without the lines of `use` items. A sample is a function or method that the index
defines once and that has such a site.

Each tool gives caller entities for certain, and sites that it cannot decide:

- nanoanalyzer: `callers HEAD <name>`, the target at the definition's line. The certain
  callers are its call sites, grouped by the enclosing item. The undecided sites are the
  `unknown` list, for a function of a trait impl the calls through a trait object, and for a
  function of a trait the calls of its impls, which SCIP counts for the impl;
- sem: `sem find <name>@<line> --in <file> --callers`. The certain callers are the entities
  of `related`; the undecided sites are those of `possible_callers`.

- entity precision: certain caller entities that hold a truth site / certain caller entities
  in files of the index. SCIP has no occurrence at some calls (in some macro arguments, and
  in code that a `cfg` disables), so a right caller can count as wrong. For nanoanalyzer,
  whose sites have columns, `refuted` counts the wrong entities with a site where SCIP names
  another symbol;
- site recall: truth sites that a certain caller covers / truth sites. nanoanalyzer covers a
  site by its line, sem by the line range of the caller entity;
- silent misses: truth sites that are neither covered nor listed as undecided;
- undecided: sites listed as undecided, per sampled function.

usage: callers.py --repo DIR --scip FILE [--bin PATH] [--sem PATH] [--n 100] [--out FILE]

The clone must be checked out at the revision that the index was built from. sem writes its
index into the clone's `.git`; use a copy. Python 3 standard library only.
"""

import argparse
import json
import os
import random
import re
import sys
from collections import defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
import benchlib  # noqa: E402
from edges import FN_KINDS, Truth  # noqa: E402
from score import SEM_ENV  # noqa: E402

FN_NAME = re.compile(r"([A-Za-z_][A-Za-z0-9_]*)\(\)\.$")
IMPORT = re.compile(r"^\s*(pub(\([^)]*\))?\s+)?use\s")


def use_lines(text):
    """The 1-based lines of `text` that a `use` item spans."""
    out, inside = set(), False
    for i, line in enumerate(text, 1):
        inside = inside or bool(IMPORT.match(line))
        if inside:
            out.add(i)
            inside = ";" not in line
    return out


def samples(truth, repo, n):
    """`(symbol, name, (path, line), truth sites)` of up to `n` functions."""
    refs = defaultdict(set)
    for (path, line, _), syms in truth.at.items():
        for s in syms:
            refs[s].add((path, line))
    imports = {}

    def imported(path, line):
        if path not in imports:
            with open(os.path.join(repo, path), encoding="utf-8", errors="replace") as f:
                imports[path] = use_lines(f.read().split("\n"))
        return line in imports[path]

    out = []
    for sym in sorted(truth.defined):
        m = FN_NAME.search(sym)
        if truth.kinds.get(sym, 0) not in FN_KINDS or not m or len(truth.defined[sym]) != 1:
            continue
        (path, line, _), = truth.defined[sym]
        sites = {s for s in refs[sym] if not imported(*s)}
        if sites:
            out.append((sym, m.group(1), (path, line), sites))
    return random.Random(1).sample(out, min(n, len(out)))


def nano_answer(binary, flags, repo, store, name, at):
    """`(caller entities as site sets, undecided sites)`, or `None` without the target."""
    env = dict(os.environ, NANOANALYZER_STORE=store)
    p = benchlib.run([binary, *flags, "-C", repo, "--format", "json", "callers", "HEAD", name], env=env)
    if p.returncode != 0:  # No item of that name: a macro makes the function.
        return None
    d = json.loads(p.stdout)
    target = [t for t in d["targets"] if (t["path"], t["line"]) == at]
    if not target:
        return None
    by_owner = defaultdict(set)
    undecided = {(u["path"], u["line"]) for u in d["unknown"]}
    for c in target[0]["callers"]:
        if c["via"] == "impl" or (c["via"] == "dispatch" and target[0]["trait"] is not None):
            undecided.add((c["path"], c["line"]))
        else:
            by_owner[(c["path"], c["from"])].add((c["path"], c["line"], c["col"]))
    return list(by_owner.values()), undecided


def sem_answer(binary, repo, name, at):
    """`(caller entities as (path, first line, last line), undecided sites)`, or `None`."""
    env = dict(os.environ, **SEM_ENV)

    def find(args):
        p = benchlib.run([binary, "find", *args, "--json"], cwd=repo, env=env, deadline=120)
        try:
            return json.loads(p.stdout)
        except ValueError:
            return None

    found = find([name, "--in", at[0]])
    found = found if isinstance(found, list) else []
    ents = [e for e in found if e.get("file") == at[0]
            and e.get("start_line", 0) <= at[1] <= e.get("end_line", 0)]
    if not ents:
        return None
    ent = min(ents, key=lambda e: e["end_line"] - e["start_line"])
    res = find([f"{name}@{ent['start_line']}", "--in", at[0], "--callers"])
    if not isinstance(res, list) or not res:
        return None
    certain = [(c["file"], c["start_line"], c["end_line"]) for c in res[0].get("related", [])]
    possible = {(c["file"], s["line"]) for c in res[0].get("possible_callers", [])
                for s in c.get("sites", [])}
    return certain, possible


def tally(c, tool, sites, covered, entities, right, undecided):
    c[tool + "_answered"] += 1
    c[tool + "_entities"] += entities
    c[tool + "_entities_right"] += right
    c[tool + "_covered"] += len(covered)
    c[tool + "_silent"] += len(sites - covered - undecided)
    c[tool + "_undecided"] += len(undecided)


def tally_nano(c, truth, sites, got):
    owners, undecided = got
    owners = [o for o in owners if next(iter(o))[0] in truth.indexed]
    lines = [{s[:2] for s in o} for o in owners]
    listed = set().union(*lines) if lines else set()
    tally(c, "nano", sites, sites & listed, len(owners),
          sum(bool(o & sites) for o in lines), undecided)
    c["nano_refuted"] += sum(not (l & sites) and any(s in truth.at for s in o)
                             for o, l in zip(owners, lines))


def tally_ranges(c, tool, truth, sites, ents, undecided):
    ents = [e for e in ents if e[0] in truth.indexed]
    inside = lambda s, e: s[0] == e[0] and e[1] <= s[1] <= e[2]  # noqa: E731
    covered = {s for s in sites if any(inside(s, e) for e in ents)}
    tally(c, tool, sites, covered, len(ents),
          sum(any(inside(s, e) for s in sites) for e in ents), undecided)


BASELINE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "callers-baseline.json")
# `--check`: no fewer truth sites covered and callers right, no more silent or refuted.
KEPT = ("truth_sites", "nano_covered", "nano_entities_right", "nano_silent", "nano_refuted")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--scip", required=True)
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    ap.add_argument("--sem")
    ap.add_argument("--n", type=int, default=100)
    ap.add_argument("--out")
    ap.add_argument("--name", help="the repository's key in the baseline")
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--save", action="store_true")
    benchlib.add_macros_arg(ap)
    args = ap.parse_args()
    flags, baseline = benchlib.mode(args, BASELINE)
    if (args.check or args.save) and not args.name:
        sys.exit("--check and --save need --name")
    repo = os.path.abspath(args.repo)
    truth = Truth(repo, args.scip)
    fns = samples(truth, repo, args.n)
    c = defaultdict(int)
    c["functions"] = len(fns)
    c["truth_sites"] = sum(len(s) for *_, s in fns)
    with benchlib.private_store() as store:
        for _, name, at, sites in fns:
            got = nano_answer(os.path.abspath(args.bin), flags, repo, store, name, at)
            if got is not None:
                tally_nano(c, truth, sites, got)
            got = sem_answer(os.path.abspath(args.sem), repo, name, at) if args.sem else None
            if got is not None:
                ents, undecided = got
                tally_ranges(c, "sem", truth, sites, ents, undecided)
    out = dict(c)
    for tool in ("nano", "sem"):
        if c[tool + "_answered"]:
            out[tool + "_entity_precision"] = benchlib.ratio(c[tool + "_entities_right"],
                                                             c[tool + "_entities"])
            out[tool + "_site_recall"] = benchlib.ratio(c[tool + "_covered"], c["truth_sites"])
    text = json.dumps(out, indent=1, sort_keys=True)
    print(text)
    if args.out:
        with open(args.out, "w") as f:
            f.write(text + "\n")
    if not (args.check or args.save):
        return
    base = benchlib.load_baseline(baseline) or {}
    kept = {k: out.get(k, 0) for k in KEPT}
    if args.save:
        base[args.name] = kept
        benchlib.save_baseline(baseline, base)
        return
    want = base.get(args.name)
    if want is None:
        sys.exit(f"no baseline for {args.name}")
    failed = [f"{k} {kept[k]} is under the baseline {want[k]}"
              for k in ("nano_covered", "nano_entities_right") if kept[k] < want[k]]
    failed += [f"{k} {kept[k]} is over the baseline {want[k]}"
               for k in ("nano_silent", "nano_refuted") if kept[k] > want[k]]
    if failed:
        sys.exit(f"callers check failed for {args.name}: " + "; ".join(failed))
    print(f"callers check passed for {args.name}")


if __name__ == "__main__":
    main()
