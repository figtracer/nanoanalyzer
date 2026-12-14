#!/usr/bin/env python3
"""Scores `history <item>` against an oracle from git, beside sem 0.30.1 when --sem is given.

For `n` functions picked with a fixed seed (as bench/mcp/latency.py picks them), the oracle
walks `git log -- <path>` of the function's file and lists each commit where the function's
text, with whitespace and plain comments dropped, differs from the first parent's, and the
commit that adds it. The text is cut from `fn <name>` to its closing brace, with the doc
comments and attributes above it. A function whose name is not unique in its file is left
out, and so is a commit where it is not unique. The oracle stops at the commit that adds the
function to the file: a move from another file ends it, so the tools are scored on the
commits of the file only.

Reports per tool the commits found, missed and extra against the oracle, and the time of a
first call (empty store) and of each call. --check compares the counts with baseline.json.

usage: score.py --repo DIR [--rev HEAD] [--n 30] [--bin PATH] [--sem PATH] [--check|--update]
"""

import argparse
import json
import os
import re
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "mcp"))
import benchlib  # noqa: E402
from latency import functions  # noqa: E402

BASELINE = os.path.join(HERE, "baseline.json")


def git(repo, *args):
    return subprocess.run(["git", "-C", repo, *args], capture_output=True, check=True).stdout


STRINGS = re.compile(rb'"(?:\\.|[^"\\])*"' rb"|'(?:\\.|[^'\\])'")
COMMENTS = re.compile(rb"(?<!/)//(?!/)[^\n]*|/\*.*?\*/", re.S)


def item_text(src, name):
    """The function's text without white space and plain comments, None if the file has no
    such function, or "" if it has more than one."""
    src = COMMENTS.sub(b"", src)
    lines = src.split(b"\n")
    pat = re.compile(rb"\bfn\s+" + re.escape(name.encode()) + rb"\b")
    hits = [i for i, l in enumerate(lines) if pat.search(l)]
    if not hits:
        return None
    if len(hits) > 1:
        return ""
    start = hits[0]
    while start > 0 and re.match(rb"\s*(#\[|///|#!\[)", lines[start - 1]):
        start -= 1
    text = b"\n".join(lines[start:])
    body = STRINGS.sub(b'""', text)
    depth, end = 0, None
    head = body.find(b"fn ")
    for k in range(head, len(body)):
        c = body[k:k + 1]
        if c == b";" and depth == 0:
            end = k + 1
            break
        if c == b"{":
            depth += 1
        elif c == b"}":
            depth -= 1
            if depth == 0:
                end = k + 1
                break
    if end is None:
        return ""
    return re.sub(rb"\s+", b"", body[:end])


def oracle(repo, rev, path, name):
    """Commits of the file that change the function, newest first, down to the one that adds
    it; None if the function is not unique at `rev`."""
    if item_text(git(repo, "show", f"{rev}:{path}"), name) in (None, ""):
        return None
    log = git(repo, "log", "--format=%H %P", rev, "--", path).decode().split("\n")
    out = []
    for line in filter(None, log):
        commit, *parents = line.split()
        def at(c):
            try:
                return item_text(git(repo, "show", f"{c}:{path}"), name)
            except subprocess.CalledProcessError:
                return None
        new = at(commit)
        old = at(parents[0]) if parents else None
        if new == "" or old == "":
            continue
        if new is None:
            continue
        if old != new:
            out.append(commit)
        if old is None:
            return out
    return out


def ours(binary, repo, rev, path, line, store):
    out = benchlib.run_json(binary, repo, ["history", rev, f"{path}:{line}"], store)
    steps = out["items"][0]["steps"] if out["items"] else []
    return [s["commit"] for s in steps if s["path"] == path]


def sems(binary, repo, path, name):
    p = benchlib.run([binary, "history", name, "--file", path, "--limit", "0", "--json"], cwd=repo)
    try:
        changes = json.loads(p.stdout)["changes"]
    except (ValueError, KeyError):
        return None
    # Its cosmetic changes change no token: not listed by the oracle.
    return [c["commit"]["sha"] for c in changes
            if c.get("file_path") == path and c["change_type"] != "modified (cosmetic)"]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--rev", default="HEAD")
    ap.add_argument("--n", type=int, default=30)
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    ap.add_argument("--sem")
    ap.add_argument("--name", help="the repository's key in the baseline")
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--update", action="store_true")
    ap.add_argument("-q", action="store_true")
    a = ap.parse_args()
    repo = os.path.abspath(a.repo)
    rev = git(repo, "rev-parse", a.rev).decode().strip()
    tools = {"nanoanalyzer": {"found": 0, "missed": 0, "extra": 0, "secs": [], "first": None}}
    if a.sem:
        tools["sem 0.30.1"] = {"found": 0, "missed": 0, "extra": 0, "secs": [], "first": None}
    items = 0
    diffs = []
    with benchlib.private_store() as pick, benchlib.private_store() as store:
        fns = functions(a.bin, repo, rev, pick, a.n)
        for path, line, name in fns:
            truth = oracle(repo, rev, path, name)
            if truth is None:
                continue
            items += 1
            runs = [("nanoanalyzer", lambda: ours(a.bin, repo, rev, path, line, store))]
            if a.sem:
                runs.append(("sem 0.30.1", lambda: sems(a.sem, repo, path, name)))
            for tool, call in runs:
                start = time.monotonic()
                got = call()
                secs = time.monotonic() - start
                t = tools[tool]
                t["first"] = secs if t["first"] is None else t["first"]
                t["secs"].append(secs)
                if got is None:
                    t["missed"] += len(truth)
                    diffs.append(f"{tool} {path}:{line} {name}: no answer")
                    continue
                t["found"] += len(set(truth) & set(got))
                for c in truth:
                    if c not in got:
                        t["missed"] += 1
                        diffs.append(f"{tool} {path}:{line} {name}: missed {c[:10]}")
                for c in got:
                    if c not in truth:
                        t["extra"] += 1
                        diffs.append(f"{tool} {path}:{line} {name}: extra {c[:10]}")
    print(f"{items} functions of {os.path.basename(repo)} at {rev[:10]}\n")
    print("| Tool | Commits (oracle) | Found | Missed | Extra | Recall | Precision | "
          "First call ms | Median call ms |")
    print("| --- |" + " --- |" * 8)
    truth_total = None
    for tool, t in tools.items():
        total = t["found"] + t["missed"]
        truth_total = truth_total or total
        secs = sorted(t["secs"])
        median = secs[len(secs) // 2] * 1000 if secs else 0
        print(f"| {tool} | {total} | {t['found']} | {t['missed']} | {t['extra']} | "
              f"{benchlib.ratio(t['found'], total):.3f} | "
              f"{benchlib.ratio(t['found'], t['found'] + t['extra']):.3f} | "
              f"{(t['first'] or 0) * 1000:.0f} | {median:.0f} |")
    if not a.q:
        print()
        for d in diffs:
            print(d)
    if not (a.check or a.update):
        return
    key = a.name or os.path.basename(repo)
    got = {"items": items, **{k: tools["nanoanalyzer"][k] for k in ("found", "missed", "extra")}}
    base = benchlib.load_baseline(BASELINE) or {}
    if a.update:
        base[key] = got
        benchlib.save_baseline(BASELINE, base)
        return
    if base.get(key) != got:
        sys.exit(f"history scores of {key} differ from baseline.json: {base.get(key)} -> {got}")
    print(f"check: {key} same as baseline.json")


if __name__ == "__main__":
    main()
