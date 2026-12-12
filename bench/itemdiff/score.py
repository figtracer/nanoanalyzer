#!/usr/bin/env python3
"""Scores `nanoanalyzer item-diff` against the frozen truth in `truth/`.

For each commit in `commits.tsv`, the scorer derives the parent in a new private store, runs
`item-diff --format json <sha>^ <sha>`, and compares the entries with
`truth/<repo>-<first 10 hex digits of sha>.tsv`. It prints the false positives and false
negatives of each commit, then the totals, and the cost counters of each item-diff run.

usage: score.py [--reth PATH] [--stateless PATH] [--bin PATH] [--check | --update] [-q]

  --check    exit 1 if any commit differs from baseline.json: its false positives, false
             negatives or entries with a wrong op or change types, its counts, or its
             counters. An improvement fails too; record it with --update.
  --update   rewrite baseline.json from this run
  -q         do not list false positives and negatives

Commits of a repository whose path is not given are skipped. Python 3 standard library only.
"""

import argparse
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import benchlib  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
BASELINE = os.path.join(HERE, "baseline.json")
COUNTERS = ("blobs_parsed", "blobs_reused", "nodes_built", "nodes_reused", "nodes_read",
            "outlines_read")
# The per-commit counts that the check compares, and the lists of mismatched entries.
COUNTS = ("truth", "reported", "tp", "op_ok", "changed_tp", "types_ok")
LISTS = (("fp", "FP"), ("fn", "FN"), ("wrong", "wrong op or types"))
CHANGE_TYPES = ("signature", "body", "attrs")


# Original spelling of each normalized name, for printing.
NAMES = {}


def norm(name):
    """Names compare without whitespace, so `impl<T> Foo<T>` equals `impl<T>Foo<T>`."""
    key = "".join(name.split())
    NAMES.setdefault(key, name)
    return key


def load_truth(path):
    """Entries `(file, kind, name) -> [(op, change types)]` from a truth file."""
    truth = {}
    for row in benchlib.read_tsv(path):
        if len(row) != 5:
            sys.exit(f"{path}: expected 5 tab-separated columns: {row}")
        op, file, kind, name, types = row
        if op not in ("+", "-", "~", ">", "R"):
            sys.exit(f"{path}: unknown op {op!r}")
        types = () if types == "-" else tuple(sorted(types.split(",")))
        if any(t not in CHANGE_TYPES for t in types):
            sys.exit(f"{path}: unknown change type in {row}")
        truth.setdefault((file, kind, norm(name)), []).append((op, types))
    return truth


def entries(diff):
    """The same entries from an item-diff JSON object. Use edges are not scored."""
    out = {}
    for f in diff["files"]:
        if f["status"] == "renamed":
            out.setdefault((f["path"], "file", norm(f["renamed_from"])), []).append(("R", ()))
        for c in f["changes"]:
            if c["kind"] == "use":
                continue
            name = c["label"] if c["kind"] == "toplevel" else c["qualified_name"]
            types = tuple(sorted(c.get("changed", ())))
            out.setdefault((f["path"], c["kind"], norm(name)), []).append((c["op"], types))
    return out


def score(truth, got):
    """Multiset match by key. Inside a key, equal values pair first."""
    s = dict(truth=0, reported=0, tp=0, op_ok=0, changed_tp=0, types_ok=0)
    fp, fn, wrong = [], [], []
    for key in sorted(set(truth) | set(got)):
        t, g = list(truth.get(key, [])), list(got.get(key, []))
        s["truth"] += len(t)
        s["reported"] += len(g)
        pairs = []
        for v in list(t):
            if v in g:
                g.remove(v)
                t.remove(v)
                pairs.append((v, v))
        while t and g:
            pairs.append((t.pop(0), g.pop(0)))
        fn += [(key, v) for v in t]
        fp += [(key, v) for v in g]
        for tv, gv in pairs:
            s["tp"] += 1
            s["op_ok"] += tv[0] == gv[0]
            if tv[0] == gv[0] and tv[0] in ("~", ">"):
                s["changed_tp"] += 1
                s["types_ok"] += tv[1] == gv[1]
            if tv != gv:
                wrong.append((key, tv, gv))
    return s, fp, fn, wrong


def fmt(key, v):
    file, kind, name = key
    name = NAMES.get(name, name)
    types = f" [{', '.join(v[1])}]" if v[1] else ""
    return f"{v[0]} {file}  {kind} {name}{types}"


def wrong_line(key, tv, gv):
    return f"{fmt(key, gv)}  (truth: {tv[0]} [{', '.join(tv[1])}])"


def totals(rows):
    t = dict(truth=0, reported=0, tp=0, op_ok=0, changed_tp=0, types_ok=0)
    for r in rows:
        for k in t:
            t[k] += r[k]
    return dict(
        commits=len(rows),
        truth=t["truth"],
        reported=t["reported"],
        precision=round(benchlib.ratio(t["tp"], t["reported"]), 4),
        recall=round(benchlib.ratio(t["tp"], t["truth"]), 4),
        op_accuracy=round(benchlib.ratio(t["op_ok"], t["tp"]), 4),
        change_type_accuracy=round(benchlib.ratio(t["types_ok"], t["changed_tp"]), 4),
    )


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
    repos = {"reth": args.reth, "stateless": args.stateless}
    if not any(repos.values()):
        ap.error("give --reth, --stateless or both")
    if not os.access(args.bin, os.X_OK):
        ap.error(f"no binary at {args.bin}; build it with `cargo build --release --locked`")

    rows, skipped = [], 0
    for repo_name, sha, note in benchlib.read_tsv(os.path.join(HERE, "commits.tsv")):
        repo = repos.get(repo_name)
        if repo is None:
            skipped += 1
            continue
        if not benchlib.has_commit(repo, sha):
            sys.exit(f"{repo} has no commit {sha}")
        cid = f"{repo_name}-{sha[:10]}"
        truth = load_truth(os.path.join(HERE, "truth", f"{cid}.tsv"))
        with benchlib.private_store() as store:
            # Derive the parent first, so the counters measure the item-diff alone: the
            # derivation of the changed paths plus the diff walk.
            benchlib.run_json(args.bin, repo, ["index", f"{sha}^"], store)
            start = time.monotonic()
            diff = benchlib.run_json(args.bin, repo, ["item-diff", f"{sha}^", sha], store)
            wall = time.monotonic() - start
        s, fp, fn, wrong = score(truth, entries(diff))
        s["counters"] = {k: diff["stats"][k] for k in COUNTERS}
        s["fp"] = sorted(fmt(key, v) for key, v in fp)
        s["fn"] = sorted(fmt(key, v) for key, v in fn)
        s["wrong"] = sorted(wrong_line(key, tv, gv) for key, tv, gv in wrong)
        s["id"] = cid
        rows.append(s)
        c = s["counters"]
        print(f"{cid}  truth {s['truth']:4}  reported {s['reported']:4}  FP {len(fp):3}  "
              f"FN {len(fn):3}  wrong op/types {len(wrong):3}  |  parsed {c['blobs_parsed']}, "
              f"nodes built {c['nodes_built']}, nodes read {c['nodes_read']}, "
              f"outlines read {c['outlines_read']}  ({wall:.2f} s)")
        if not args.q:
            for key, v in fp:
                print(f"    FP  {fmt(key, v)}")
            for key, v in fn:
                print(f"    FN  {fmt(key, v)}")
            for key, tv, gv in wrong:
                print(f"    WRONG  {wrong_line(key, tv, gv)}")
    if skipped:
        print(f"# skipped {skipped} commits of repositories without a path")

    t = totals(rows)
    print(f"\ncommits {t['commits']}  truth {t['truth']}  reported {t['reported']}")
    print(f"precision {t['precision']:.4f}  recall {t['recall']:.4f}  "
          f"op accuracy {t['op_accuracy']:.4f}  change-type accuracy "
          f"{t['change_type_accuracy']:.4f}")
    work = {k: sum(r["counters"][k] for r in rows) for k in COUNTERS}
    print("counters: " + ", ".join(f"{k} {v}" for k, v in work.items()))

    if args.update:
        benchlib.save_baseline(BASELINE, dict(
            commits={r["id"]: {k: r[k] for k in r if k != "id"} for r in rows},
            totals=t,
        ))
        print(f"wrote {BASELINE}")
    if args.check:
        sys.exit(check(rows, t))


def check(rows, t):
    """Exact comparison with the baseline, commit by commit. Returns the exit code."""
    base = benchlib.load_baseline(BASELINE)
    if base is None:
        print("no baseline.json; run with --update")
        return 1
    failures = []
    known = [r for r in rows if r["id"] in base["commits"]]
    for r in rows:
        if r["id"] not in base["commits"]:
            failures.append(f"{r['id']}: not in the baseline; run with --update")
    run_repos = {r["id"].split("-")[0] for r in rows}
    for cid in sorted(set(base["commits"]) - {r["id"] for r in rows}):
        if cid.split("-")[0] in run_repos:
            failures.append(f"{cid}: in the baseline but not run; run with --update")
    for r in known:
        old = base["commits"][r["id"]]
        diff = [f"{k} {old['counters'][k]} -> {r['counters'][k]}" for k in COUNTERS
                if old["counters"][k] != r["counters"][k]]
        if diff:
            failures.append(f"{r['id']}: counters changed: {', '.join(diff)}")
        diff = [f"{k} {old[k]} -> {r[k]}" for k in COUNTS if old[k] != r[k]]
        if diff:
            failures.append(f"{r['id']}: counts changed: {', '.join(diff)}")
        for k, label in LISTS:
            was, now = set(old.get(k, [])), set(r[k])
            failures += [f"{r['id']}: new {label}: {e}" for e in sorted(now - was)]
            failures += [f"{r['id']}: {label} gone: {e}" for e in sorted(was - now)]
    # Totals over the commits of this run only, so a run with one repository checks that
    # repository's share of the baseline.
    b = totals([base["commits"][r["id"]] for r in known])
    now = totals(known)
    for f in failures:
        print(f"CHECK FAILED: {f}")
    if failures:
        print("If the change is intended, record it with --update and say why in the commit.")
    else:
        print(f"check passed: every commit matches the baseline: precision "
              f"{now['precision']:.4f} (baseline {b['precision']:.4f}), recall "
              f"{now['recall']:.4f} (baseline {b['recall']:.4f}), counters unchanged")
    return 1 if failures else 0


if __name__ == "__main__":
    main()
