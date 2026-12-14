#!/usr/bin/env python3
"""Regenerates truth.json.gz from the syn oracle in oracle/, which shares no code with
either tool. Per commit (first parent, renames at 50%), it pairs items by kind and name, then
by name without generics and lifetimes. A pair changed if its normalized signature, body or
attributes differ; cosmetic if only the text differs. A removed and an added item with the
same body in two files are a move.

usage: oracle.py --repos DIR [--oracle PATH]

  --repos   clones named as in repos.tsv
  --oracle  the built oracle (default: build it into target/compare-oracle)
"""

import argparse
import gzip
import json
import os
import subprocess
import sys
import tempfile
from collections import Counter, defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
import benchlib  # noqa: E402
from names import nospace, sem_name, strip_generics  # noqa: E402

TRUTH = os.path.join(HERE, "truth.json.gz")
EMPTY = {"items": [], "toplevel": []}


def git(repo, *args):
    p = benchlib.run(["git", "-C", repo, *args])
    if p.returncode != 0:
        sys.exit(f"git {' '.join(args)} failed in {repo}:\n{p.stderr.decode(errors='replace')}")
    return p.stdout


def changed(repo, sha):
    """`(status, old path, new path, old blob, new blob)` of the changed `.rs` files."""
    out = git(repo, "diff-tree", "-r", "-M50%", "--no-commit-id", "--raw", f"{sha}^", sha).decode()
    rows = []
    for line in out.splitlines():
        meta, *paths = line.split("\t")
        m1, m2, b1, b2, st = meta[1:].split()
        if not any(p.endswith(".rs") for p in paths) or {m1, m2} & {"120000", "160000"}:
            continue
        st = st[0]
        old = paths[0] if st != "A" else None
        new = paths[-1] if st != "D" else None
        if old and not old.endswith(".rs"):
            old, st = None, "A"
        if new and not new.endswith(".rs"):
            new, st = None, "D"
        rows.append((st, old, new, b1 if old else None, b2 if new else None))
    return rows


def raw_text(src, span):
    if not span:
        return None
    l1, c1, l2, c2 = span
    if l1 == l2:
        return src[l1 - 1][c1:c2]
    return "\n".join([src[l1 - 1][c1:]] + src[l1:l2 - 1] + [src[l2 - 1][:c2]])


def parse_blobs(oracle, repo, blobs):
    """`{blob: oracle record}`, each item with its raw text."""
    blobs = sorted({b for b in blobs if b})
    out = {}
    with tempfile.TemporaryDirectory(prefix="compare-") as d:
        paths = []
        for b in blobs:
            p = os.path.join(d, b + ".rs")
            with open(p, "wb") as f:
                f.write(git(repo, "cat-file", "blob", b))
            paths.append(p)
        p = subprocess.run(["timeout", "-s", "KILL", "120", oracle], input="\n".join(paths) + "\n",
                           capture_output=True, text=True)
        if p.returncode != 0:
            sys.exit(f"oracle failed:\n{p.stderr}")
        for line in p.stdout.splitlines():
            r = json.loads(line)
            with open(r["path"], encoding="utf-8", errors="replace") as f:
                src = f.read().split("\n")
            for it in r.get("items", []):
                it["raw"] = raw_text(src, it["span"])
            out[os.path.basename(r["path"])[:-3]] = r
    return out


def qname(it):
    return "::".join(it["container"] + [it["name"]])


def content(it):
    return (it["sig"], it["body"], it["attrs"])


def pair(old, new, keyf):
    """Pairs items with the same key: those with the same content first, then in order."""
    groups = defaultdict(lambda: ([], []))
    for it in old:
        groups[keyf(it)][0].append(it)
    for it in new:
        groups[keyf(it)][1].append(it)
    pairs, lone_old, lone_new = [], [], []
    for _, (os_, ns) in sorted(groups.items()):
        for o in list(os_):
            m = next((n for n in ns if content(n) == content(o)), None)
            if m is not None:
                os_.remove(o)
                ns.remove(m)
                pairs.append((o, m))
        pairs += list(zip(os_, ns))
        lone_old += os_[len(ns):]
        lone_new += ns[len(os_):]
    return pairs, lone_old, lone_new


def entry(op, file, it, changes, cfg):
    return dict(op=op, file=file, kind=it["kind"], name=qname(it), changes=changes,
                line=it["line"], cfg=cfg, sig=it["sig"], body=it["body"], attrs=it["attrs"],
                raw=it["raw"])


def diff_items(old, new, file, out, cosmetic):
    count = Counter((it["kind"], qname(it)) for it in old + new)
    p1, lo, ln = pair(old, new, lambda i: (i["kind"], qname(i)))
    p2, lo, ln = pair(lo, ln, lambda i: (i["kind"], strip_generics(qname(i))))
    for o, n in p1 + p2:
        ch = [k for k, a in (("signature", "sig"), ("body", "body"), ("attrs", "attrs")) if o[a] != n[a]]
        if ch:
            cfg = max(count[(n["kind"], qname(n))], count[(o["kind"], qname(o))]) > 2
            out.append(entry("~", file, n, ch, cfg))
        elif o["raw"] != n["raw"]:
            cosmetic.append(dict(file=file, kind=n["kind"], name=qname(n), line=n["line"]))
    for op, lone in (("-", lo), ("+", ln)):
        out += [entry(op, file, it, [], count[(it["kind"], qname(it))] > 1) for it in lone]


def diff_top(old, new, file, out):
    groups = defaultdict(lambda: ([], []))
    for t in old:
        groups[nospace(t["label"])][0].append(t)
    for t in new:
        groups[nospace(t["label"])][1].append(t)
    for label, (os_, ns) in sorted(groups.items()):
        for o in list(os_):
            m = next((n for n in ns if n["hash"] == o["hash"]), None)
            if m is not None:
                os_.remove(o)
                ns.remove(m)
        out += [dict(op="~", file=file, label=label, line=n["line"]) for n in ns[:len(os_)]]
        out += [dict(op="-", file=file, label=label, line=o["line"]) for o in os_[len(ns):]]
        out += [dict(op="+", file=file, label=label, line=n["line"]) for n in ns[len(os_):]]


def find_moves(items):
    """Replaces one removed and one added item with the same kind, loose name and body in two
    files by a move."""
    key = lambda e: (e["kind"], strip_generics(e["name"]), e["body"])  # noqa: E731
    rem, add = defaultdict(list), defaultdict(list)
    for e in items:
        if e["kind"] != "mod" and e["op"] in "-+":
            (rem if e["op"] == "-" else add)[key(e)].append(e)
    for k, rs in rem.items():
        as_ = add.get(k, [])
        if len(rs) == 1 and len(as_) == 1 and rs[0]["file"] != as_[0]["file"]:
            r, a = rs[0], as_[0]
            ch = [c for c, f in (("signature", "sig"), ("attrs", "attrs")) if r[f] != a[f]]
            items.remove(r)
            items.remove(a)
            items.append(dict(a, op=">", changes=ch, from_file=r["file"]))


def oracle_commit(oracle, repo, sha, keep_text=False):
    """The changed items of a commit against its first parent; with `keep_text`, each keeps
    its normalized `sig`, the hashes of its `body` and `attrs`, and its `raw` text (of the new
    side)."""
    rows = changed(repo, sha)
    recs = parse_blobs(oracle, repo, [b for r in rows for b in r[3:]])
    items, top, cosmetic, errors, renames = [], [], [], [], []
    fns = defaultdict(set)
    for st, old, new, bo, bn in rows:
        ro, rn = recs.get(bo, EMPTY), recs.get(bn, EMPTY)
        for r, p in ((ro, old), (rn, new)):
            fns[p].update(sem_name("fn", it["container"], it["name"]) for it in r.get("items", [])
                          if it["kind"] == "fn")
            if "error" in r:
                errors.append(dict(file=p, error=r["error"]))
        if "error" in ro or "error" in rn:
            continue
        file = new or old
        if st == "R":
            renames.append(dict(old=old, new=new))
        diff_items(ro["items"], rn["items"], file, items, cosmetic)
        if st in "MR":
            diff_top(ro["toplevel"], rn["toplevel"], file, top)
        else:
            top += [dict(op="+" if new else "-", file=file, label=nospace(t["label"]), line=t["line"])
                    for t in (rn if new else ro)["toplevel"]]
    find_moves(items)
    for e in items if not keep_text else []:
        for f in ("body", "attrs", "sig", "raw"):
            e.pop(f, None)
    fns.pop(None, None)
    return dict(sha=sha, items=items, toplevel=top, cosmetic=cosmetic, errors=errors,
                renames=renames, fns={p: sorted(v) for p, v in sorted(fns.items())})


def build_oracle():
    target = os.path.join(benchlib.ROOT, "target", "compare-oracle")
    p = benchlib.run(["cargo", "build", "--release", "--locked", "--quiet",
                      "--manifest-path", os.path.join(HERE, "oracle", "Cargo.toml"),
                      "--target-dir", target], deadline=1800)
    if p.returncode != 0:
        sys.exit(f"building the oracle failed:\n{p.stderr.decode(errors='replace')}")
    return os.path.join(target, "release", "compare-oracle")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repos", required=True)
    ap.add_argument("--oracle")
    args = ap.parse_args()
    oracle = os.path.abspath(args.oracle) if args.oracle else build_oracle()
    commits = []
    for repo, sha in benchlib.read_tsv(os.path.join(HERE, "commits.tsv")):
        rec = oracle_commit(oracle, os.path.join(args.repos, repo), sha)
        commits.append(dict(repo=repo, **rec))
        print(f"{repo:10} {sha[:10]}  changes {len(rec['items']):4}  cosmetic {len(rec['cosmetic']):3}",
              file=sys.stderr)
    with gzip.GzipFile(TRUTH, "wb", mtime=0) as f:
        f.write(json.dumps(dict(commits=commits), sort_keys=True).encode())


if __name__ == "__main__":
    main()
