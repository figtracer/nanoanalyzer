#!/usr/bin/env python3
"""Scores `nanoanalyzer edges` against a rust-analyzer SCIP index of one repository.

Every site that nanoanalyzer resolves is compared with the SCIP occurrence at the same line
and column. A resolved site is right if SCIP's symbol there is defined at the place that
nanoanalyzer names. It is wrong if SCIP names another place, a local, or a symbol that the
index does not define (another crate). Two rules follow from what SCIP records:

- a `dispatch` site (a call through a trait: `Trait::f(..)`, or a method of a trait object)
  names the trait's function. It is right if SCIP names that function, or the function of
  that name in an impl of that trait, which rust-analyzer gives where it infers the type;
- a method call that nanoanalyzer resolves to a function of a trait impl is right if SCIP
  names the function of that name of that trait: rust-analyzer gives the trait's declaration
  for a method call, and the impl's function for a path;
- SCIP lists one symbol at a `use` leaf. Where a leaf names a module or type and also a
  value, the `use-value` row of the value is not scored.

- precision: right / resolved sites that have a SCIP occurrence;
- recall: right / SCIP references to symbols that the index defines (items only: no locals,
  parameters, type parameters or fields), and the same for functions and methods only;
- unknown rate: sites answered `unknown` / sites with a SCIP occurrence, by reason.

usage: edges.py --repo DIR --scip FILE [--bin PATH] [--name NAME] [--out FILE]
       edges.py --repo DIR --scip FILE --name NAME --check | --save

`--check` compares with `edges-baseline.json`: precision must be at least 99.5%, recall must
not fall more than 0.5 points below the baseline, and no more `external` sites than in the
baseline may be items of the repository. The clone must be checked out at the
revision that the index was built from. Python 3 standard library only.
"""

import argparse
import json
import os
import sys
from collections import Counter, defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import benchlib  # noqa: E402

BASELINE = os.path.join(HERE, "edges-baseline.json")
# parameter, self parameter, type parameter, local variable, field
NOT_ITEMS = {37, 44, 58, 61, 15}
FN_KINDS = {17, 26, 70, 80}  # function, method, trait method, associated function
MIN_PRECISION = 0.995
RECALL_SLACK = 0.005


def byte_col(line, col):
    """The byte column of a UTF-8 line for a column that SCIP counts in code units."""
    return col if line.isascii() else len(line[:col].encode())


class Truth:
    """Where each symbol of the index is defined, and the symbols at each place."""

    def __init__(self, repo, scip):
        docs = benchlib.read_scip(scip)
        self.kinds = {}
        self.defined = defaultdict(set)  # symbol -> {(path, line, col)}
        self.at = defaultdict(set)  # (path, line, col) -> {symbol}, references only
        self.indexed = set()
        for rel, occs, kinds in docs:
            self.indexed.add(rel)
            self.kinds.update(kinds)
            with open(os.path.join(repo, rel), encoding="utf-8", errors="replace") as f:
                lines = f.read().split("\n")
            for sym, (l1, c1, _, _), roles in occs:
                if not sym or l1 >= len(lines):
                    continue
                place = (rel, l1 + 1, byte_col(lines[l1], c1) + 1)
                if roles & 1:
                    self.defined[sym].add(place)
                else:
                    self.at[place].add(sym)

    def item(self, sym):
        """Whether a symbol is an item that the index defines."""
        return (not sym.startswith("local ") and sym in self.defined
                and self.kinds.get(sym, 0) not in NOT_ITEMS)


def place(text):
    path, line, col = text.rsplit(":", 2)
    return path, int(line), int(col)


def score(truth, rows):
    c = Counter()
    by_kind = defaultdict(Counter)
    reasons = Counter()
    wrong = []
    right_at = set()
    for at, kind, name, outcome, target, detail in rows:
        if kind == "use-value":
            continue
        at = place(at)
        c["sites"] += 1
        syms = truth.at.get(at)
        if not syms:
            c["no_occurrence_" + outcome] += 1
            continue
        c["scored"] += 1
        items = {s for s in syms if truth.item(s)}
        if outcome in ("resolved", "dispatch"):
            # `get`: a lookup must not add the symbol to the definitions of the index.
            ok = any(place(target) in truth.defined.get(s, ()) for s in syms)
            if kind == "method" and not ok and detail.endswith(")") and " (impl " in detail:
                trait = detail[:-1].rsplit(" (impl ", 1)[1]
                ok = any(s.endswith(f"{trait}#{name}().") for s in syms)
            if outcome == "dispatch" and not ok:
                trait, fn = detail.split("::")[-2:]
                ok = any(f"[{trait}]{fn}()." in s or f"[`{trait}<" in s and s.endswith(f"]{fn}().")
                         for s in syms)
            c["resolved"] += 1
            c["right"] += ok
            by_kind[kind]["resolved"] += 1
            by_kind[kind]["right"] += ok
            if ok:
                right_at.add(at)
            else:
                wrong.append(dict(at="%s:%d:%d" % at, kind=kind, name=name, got=target,
                                  want=sorted(syms)[0]))
        elif outcome == "unknown":
            c["unknown"] += 1
            c["unknown_item"] += bool(items)
            reasons[detail] += 1
        elif outcome == "external":
            c["external"] += 1
            c["external_item"] += bool(items)
            if items:
                wrong.append(dict(at="%s:%d:%d" % at, kind=kind, name=name, got="external",
                                  want=sorted(items)[0]))
    # Recall over the references of the index.
    for at, syms in truth.at.items():
        items = [s for s in syms if truth.item(s)]
        if not items:
            continue
        fn = any(truth.kinds.get(s, 0) in FN_KINDS for s in items)
        c["truth_refs"] += 1
        c["truth_fn_refs"] += fn
        c["found_refs"] += at in right_at
        c["found_fn_refs"] += fn and at in right_at
    out = {k: c[k] for k in sorted(c)}
    out.update(
        precision=round(benchlib.ratio(c["right"], c["resolved"]), 4),
        recall=round(benchlib.ratio(c["found_refs"], c["truth_refs"]), 4),
        fn_recall=round(benchlib.ratio(c["found_fn_refs"], c["truth_fn_refs"]), 4),
        unknown_rate=round(benchlib.ratio(c["unknown"], c["scored"]), 4),
        by_kind={k: [v["right"], v["resolved"]] for k, v in sorted(by_kind.items())},
        unknown_reasons=dict(reasons.most_common()),
    )
    return out, wrong


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--scip", required=True)
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    ap.add_argument("--name", help="the repository's key in the baseline")
    ap.add_argument("--out")
    ap.add_argument("--wrong", help="write the sites that disagree with the index to this file")
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--save", action="store_true")
    benchlib.add_macros_arg(ap)
    args = ap.parse_args()
    flags, baseline = benchlib.mode(args, BASELINE)
    repo = os.path.abspath(args.repo)
    truth = Truth(repo, args.scip)
    with benchlib.private_store() as store:
        env = dict(os.environ, NANOANALYZER_STORE=store)
        p = benchlib.run([os.path.abspath(args.bin), *flags, "-C", repo, "edges", "HEAD"], env=env)
        if p.returncode != 0:
            sys.exit(f"nanoanalyzer edges failed in {repo}:\n{p.stderr.decode(errors='replace')}")
    rows = [line.split("\t") for line in p.stdout.decode().splitlines()]
    rows = [r for r in rows if r[0].rsplit(":", 2)[0] in truth.indexed]
    out, wrong = score(truth, rows)
    text = json.dumps(out, indent=1, sort_keys=True)
    print(text)
    if args.out:
        with open(args.out, "w") as f:
            f.write(text + "\n")
    if args.wrong:
        with open(args.wrong, "w") as f:
            json.dump(wrong, f, indent=1)
    if not (args.check or args.save):
        return
    if not args.name:
        sys.exit("--check and --save need --name")
    base = benchlib.load_baseline(baseline) or {}
    kept = {k: out[k] for k in ("precision", "recall", "fn_recall", "unknown_rate", "resolved")}
    kept["wrong"] = out["resolved"] - out["right"]
    kept["external_item"] = out["external_item"]
    if args.save:
        base[args.name] = kept
        benchlib.save_baseline(baseline, base)
        return
    want = base.get(args.name)
    if want is None:
        sys.exit(f"no baseline for {args.name}")
    failed = []
    if out["precision"] < MIN_PRECISION:
        failed.append(f"precision {out['precision']} is under {MIN_PRECISION}")
    if out["external_item"] > want.get("external_item", 0):
        failed.append(f"{out['external_item']} external sites are items of the repository")
    for k in ("recall", "fn_recall"):
        if out[k] < want[k] - RECALL_SLACK:
            failed.append(f"{k} {out[k]} is under the baseline {want[k]}")
    if failed:
        sys.exit("edges check failed for %s: %s" % (args.name, "; ".join(failed)))
    print(f"edges check passed for {args.name}")


if __name__ == "__main__":
    main()
