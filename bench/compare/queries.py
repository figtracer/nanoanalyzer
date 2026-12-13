#!/usr/bin/env python3
"""Scores `nanoanalyzer defs` and `refs`, and optionally sem 0.30.1 `find` and `find --callers`,
against a rust-analyzer SCIP index of one repository from repos.tsv.

- defs recall: definition sites found by name, by SCIP kind; defs precision: hits in indexed
  files that are a definition of that name (sem impl blocks not counted).
- ranking: 300 sampled use sites in another file than the definition; hit@1 of nanoanalyzer
  `defs NAME --from FILE`, `defs NAME` and sem `find NAME`.
- refs: 60 sampled functions and methods; nanoanalyzer `refs Type::name` (or `name`) and sem
  callers, against the function's SCIP references.

A hit matches a definition 0 to 2 lines after it (nanoanalyzer) or inside its range (sem).

usage: queries.py --repo DIR --scip FILE [--bin PATH] [--sem PATH] [--out FILE]

The clone must be checked out at the revision in repos.tsv, the one the index was built from.
Python 3 standard library only.
"""

import argparse
import json
import os
import random
import re
import sys
from collections import Counter, defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
import benchlib  # noqa: E402
from score import SEM_ENV  # noqa: E402

SLACK = 2
SKIP_KINDS = {37, 44, 58, 61}  # parameter, self, type parameter, local variable
FN_KINDS = {17, 26, 70, 80}  # function, method, trait method, associated function
KIND_NAMES = {3: "assoc type", 8: "const", 11: "enum", 12: "variant", 15: "field", 17: "fn",
              25: "macro", 26: "method", 29: "module", 49: "struct", 53: "trait",
              55: "type", 70: "trait method", 80: "assoc fn", 82: "static"}
IDENT = re.compile(r"^(r#)?[A-Za-z_][A-Za-z0-9_]*$")


class Truth:
    """Definitions and references of the SCIP index, with the names at their ranges."""

    def __init__(self, repo, scip):
        docs = benchlib.read_scip(scip)
        self.indexed = {rel for rel, _, _ in docs}
        kinds = {}
        for _, _, k in docs:
            kinds.update(k)
        self.defs = set()  # (symbol, path, line, name, kind)
        self.def_lines = defaultdict(set)  # name -> {(path, line)} of every definition
        self.refs = defaultdict(set)  # symbol -> {(path, line)}
        for rel, occs, _ in docs:
            with open(os.path.join(repo, rel), encoding="utf-8", errors="replace") as f:
                lines = f.read().split("\n")
            for sym, (l1, c1, l2, c2), roles in occs:
                text = lines[l1][c1:c2] if l1 == l2 and l1 < len(lines) else ""
                if not sym or not IDENT.match(text):
                    continue
                name = text.removeprefix("r#")
                if not roles & 1:
                    self.refs[sym].add((rel, l1 + 1))
                    continue
                self.def_lines[name].add((rel, l1 + 1))
                k = kinds.get(sym, 0)
                if sym.startswith("local ") or k in SKIP_KINDS or sym.endswith("]") or (
                        sym.endswith(")") and not sym.endswith("().")):
                    continue
                self.defs.add((sym, rel, l1 + 1, name, k))
        self.defs = sorted(self.defs)
        self.sites = defaultdict(set)
        self.name = {}
        for sym, rel, line, name, _ in self.defs:
            self.sites[sym].add((rel, line))
            self.name[sym] = name


def nano_at(hit, sites):
    return any(hit["path"] == p and hit["line"] <= l <= hit["line"] + SLACK for p, l in sites)


def sem_at(ent, sites):
    return any(ent["file"] == p and ent["start_line"] <= l <= ent["end_line"] for p, l in sites)


def rank(hits, sites, at):
    return next((i + 1 for i, h in enumerate(hits) if at(h, sites)), None)


class Nano:
    def __init__(self, binary, repo, store):
        self.binary, self.repo, self.store = binary, repo, store

    def json(self, args):
        return benchlib.run_json(self.binary, self.repo, args, self.store)

    def defs(self, names):
        return {n: self.json(["defs", "HEAD", n])["hits"] for n in names}

    def refs(self, query):
        d = self.json(["refs", "HEAD", query])
        return {(f["path"], l["line"]) for f in d["files"] for l in f["lines"]}


class Sem:
    def __init__(self, binary, repo):
        self.binary, self.repo = binary, repo
        self.env = dict(os.environ, **SEM_ENV)

    def json(self, args):
        p = benchlib.run([self.binary, "find", *args, "--json"], cwd=self.repo, env=self.env,
                         deadline=120)
        return json.loads(p.stdout) if p.returncode == 0 and p.stdout.strip() else []

    def defs(self, names):
        out = {}
        for i in range(0, len(names), 200):
            batch = names[i:i + 200]
            res = self.json(batch)
            if len(batch) == 1:  # One name gives the matches, not a list of queries.
                res = [dict(query=batch[0], matches=res if isinstance(res, list) else [])]
            out.update((r["query"], r.get("matches", [])) for r in res if "query" in r)
        return out

    def callers(self, ent):
        res = self.json([f"{ent['name']}@{ent['start_line']}", "--in", ent["file"], "--callers"])
        return {(c["file"], s["line"]) for r in (res if isinstance(res, list) else [res])
                for field in ("callers", "possible_callers") for c in r.get(field, [])
                for s in c.get("sites", [])}


def qualified(sym, name):
    """`Type::name` for a method symbol, else None."""
    m = re.search(r"impl#\[`?([A-Za-z_0-9]+)[^\]]*\](?:\[[^\]]*\])?" + re.escape(name) + r"\(\)\.$", sym)
    m = m or re.search(r"([A-Za-z_0-9]+)#" + re.escape(name) + r"\(\)\.$", sym)
    return f"{m.group(1)}::{name}" if m else None


def ratio(a, b):
    return round(benchlib.ratio(a, b), 4)


def score_defs(truth, tool, found, at, skip_hit):
    """Recall by kind and precision of the hits `found` per name; `at(hit, sites)`."""
    by_kind = defaultdict(Counter)
    for sym, rel, line, name, k in truth.defs:
        c = by_kind[KIND_NAMES.get(k, "other")]
        c["n"] += 1
        c["found"] += any(at(h, [(rel, line)]) for h in found.get(name, []))
    tp = fp = 0
    for name, hits in found.items():
        for h in hits:
            if not skip_hit(h):
                ok = at(h, truth.def_lines[name])
                tp, fp = tp + ok, fp + (not ok)
    n = sum(c["n"] for c in by_kind.values())
    f = sum(c["found"] for c in by_kind.values())
    return {f"{tool}_defs_recall": ratio(f, n), f"{tool}_defs_precision": ratio(tp, tp + fp),
            f"{tool}_defs_by_kind": {k: [c["found"], c["n"]] for k, c in sorted(by_kind.items())}}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--scip", required=True)
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    ap.add_argument("--sem")
    ap.add_argument("--out")
    args = ap.parse_args()
    repo = os.path.abspath(args.repo)
    truth = Truth(repo, args.scip)
    names = sorted({d[3] for d in truth.defs})
    rng = random.Random(1)
    uses = sorted({(sym, rel) for sym, refs in truth.refs.items() if sym in truth.sites
                   for rel, _ in refs if rel not in {p for p, _ in truth.sites[sym]}})
    uses = rng.sample(uses, min(300, len(uses)))
    fns = sorted({d[0] for d in truth.defs if d[4] in FN_KINDS and truth.refs.get(d[0])})
    fns = rng.sample(fns, min(60, len(fns)))
    out = dict(defs=len(truth.defs), ranking_n=len(uses), refs_fns=len(fns))

    with benchlib.private_store() as store:
        nano = Nano(os.path.abspath(args.bin), repo, store)
        nfound = nano.defs(names)
        out.update(score_defs(truth, "nano", nfound, nano_at,
                              lambda h: h["path"] not in truth.indexed))
        for mode in ("from", "plain"):
            hits1 = 0
            for sym, rel in uses:
                name = truth.name[sym]
                hits = nano.json(["defs", "HEAD", name, "--from", rel])["hits"] if mode == "from" else nfound[name]
                hits1 += rank(hits, truth.sites[sym], nano_at) == 1
            out[f"nano_{mode}_hit1"] = ratio(hits1, len(uses))
        tp = got = n = 0
        for sym in fns:
            name = truth.name[sym]
            sites = {s for s in nano.refs(qualified(sym, name) or name) if s[0] in truth.indexed}
            sites -= truth.sites[sym]
            tp, got, n = tp + len(sites & truth.refs[sym]), got + len(sites), n + len(truth.refs[sym])
        out.update(nano_refs_precision=ratio(tp, got), nano_refs_recall=ratio(tp, n))

    if args.sem:
        sem = Sem(os.path.abspath(args.sem), repo)
        sfound = sem.defs(names)
        out.update(score_defs(truth, "sem", sfound, sem_at,
                              lambda e: e["file"] not in truth.indexed or e["type"] == "impl"))
        out["sem_hit1"] = ratio(sum(rank(sfound.get(truth.name[s], []), truth.sites[s], sem_at) == 1
                                    for s, _ in uses), len(uses))
        tp = got = n = 0
        for sym in fns:
            ent = next((e for e in sfound.get(truth.name[sym], []) if sem_at(e, truth.sites[sym])), None)
            sites = {s for s in sem.callers(ent) if s[0] in truth.indexed} if ent else set()
            tp, got, n = tp + len(sites & truth.refs[sym]), got + len(sites), n + len(truth.refs[sym])
        out.update(sem_refs_precision=ratio(tp, got), sem_refs_recall=ratio(tp, n))

    text = json.dumps(out, indent=1, sort_keys=True)
    print(text)
    if args.out:
        with open(args.out, "w") as f:
            f.write(text + "\n")


if __name__ == "__main__":
    main()
