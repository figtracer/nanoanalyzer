#!/usr/bin/env python3
"""Builds the localization task list (loc-tasks.json) from merged reth PRs.

Truth is the items each PR changed, from the syn oracle of bench/compare (not nanoanalyzer):
items that exist at the parent and changed in signature or body, or were removed or moved,
outside test code. Items that the PR added are kept apart: they cannot be named at the parent.

usage: tasks.py loc --repo RETH_GIT --ref REF --oracle BIN [--scan N] [--take N]
"""

import argparse
import json
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "compare"))
sys.path.insert(0, os.path.dirname(HERE))
import oracle  # noqa: E402
from names import strip_generics  # noqa: E402

KINDS = {"fn", "struct", "enum", "trait", "const", "static", "type", "union", "macro"}
TEST_PATH = re.compile(r"(^|/)(tests?|testing|benches|examples|test_utils?)(/|\.rs$)|(^|/)[^/]*tests?\.rs$")


def is_test(e):
    if TEST_PATH.search(e["file"]):
        return True
    segs = [s.strip() for s in strip_generics(e["name"]).split("::")]
    return any(s in ("tests", "test", "test_utils") or s.startswith("test_") for s in segs)


def truth_of(rec):
    """`(items to find, items added)` of one oracle record, without test code."""
    find, added = [], []
    for e in rec["items"]:
        if e["kind"] not in KINDS or is_test(e):
            continue
        item = dict(file=e.get("from_file", e["file"]) if e["op"] == ">" else e["file"],
                    name=strip_generics(e["name"]), kind=e["kind"])
        if e["op"] == "+":
            added.append(item)
        elif e["op"] == "-" or e["op"] == ">" or set(e["changes"]) & {"signature", "body"}:
            find.append(dict(item, op=e["op"]))
    dedup = lambda xs: list({(x["file"], x["name"]): x for x in xs}.values())  # noqa: E731
    return dedup(find), dedup(added)


def gh_json(args):
    p = subprocess.run(["timeout", "-s", "KILL", "60", "gh", *args], capture_output=True, text=True)
    return json.loads(p.stdout) if p.returncode == 0 and p.stdout.strip() else None


def loc(args):
    log = subprocess.run(["git", "-C", args.repo, "log", "--first-parent", f"-{args.scan}",
                          "--format=%H%x09%P%x09%s", args.ref], capture_output=True, text=True,
                         check=True).stdout
    tasks = []
    for line in log.splitlines():
        sha, parents, subject = line.split("\t", 2)
        m = re.search(r"\(#(\d+)\)$", subject)
        if not m or len(parents.split()) != 1 or not re.match(r"(fix|perf|feat|refactor)", subject):
            continue
        rec = oracle.oracle_commit(args.oracle, args.repo, sha)
        if rec["errors"]:
            continue
        find, added = truth_of(rec)
        if not 2 <= len(find) <= 15 or len(added) > len(find):
            continue
        pr = gh_json(["pr", "view", m.group(1), "-R", "paradigmxyz/reth", "--json",
                      "title,body,closingIssuesReferences"])
        if pr is None:
            continue
        issues = []
        for ref in pr.get("closingIssuesReferences") or []:
            iss = gh_json(["issue", "view", str(ref["number"]), "-R", "paradigmxyz/reth", "--json",
                           "title,body"])
            if iss:
                issues.append(iss)
        tasks.append(dict(id=f"reth-{m.group(1)}", repo="reth", base=parents, commit=sha,
                          pr=int(m.group(1)), title=pr["title"], body=pr["body"] or "",
                          issues=issues, truth=find, added=added))
        print(f"{tasks[-1]['id']}  find {len(find):2}  added {len(added):2}  {subject[:70]}",
              file=sys.stderr)
        if len(tasks) == args.take:
            break
    json.dump(dict(tasks=tasks), sys.stdout, indent=1, sort_keys=True)
    print()


def changed_files(repo, sha):
    out = subprocess.run(["git", "-C", repo, "diff-tree", "-r", "--no-commit-id", "--name-only",
                          f"{sha}^", sha], capture_output=True, text=True, check=True).stdout
    return out.split()


def fix_candidates(args):
    """Bug fixes whose test changes are whole test files, so the test part can be split off.
    Prints one JSON object per candidate; `verify` in harness.py keeps those whose tests fail
    at the parent."""
    log = subprocess.run(["git", "-C", args.repo, "log", "--first-parent", f"-{args.scan}",
                          "--format=%H%x09%P%x09%s%x09%b%x00", args.ref], capture_output=True,
                         text=True, check=True).stdout
    for entry in log.split("\0"):
        entry = entry.strip("\n")
        if not entry:
            continue
        sha, parents, subject, body = (entry.split("\t", 3) + [""])[:4]
        text = subject + "\n" + body
        if len(parents.split()) != 1 or not re.search(r"\bfix|\bbug|Fixes #|Closes #", text, re.I):
            continue
        files = changed_files(args.repo, sha)
        rs = [f for f in files if f.endswith(".rs")]
        tests = [f for f in rs if TEST_PATH.search(f)]
        src = [f for f in rs if not TEST_PATH.search(f)]
        if not tests or not src:
            continue
        rec = oracle.oracle_commit(args.oracle, args.repo, sha)
        if rec["errors"] or any(is_test(e) for e in rec["items"] if e["file"] in src):
            continue
        find, added = truth_of(rec)
        issues = [int(n) for n in re.findall(r"(?:Fixes|Closes|Fix|Close|Resolves)\s+#(\d+)", text, re.I)]
        pr = re.search(r"\(#(\d+)\)$", subject)
        print(json.dumps(dict(sha=sha, base=parents, subject=subject, test_files=tests, src_files=src,
                              issues=issues, pr=int(pr.group(1)) if pr else None,
                              n_find=len(find), n_added=len(added))))


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("loc", "fix"):
        p = sub.add_parser(name)
        p.add_argument("--repo", required=True)
        p.add_argument("--ref", required=True)
        p.add_argument("--oracle", required=True)
        p.add_argument("--scan", type=int, default=400)
        p.add_argument("--take", type=int, default=30)
    args = ap.parse_args()
    (loc if args.cmd == "loc" else fix_candidates)(args)


if __name__ == "__main__":
    main()
