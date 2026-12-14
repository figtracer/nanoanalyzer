#!/usr/bin/env python3
"""Builds the task lists of the agent eval from merged commits. Every rule below is fixed before
any run and reads only git, GitHub and the syn oracle of bench/compare (not nanoanalyzer).

Truth of a localization is the items the commit changed, from the oracle: items that exist at
the parent and changed in signature or body, or were removed or moved, outside test code.
Items that the commit added are kept apart: they cannot be named at the parent.

usage:
  tasks.py loc   --repo RETH_GIT --ref REF --oracle BIN [--scan N] [--take N]   v1, reth PRs
  tasks.py fix   --repo GIT --ref REF --oracle BIN                              v1 candidates
  tasks.py issue --repo GIT --slug O/R --ref REF --oracle BIN [--take N]        v2 (b)
  tasks.py sig   --repo GIT --slug O/R --ref REF --oracle BIN [--take N]        v2 (a)
  tasks.py tests --repo GIT --name R --mutants TSV                              v2 (c)

v2 (a) signature changes: a non-test function whose signature changed and whose name has more
than 4 characters (shorter names such as `new` or `poll` match too many bodies), and at least
MIN_CALLERS other non-test items whose body changed and names it (the callers the commit
updated), in at least 2 files; at most MAX_ITEMS changed items in all. Truth: the function and
those callers. The commit leaves Cargo.lock as it is: the agents build offline. The check
covers the packages that the commit changed (`packages`), with all targets, and all features
or `full` where a package has it (tokio's other features need `--cfg tokio_unstable`).
`harness.py selfcheck` then drops a task whose parent or commit does not build here
(ripgrep-8ac66a9e: its manifest patches `regex` to a path on the author's machine;
ripgrep-efd9cfb2, from 2019: `encoding_rs` 0.8.28 sets RUSTC_BOOTSTRAP, which cargo now refuses).
v2 (b) issue text that does not name the code: a commit that closes an issue (`Fixes #N` in
the message, or the PR's closing issues), 1 to 15 truth items, no more added than changed,
an issue text of at least 80 characters, and no truth item named in the issue: no leaf or
container name that has `_`, a capital letter or 6 characters or more appears in it as a
whole word. Shorter lowercase names (`new`, `run`, `poll`) are English words and do not count.
v2 (c) tests to run: mutants of bench/mcp/mutants.tsv (a panic put first in a function; the
truth is the tests that then failed) with 2 to 60 failing tests, so a list can name them.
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


MIN_CALLERS = 5
MAX_ITEMS = 40
ISSUE_REF = re.compile(r"\b(?:fix(?:es|ed)?|close[sd]?|resolve[sd]?)\s+#(\d+)", re.I)


def first_parent_log(repo, ref, scan):
    """`(sha, parent, subject, message)` of the newest first-parent commits with one parent."""
    out = subprocess.run(["git", "-C", repo, "log", "--first-parent", f"-{scan}",
                          "--format=%H%x09%P%x09%s%x09%B%x00", ref], capture_output=True,
                         text=True, check=True).stdout
    for entry in out.split("\0"):
        entry = entry.strip("\n")
        if not entry:
            continue
        sha, parents, subject, msg = (entry.split("\t", 3) + [""])[:4]
        if len(parents.split()) == 1:
            yield sha, parents, subject, msg


def pr_text(slug, subject, msg):
    """The PR's number, title, body and closing issues when the subject ends with `(#N)`, else
    the commit message."""
    m = re.search(r"\(#(\d+)\)$", subject)
    pr = m and gh_json(["pr", "view", m.group(1), "-R", slug, "--json",
                        "title,body,closingIssuesReferences"])
    if pr:
        return int(m.group(1)), pr["title"], pr["body"] or "", [
            r["number"] for r in pr.get("closingIssuesReferences") or []]
    body = msg.split("\n", 1)[1].strip() if "\n" in msg else ""
    return None, subject, body, []


def names_code(text, truth):
    """Whether the text names a truth item: a leaf or container name with `_`, a capital or 6
    or more characters, as a whole word."""
    for t in truth:
        for name in re.findall(r"[A-Za-z_][A-Za-z0-9_]*", t["name"]):
            if ("_" in name or name != name.lower() or len(name) >= 6) and re.search(
                    r"(?<![A-Za-z0-9_])" + re.escape(name) + r"(?![A-Za-z0-9_])", text):
                return True
    return False


def issue(args):
    """v2 (b): localization from an issue that does not name the code."""
    tasks = []
    for sha, parent, subject, msg in first_parent_log(args.repo, args.ref, args.scan):
        rec = oracle.oracle_commit(args.oracle, args.repo, sha)
        if rec["errors"]:
            continue
        find, added = truth_of(rec)
        if not 1 <= len(find) <= 15 or len(added) > len(find):
            continue
        pr, _, _, closing = pr_text(args.slug, subject, msg)
        numbers = list(dict.fromkeys(closing + [int(n) for n in ISSUE_REF.findall(msg)]))
        issues = []
        for n in numbers:
            iss = gh_json(["issue", "view", str(n), "-R", args.slug, "--json", "title,body,url"])
            if iss and "/issues/" in iss["url"]:
                issues.append(dict(number=n, title=iss["title"], body=iss["body"] or ""))
        text = "\n\n".join(f"# {i['title']}\n\n{i['body']}" for i in issues)
        if not issues or len(text) < 80 or names_code(text, find):
            continue
        tasks.append(dict(id=f"{args.name}-{sha[:8]}", repo=args.name, base=parent, commit=sha,
                          pr=pr, kind="issue", text=text, issues=[i["number"] for i in issues],
                          truth=find, added=added))
        print(f"{tasks[-1]['id']}  find {len(find):2}  added {len(added):2}  {subject[:70]}",
              file=sys.stderr)
        if len(tasks) == args.take:
            break
    json.dump(dict(tasks=tasks), sys.stdout, indent=1, sort_keys=True)
    print()


def sig(args):
    """v2 (a): a signature change with the callers it updated."""
    tasks = []
    word = lambda n: re.compile(r"(?<![A-Za-z0-9_])" + re.escape(n) + r"(?![A-Za-z0-9_])")  # noqa: E731
    for sha, parent, subject, msg in first_parent_log(args.repo, args.ref, args.scan):
        rec = oracle.oracle_commit(args.oracle, args.repo, sha, keep_text=True)
        if rec["errors"]:
            continue
        items = [e for e in rec["items"] if not is_test(e)]
        if not items or len(items) > MAX_ITEMS:
            continue
        if "Cargo.lock" in changed_files(args.repo, sha):
            continue
        best = None
        for f in items:
            if f["op"] != "~" or f["kind"] != "fn" or "signature" not in f["changes"] or f["cfg"]:
                continue
            leaf = strip_generics(f["name"]).split("::")[-1]
            if len(leaf) <= 4:
                continue
            callers = [e for e in items if e is not f and e["op"] == "~" and "body" in e["changes"]
                       and word(leaf).search(e.get("raw") or "")]
            if len(callers) >= MIN_CALLERS and len({e["file"] for e in callers}) >= 2 and (
                    best is None or len(callers) > len(best[1])):
                best = (f, callers)
        if best is None:
            continue
        pr, title, body, _ = pr_text(args.slug, subject, msg)
        f, callers = best
        truth = [dict(file=e["file"], name=strip_generics(e["name"]), kind=e["kind"])
                 for e in [f] + callers]
        tasks.append(dict(id=f"{args.name}-{sha[:8]}", repo=args.name, base=parent, commit=sha,
                          pr=pr, kind="sig", title=title, body=body,
                          target=strip_generics(f["name"]), truth=truth,
                          **dict(zip(("packages", "features"),
                                     packages(args.repo, sha, changed_files(args.repo, sha))))))
        print(f"{tasks[-1]['id']}  {f['name']}  callers {len(callers)} in "
              f"{len({e['file'] for e in callers})} files  {subject[:60]}", file=sys.stderr)
        if len(tasks) == args.take:
            break
    json.dump(dict(tasks=tasks), sys.stdout, indent=1, sort_keys=True)
    print()


def packages(repo, sha, files):
    """The directories of the packages that hold the changed `.rs` files at `sha` (the nearest
    Cargo.toml with a `[package]`), and the features to check them with: `full` when one of
    them has a `full` feature, else every feature."""
    dirs, full = [], False
    for f in files:
        if not f.endswith(".rs"):
            continue
        d = os.path.dirname(f)
        while True:
            p = subprocess.run(["git", "-C", repo, "show", f"{sha}:{os.path.join(d, 'Cargo.toml')}"],
                               capture_output=True, text=True)
            if p.returncode == 0 and re.search(r"^\[package\]", p.stdout, re.M):
                dirs.append(d)
                full |= bool(re.search(r"^full\s*=", p.stdout, re.M))
                break
            if not d:
                break
            d = os.path.dirname(d)
    return sorted(set(dirs)), "full" if full else None


def tests_tasks(args):
    """v2 (c): the tests that a mutant fails, from bench/mcp/mutants.tsv."""
    sys.path.insert(0, os.path.join(os.path.dirname(HERE), "impact"))
    import mutate  # noqa: E402
    import tempfile
    tasks = []
    for line in open(args.mutants):
        if line.startswith("#") or not line.strip():
            continue
        repo, commit, path, fn, at, failing = line.rstrip("\n").split("\t")
        failing = failing.split(",")
        if repo != args.name or not 2 <= len(failing) <= 60:
            continue
        with tempfile.TemporaryDirectory(prefix="eval-tests-") as d:
            # A shared clone: nothing is written to the mirror.
            subprocess.run(["git", "clone", "-q", "--shared", "--no-checkout", args.repo, d],
                           check=True, capture_output=True)
            subprocess.run(["git", "-C", d, "checkout", "-q", commit], check=True,
                           capture_output=True)
            if mutate.mutate(d, path, int(at), fn, "panic") != "panic":
                continue
            diff = subprocess.run(["git", "-C", d, "diff"], capture_output=True, text=True,
                                  check=True).stdout
        tasks.append(dict(id=f"{repo}-{commit[:8]}-{fn}", repo=repo, base=commit, kind="tests",
                          path=path, fn=fn, line=int(at), diff=diff, truth_tests=failing))
        print(f"{tasks[-1]['id']}  failing {len(failing)}", file=sys.stderr)
    json.dump(dict(tasks=tasks), sys.stdout, indent=1, sort_keys=True)
    print()


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("loc", "fix", "issue", "sig"):
        p = sub.add_parser(name)
        p.add_argument("--repo", required=True)
        p.add_argument("--ref", required=True)
        p.add_argument("--oracle", required=True)
        p.add_argument("--scan", type=int, default=400)
        p.add_argument("--take", type=int, default=30)
        if name in ("issue", "sig"):
            p.add_argument("--slug", required=True)
            p.add_argument("--name", required=True)
    p = sub.add_parser("tests")
    p.add_argument("--repo", required=True)
    p.add_argument("--name", required=True)
    p.add_argument("--mutants", required=True)
    args = ap.parse_args()
    {"loc": loc, "fix": fix_candidates, "issue": issue, "sig": sig, "tests": tests_tasks}[args.cmd](args)


if __name__ == "__main__":
    main()
