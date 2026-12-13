#!/usr/bin/env python3
"""Scores `nanoanalyzer item-diff`, and optionally sem 0.30.1, against the syn oracle's
changes in truth.json.gz for the commits in commits.tsv. Both tools get the same rules:

- An entry matches a truth entry with the same file, kind and name. A removed item counts
  under its old path. P = matched / reported, R = matched / truth, op = right operation,
  chg = right change types (signature, body, attributes).
- Tools: nano (own names), nano-top (file-level entries), nano-common (sem's names), sem.
- sem: items in function bodies are skipped, a rename is a removal and an addition, an
  in-file move is a change, a non-structural change is "flagged cosmetic".
- cosm: items whose text changed but not their tokens; cosmR reported, cosmF flagged.

Every disagreement gets a class, printed with counts and examples.

usage: score.py --repos DIR [--bin PATH] [--sem PATH] [--out DIR] [--check | --update] [-q]

  --repos   clones named as in repos.tsv; a missing one is skipped
  --sem     a sem 0.30.1 binary, run with telemetry off
  --check   exit 1 if P or R of a tool and repository drops by more than 0.005
  --update  rewrite baseline.json

Python 3 standard library only.
"""

import argparse
import gzip
import json
import os
import re
import sys
from collections import Counter, defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
import benchlib  # noqa: E402
from names import nospace, sem_key_of, split_qname, strip_generics  # noqa: E402

BASELINE = os.path.join(HERE, "baseline.json")
TOLERANCE = 0.005
SEM_KINDS = {"function": "fn", "method": "fn", "struct": "struct", "enum": "enum", "impl": "impl",
             "trait": "trait", "module": "mod", "mod": "mod", "const": "const",
             "constant": "const", "static": "static", "type": "type", "union": "union",
             "macro": "macro_rules", "macro_definition": "macro_rules"}
SEM_OPS = {"added": "+", "deleted": "-", "modified": "~", "moved": ">", "renamed": "r",
           "reordered": "o"}
SEM_ENV = dict(DO_NOT_TRACK="1", SEM_NO_TELEMETRY="1", SEM_NO_UPDATE_CHECK="1")


def nano_commit(binary, repo, sha, store):
    """nanoanalyzer's item and file-level changes and renamed files of one commit."""
    d = benchlib.run_json(binary, repo, ["item-diff", f"{sha}^", sha], store)
    items, top, renames = [], [], []
    for f in d["files"]:
        if f["status"] == "renamed":
            renames.append(dict(old=f["renamed_from"], new=f["path"]))
        for ch in f["changes"]:
            if ch["kind"] == "use" or ch.get("generated"):
                continue
            if ch["kind"] == "toplevel":
                top.append(dict(op=ch["op"], file=f["path"], label=nospace(ch["label"])))
            else:
                items.append(dict(op=ch["op"], file=f["path"], kind=ch["kind"],
                                  name=ch["qualified_name"], changes=ch.get("changed", [])))
    return items, top, renames


def sem_commit(binary, repo, sha):
    """sem's entity changes of one commit, as scored: see the module doc."""
    p = benchlib.run([binary, "diff", "--from", f"{sha}^", "--to", sha, "--json"], cwd=repo,
                     env=dict(os.environ, **SEM_ENV), deadline=120)
    if p.returncode != 0:
        sys.exit(f"sem diff failed in {repo} at {sha}:\n{p.stderr.decode(errors='replace')}")
    out = []
    for c in json.loads(p.stdout)["changes"]:
        f, kind = c["filePath"], SEM_KINDS.get(c["entityType"])
        if not f.endswith(".rs") or kind is None:
            continue
        name = c["entityName"]
        rest = c["entityId"][len(f) + 2:] if c["entityId"].startswith(f + "::") else c["entityId"]
        parts = rest.split("::", 1)
        inner = re.sub(r"@(old)?L\d+", "", parts[1] if len(parts) > 1 else name)
        cont = nospace(inner[:-len(name) - 2]) if inner.endswith("::" + name) else ""
        e = dict(op=SEM_OPS[c["changeType"]], file=f, kind=kind,
                 name=f"{cont}::{nospace(name)}" if cont else nospace(name),
                 structural=c.get("structuralChange"), old_file=c.get("oldFilePath"),
                 same_content=c.get("beforeContent") == c.get("afterContent"))
        if e["op"] == "r":
            old = nospace(c.get("oldEntityName") or "")
            out.append(dict(e, op="-", file=e["old_file"] or f, renamed=True,
                            name=f"{cont}::{old}" if cont else old))
            out.append(dict(e, op="+", renamed=True))
        elif e["op"] == ">" and not e["old_file"]:
            out.append(dict(e, op="~", moved_in_file=True))
        else:
            out.append(e)
    return out


def match(truth, got):
    """Multiset match on `k`, same operation first: (pairs, unmatched truth, unmatched got)."""
    pool = defaultdict(list)
    for g in got:
        pool[g["k"]].append(g)
    pairs, fn = [], []
    for t in sorted(truth, key=lambda t: t["op"] != "~"):
        lst = pool.get(t["k"])
        if lst:
            g = next((g for g in lst if g["op"] == t["op"]), lst[0])
            lst.remove(g)
            pairs.append((t, g))
        else:
            fn.append(t)
    return pairs, fn, [g for lst in pool.values() for g in lst]


class Scorer:
    """Counters per (tool, repo) and the disagreements, each with its class."""

    def __init__(self):
        self.tot = defaultdict(Counter)
        self.dis = []

    def score(self, tool, repo, truth, got, rec):
        c = self.tot[(tool, repo)]
        pairs, fn, fp = match(truth, got)
        c["truth"] += len(truth)
        c["got"] += len(got)
        c["matched"] += len(pairs)
        for t, g in pairs:
            c["op_ok"] += t["op"] == g["op"]
            if t["op"] != g["op"]:
                self.add(tool, repo, rec, "op", t, g)
            elif t["op"] in "~>" and "changes" in g:
                c["chg_n"] += 1
                if sorted(t["changes"]) == sorted(g["changes"]):
                    c["chg_ok"] += 1
                else:
                    self.add(tool, repo, rec, "changes", t, g)
        for t in fn:
            self.add(tool, repo, rec, "fn", t, None)
        for g in fp:
            self.add(tool, repo, rec, "fp", None, g)

    def add(self, tool, repo, rec, cls, t, g):
        self.dis.append(dict(tool=tool, repo=repo, sha=rec["sha"], cls=cls, truth=t, got=g,
                             **{"class": classify(rec, cls, t, g)}))


def classify(rec, cls, t, g):
    """A class for one disagreement, from the truth of its commit."""
    if cls == "op":
        if g.get("moved_in_file"):
            return "op: changed item reported as moved within the file"
        return f"op: truth {t['op']} reported {g['op']}"
    if cls == "changes":
        return f"change types: truth {sorted(t['changes'])} reported {sorted(g['changes'])}"
    items = rec["items"]
    if cls == "fn":
        if t["op"] == "~" and t["changes"] == ["attrs"]:
            return "fn: doc or attribute change not reported on the item"
        if t["op"] == ">":
            return "fn: move to another file not reported"
        if t.get("cfg"):
            return "fn: #[cfg] variant"
        return f"fn: other ({t['op']})"
    if "kind" not in g:
        return "fp: file-level entry"
    file, kind, name = g["k"]
    last = name.split("::")[-1]
    if g.get("moved_in_file"):
        if g["same_content"]:
            return "fp: unchanged item reported as moved within the file"
        if g["structural"] is False:
            return "fp: layout-only change reported as moved within the file"
    if g["op"] == ">" and any(r["new"] == file for r in rec["renames"]):
        return "fp: item of a renamed file reported as moved"
    if g["op"] in "-+":
        if g.get("renamed"):
            return "fp: changed impl header or container reported as a rename"
        loose = strip_generics(name)
        if any(e["op"] == "~" and e["kind"] == kind and strip_generics(e["k"][2]) == loose
               for e in items):
            return "fp: changed generics or lifetimes reported as removal and addition"
        if any(e["op"] == ">" and e["kind"] == kind and e["k"][2].split("::")[-1] == last
               for e in items):
            return "fp: move to another file reported as removal and addition"
        if any(e["k"][0] == file and e["kind"] == kind and e["k"][2].split("::")[-1] == last
               for e in items):
            return "fp: named differently from the oracle"
    if g["op"] == "~":
        if kind in ("impl", "trait", "mod") and any(
                e["k"][0] == file and e["k"][2].startswith(name + "::") for e in items):
            return "fp: container reported changed because an item in it changed"
        if any(x["file"] == file and x["kind"] == kind for x in rec["cosmetic"]):
            return "fp: comment or layout change reported as a change"
    return "fp: other"


def removed_under_old_path(renames):
    old = {r["new"]: r["old"] for r in renames}
    return lambda e: old.get(e["file"], e["file"]) if e["op"] == "-" else e["file"]


def run(args, truth):
    s = Scorer()
    present = set()
    for rec in truth:
        repo = rec["repo"]
        path = os.path.join(args.repos, repo)
        if not os.path.isdir(path) or not benchlib.has_commit(path, rec["sha"]):
            continue
        present.add(repo)
        bad = {e["file"] for e in rec["errors"]}
        tpath = removed_under_old_path(rec["renames"])
        with benchlib.private_store() as store:
            items, top, renames = nano_commit(args.bin, path, rec["sha"], store)
        npath = removed_under_old_path(renames)
        items = [e for e in items if e["file"] not in bad]
        own = lambda p: lambda e: (p(e), e["kind"], nospace(e["name"]))  # noqa: E731
        common = lambda p: lambda e: (p(e), e["kind"], sem_key_of(e["kind"], e["name"]))  # noqa: E731
        for tool, key in (("nano", own), ("nano-common", common)):
            for e in rec["items"]:
                e["k"] = key(tpath)(e)
            for e in items:
                e["k"] = key(npath)(e)
            s.score(tool, repo, rec["items"], items, rec)
            cos = {key(tpath)(dict(x, op="~")) for x in rec["cosmetic"]}
            s.tot[(tool, repo)]["cosmetic"] += len(cos)
            s.tot[(tool, repo)]["cosmetic_reported"] += sum(e["k"] in cos for e in items)
        for e in rec["toplevel"]:
            e["k"] = (tpath(e), e["label"])
        for e in top:
            e["k"] = (npath(e), e["label"])
        s.score("nano-top", repo, rec["toplevel"], top, rec)
        if not args.sem:
            continue
        # The truth keys stay in sem's spelling from the nano-common pass.
        for e in rec["items"]:
            e["k"] = common(tpath)(e)
        c = s.tot[("sem", repo)]
        scored, flagged = [], set()
        for e in sem_commit(args.sem, path, rec["sha"]):
            fns = set(rec["fns"].get(e["file"], [])) | set(rec["fns"].get(e.get("old_file") or "", []))
            segs = split_qname(e["name"])[0]
            if any("::".join(segs[:i + 1]) in fns for i in range(len(segs))):
                c["in_fn_body"] += 1
                continue
            e["k"] = (e["file"], e["kind"], e["name"])
            if e["op"] == "o" or (e["op"] == "~" and e["structural"] is False):
                flagged.add(e["k"])
            elif e["file"] not in bad:
                scored.append(e)
        s.score("sem", repo, rec["items"], scored, rec)
        cos = {common(tpath)(dict(x, op="~")) for x in rec["cosmetic"]}
        c["cosmetic"] += len(cos)
        c["cosmetic_reported"] += sum(e["k"] in cos for e in scored)
        c["cosmetic_flagged"] += len(cos & flagged)
    return s, present


def rates(c):
    r = lambda a, b: round(benchlib.ratio(a, b), 4)  # noqa: E731
    return dict(truth=c["truth"], got=c["got"], precision=r(c["matched"], c["got"]),
                recall=r(c["matched"], c["truth"]), op=r(c["op_ok"], c["matched"]),
                chg=r(c["chg_ok"], c["chg_n"]) if c["chg_n"] else None, cosmetic=c["cosmetic"],
                cosmetic_reported=c["cosmetic_reported"], cosmetic_flagged=c["cosmetic_flagged"])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repos", required=True)
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    ap.add_argument("--sem")
    ap.add_argument("--out")
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--update", action="store_true")
    ap.add_argument("-q", action="store_true")
    args = ap.parse_args()
    args.bin = os.path.abspath(args.bin)
    args.sem = args.sem and os.path.abspath(args.sem)
    with gzip.open(os.path.join(HERE, "truth.json.gz")) as f:
        truth = json.load(f)["commits"]
    s, present = run(args, truth)

    results = {}
    print(f"{'tool':12} {'repo':10} {'truth':>6} {'got':>6} {'P':>7} {'R':>7} {'op':>7} {'chg':>7} "
          f"{'cosm':>5} {'cosmR':>5} {'cosmF':>5}")
    for tool in sorted({t for t, _ in s.tot}):
        per = sorted((r, c) for (t, r), c in s.tot.items() if t == tool)
        for repo, c in per + [("total", sum((c for _, c in per), Counter()))]:
            x = rates(c)
            if repo != "total":
                results[f"{tool}/{repo}"] = x
            print(f"{tool:12} {repo:10} {x['truth']:6} {x['got']:6} {x['precision']:7.4f} "
                  f"{x['recall']:7.4f} {x['op']:7.4f} {'-' if x['chg'] is None else format(x['chg'], '.4f'):>7} {x['cosmetic']:5} "
                  f"{x['cosmetic_reported']:5} {x['cosmetic_flagged']:5}")
    classes = defaultdict(Counter)
    examples = defaultdict(list)
    for d in s.dis:
        classes[d["tool"]][d["class"]] += 1
        x = d["truth"] or d["got"]
        if len(examples[(d["tool"], d["class"])]) < 5:
            examples[(d["tool"], d["class"])].append(
                f"{d['repo']} {d['sha'][:10]} {x['op']} {x['file']} {x.get('kind', 'file-level')} "
                f"{x.get('name') or x.get('label')}")
    if not args.q:
        for tool, cs in sorted(classes.items()):
            print(f"\n{tool} disagreements")
            for cl, n in cs.most_common():
                print(f"  {n:5}  {cl}")
                for e in examples[(tool, cl)][:2]:
                    print(f"         {e}")
    if args.out:
        os.makedirs(args.out, exist_ok=True)
        with open(os.path.join(args.out, "disagreements.json"), "w") as f:
            json.dump(s.dis, f, indent=0, default=list)

    if args.update:
        benchlib.save_baseline(BASELINE, results)
        print("baseline updated")
    if args.check:
        base = benchlib.load_baseline(BASELINE) or sys.exit("no baseline.json")
        bad = []
        for key, x in results.items():
            b = base.get(key)
            if b is None:
                bad.append(f"{key}: not in the baseline")
                continue
            bad += [f"{key}: {m} {x[m]:.4f} (baseline {b[m]:.4f})" for m in ("precision", "recall")
                    if x[m] < b[m] - TOLERANCE]
        if bad:
            sys.exit("check failed:\n  " + "\n  ".join(bad))
        print(f"check passed: {len(results)} tool and repository scores within {TOLERANCE} of the baseline"
              f" ({', '.join(sorted(present))})")


if __name__ == "__main__":
    main()
