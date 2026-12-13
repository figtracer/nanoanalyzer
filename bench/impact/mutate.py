#!/usr/bin/env python3
"""Safety and precision of `tests` over a repository's history, with its real test suite.

For each commit C (first parent P) of the newest that change .rs files:

1. History: run the suite at P and at C. Every test whose result differs, and every new test
   that fails at C, must be selected by `tests P..C`.
2. Mutants: in up to --mutants functions that C changed, put a panic (or a constant off by
   one) in the working tree. Every test that the mutant makes fail must be selected by
   `tests C` (C against the working tree).

A test is selected when `cargo nextest list -E <filter>` matches it, with the filter that
`tests` prints, or, for a documentation test, when a printed `cargo test --doc` command's
filter is in its name. The suite is `cargo nextest run --workspace` and
`cargo test --workspace --doc`. Python 3 standard library only.

Writes one JSON line per check to --out, and a summary to stdout.
"""

import argparse
import json
import os
import random
import re
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from benchlib import run  # noqa: E402

BUILD_DEADLINE = 3600
MUTANT = 'panic!("nanoanalyzer mutant");'


def sh(cmd, repo, env=None, deadline=BUILD_DEADLINE):
    return run(cmd, cwd=repo, env=env, deadline=deadline)


def git(repo, *args):
    p = sh(["git", *args], repo, deadline=600)
    if p.returncode != 0:
        sys.exit(f"git {' '.join(args)}: {p.stderr.decode(errors='replace')}")
    return p.stdout.decode().strip()


def commits(repo, rev, n, skip):
    """The newest first-parent, non-merge commits up to `rev` that change .rs files."""
    out = git(repo, "log", "--first-parent", "--no-merges", "--format=%H", f"-n{n + skip}",
              rev, "--", "*.rs")
    return out.split()[skip:]


def lib_packages(repo):
    """Library crate name -> package name, from `cargo metadata`."""
    p = sh(["cargo", "metadata", "--no-deps", "--format-version", "1"], repo)
    if p.returncode != 0:
        return {}
    out = {}
    for pkg in json.loads(p.stdout)["packages"]:
        for t in pkg["targets"]:
            if set(t["kind"]) & {"lib", "proc-macro", "rlib", "dylib", "cdylib", "staticlib"}:
                out[t["name"].replace("-", "_")] = pkg["name"]
    return out


def nextest_results(repo, env):
    """`{binary-id$name: passed}` of a full nextest run, its seconds, and whether it built."""
    env = dict(env, NEXTEST_EXPERIMENTAL_LIBTEST_JSON="1")
    t = time.monotonic()
    p = sh(["cargo", "nextest", "run", "--workspace", "--no-fail-fast", "--no-tests=pass",
            "--message-format", "libtest-json"], repo, env)
    secs = time.monotonic() - t
    out = {}
    for line in p.stdout.decode(errors="replace").splitlines():
        try:
            ev = json.loads(line)
        except json.JSONDecodeError:
            continue
        if ev.get("type") == "test" and ev.get("event") in ("ok", "failed"):
            out[ev["name"]] = ev["event"] == "ok"
    built = bool(out) or p.returncode == 0
    return out, secs, built


DOC_SUITE = re.compile(r"^\s*Doc-tests (\S+)")
DOC_TEST = re.compile(r"^test (.+) \.\.\. (ok|FAILED)")


def doc_results(repo, env, cmd=None):
    """`{crate$name: passed}` of `cargo test --doc`, and its seconds."""
    cmd = cmd or ["cargo", "test", "--workspace", "--doc", "--no-fail-fast"]
    t = time.monotonic()
    p = sh(cmd, repo, env)
    secs = time.monotonic() - t
    out, crate = {}, None
    for line in p.stdout.decode(errors="replace").splitlines():
        if m := DOC_SUITE.match(line):
            crate = m.group(1)
        elif (m := DOC_TEST.match(line)) and crate:
            # `src/lib.rs - a (line 3) - compile fail` and the like: the name up to the line.
            out[f"{crate}${m.group(1)}"] = m.group(2) == "ok"
    return out, secs


def suite(repo, env):
    tests, secs, built = nextest_results(repo, env)
    docs, doc_secs = doc_results(repo, env)
    return {"tests": tests, "docs": docs, "secs": secs + doc_secs, "built": built}


def selection(binary, repo, store, args):
    env = dict(os.environ, NANOANALYZER_STORE=store)
    t = time.monotonic()
    p = run([binary, "-C", repo, "--format", "json", "tests", *args], env=env, deadline=600)
    secs = time.monotonic() - t
    if p.returncode != 0:
        sys.exit(f"tests {' '.join(args)}: {p.stderr.decode(errors='replace')}")
    sel = json.loads(p.stdout)
    sel["secs"] = secs
    return sel


def listed(repo, env, expr):
    """The nextest tests that `expr` matches, and all of them."""
    p = sh(["cargo", "nextest", "list", "--workspace", "-E", expr, "--message-format", "json"],
           repo, env)
    if p.returncode != 0:
        sys.exit(f"nextest list -E {expr}: {p.stderr.decode(errors='replace')[-3000:]}")
    data = json.loads(p.stdout)
    selected, every = set(), set()
    for bid, s in data["rust-suites"].items():
        for name, case in s["testcases"].items():
            every.add(f"{bid}${name}")
            if case["filter-match"]["status"] == "matches":
                selected.add(f"{bid}${name}")
    return selected, every


def doc_selected(sel, libs, test):
    """Whether a documentation test `crate$name` is selected."""
    if sel["all"]:
        return True
    crate, name = test.split("$", 1)
    package = libs.get(crate)
    if any(w["package"] == package for w in sel["whole"]):
        return True
    for t in sel["tests"]:
        if t["package"] == package and t["target"] == "doc":
            if t["select"] == "all" or t["name"] == "" or t["name"] in name:
                return True
    return False


def check(sel, repo, env, libs, failing):
    """The tests of `failing` that the selection misses, and the selected nextest tests."""
    selected, every = listed(repo, env, sel["nextest"])
    missed = []
    for t in sorted(failing):
        is_doc = t not in every
        ok = doc_selected(sel, libs, t) if is_doc else t in selected
        if not ok:
            missed.append(t)
    return missed, selected, every


def changed_fns(binary, repo, store, parent, commit):
    """`(path, line, name)` of the functions whose body `commit` adds or changes."""
    env = dict(os.environ, NANOANALYZER_STORE=store)
    p = run([binary, "-C", repo, "--format", "json", "item-diff", parent, commit], env=env)
    if p.returncode != 0:
        return []
    out = []
    for f in json.loads(p.stdout)["files"]:
        for c in f["changes"]:
            body = c["op"] == "+" or "body" in c.get("changed", [])
            if c["kind"] == "fn" and body and not c["generated"] and f["status"] != "removed":
                if "const fn" not in c.get("signature", ""):
                    out.append((f["path"], c["line"], c["name"]))
    return out


def mutate(repo, path, line, name, kind):
    """Puts a mutant into the body of `fn name` at `line`. Returns its text, or None."""
    full = os.path.join(repo, path)
    with open(full) as f:
        text = f.read()
    starts = [0]
    for ln in text.splitlines(keepends=True):
        starts.append(starts[-1] + len(ln))
    at = starts[line - 1] if line - 1 < len(starts) else len(text)
    m = re.compile(r"\bfn\s+(r#)?" + re.escape(name) + r"\b").search(text, at)
    if not m:
        return None
    depth, i = 0, m.end()
    while i < len(text):
        c = text[i]
        if c in "([":
            depth += 1
        elif c in ")]":
            depth -= 1
        elif c == ";" and depth == 0:
            return None
        elif c == "{" and depth == 0:
            break
        i += 1
    else:
        return None
    body = i + 1
    if kind == "constant":
        end = matching_brace(text, i)
        lit = re.compile(r"(?<![\w.])(\d+)(?![\w.])").search(text, body, end)
        if not lit:
            return None
        new = str(int(lit.group(1)) + 1)
        text = text[:lit.start()] + new + text[lit.end():]
        what = f"{lit.group(1)} -> {new}"
    else:
        text = text[:body] + MUTANT + text[body:]
        what = "panic"
    with open(full, "w") as f:
        f.write(text)
    return what


def matching_brace(text, i):
    depth = 0
    for j in range(i, len(text)):
        if text[j] == "{":
            depth += 1
        elif text[j] == "}":
            depth -= 1
            if depth == 0:
                return j
    return len(text)


def selected_secs(sel, repo, env, full):
    """The seconds of a run of the selection: nextest with the filter, then the doc tests of
    the printed commands. A selection of everything takes the full suite's time."""
    if sel["all"]:
        return full
    t = time.monotonic()
    sh(["cargo", "nextest", "run", "--workspace", "--no-fail-fast", "--no-tests=pass",
        "-E", sel["nextest"]], repo, env)
    for c in sel["cargo"]:
        whole = c.startswith("cargo test -p ") and len(c.split()) == 4
        if " --doc" in c or whole:
            cmd = c.split() + ([] if " --doc" in c else ["--doc"])
            # `cargo test -p k --doc -- 'a' 'b'`: the filters are quoted for a shell.
            cmd = [w.strip("'") for w in cmd]
            sh(cmd, repo, env)
    return time.monotonic() - t


def failing_now(before, after):
    """Tests that pass before and fail after, or fail after and did not exist before."""
    out = set()
    for kind in ("tests", "docs"):
        for t, ok in after[kind].items():
            if not ok and before[kind].get(t, False):
                out.add(t)
            if not ok and t not in before[kind]:
                out.add(t)
    return out


def flipped(before, after):
    """Tests whose result differs, and new tests that fail."""
    out = set()
    for kind in ("tests", "docs"):
        for t, ok in after[kind].items():
            if t in before[kind] and before[kind][t] != ok:
                out.add(t)
            if t not in before[kind] and not ok:
                out.add(t)
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--repo", required=True)
    ap.add_argument("--bin", required=True)
    ap.add_argument("--store", required=True)
    ap.add_argument("--rev", default="HEAD", help="the newest commit to look at")
    ap.add_argument("--commits", type=int, default=10)
    ap.add_argument("--skip", type=int, default=0, help="newest commits to leave out")
    ap.add_argument("--mutants", type=int, default=2, help="per commit")
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    env = dict(os.environ, RUSTFLAGS="--cap-lints=warn", CARGO_TERM_COLOR="never")
    rng = random.Random(a.seed)
    out = open(a.out, "a")
    totals = {"history": 0, "mutants": 0, "failing": 0, "missed": 0}

    def emit(row):
        out.write(json.dumps(row) + "\n")
        out.flush()
        print(json.dumps({k: v for k, v in row.items() if k != "missed_tests"}), flush=True)
        if row.get("missed_tests"):
            print("  MISSED:", row["missed_tests"], flush=True)

    for commit in commits(a.repo, a.rev, a.commits, a.skip):
        parent = git(a.repo, "rev-parse", f"{commit}^")
        git(a.repo, "checkout", "-q", "--force", parent)
        before = suite(a.repo, env)
        git(a.repo, "checkout", "-q", "--force", commit)
        after = suite(a.repo, env)
        libs = lib_packages(a.repo)
        if not (before["built"] and after["built"]):
            emit({"commit": commit, "check": "history", "skipped": "does not build"})
            continue
        sel = selection(a.bin, a.repo, a.store, [parent, commit])
        changed = flipped(before, after)
        missed, selected, every = check(sel, a.repo, env, libs, changed)
        docs_all = set(after["docs"])
        docs_sel = {t for t in docs_all if doc_selected(sel, libs, t)}
        sel_secs = selected_secs(sel, a.repo, env, after["secs"])
        totals["history"] += 1
        totals["failing"] += len(changed)
        totals["missed"] += len(missed)
        emit({
            "commit": commit, "check": "history", "flipped": len(changed),
            "missed": len(missed), "missed_tests": missed,
            "tests": len(every) + len(docs_all), "selected": len(selected) + len(docs_sel),
            "whole": [w["package"] for w in sel["whole"]], "all": sel["all"],
            "suite_secs": round(after["secs"], 1), "selected_secs": round(sel_secs, 1),
            "tests_secs": round(sel["secs"], 2),
        })
        fns = changed_fns(a.bin, a.repo, a.store, parent, commit)
        rng.shuffle(fns)
        done = 0
        for path, line, name in fns:
            if done >= a.mutants:
                break
            kind = "constant" if done % 2 else "panic"
            what = mutate(a.repo, path, line, name, kind) or (
                kind == "constant" and mutate(a.repo, path, line, name, "panic"))
            if not what:
                continue
            mutant = suite(a.repo, env)
            if not mutant["built"]:
                git(a.repo, "checkout", "-q", "--force", commit)
                continue
            done += 1
            sel = selection(a.bin, a.repo, a.store, [commit])
            failing = failing_now(after, mutant)
            missed, selected, every = check(sel, a.repo, env, libs, failing)
            git(a.repo, "checkout", "-q", "--force", commit)
            totals["mutants"] += 1
            totals["failing"] += len(failing)
            totals["missed"] += len(missed)
            emit({
                "commit": commit, "check": "mutant", "path": path, "fn": name, "line": line,
                "mutant": what, "failing": len(failing), "missed": len(missed),
                "missed_tests": missed, "tests": len(every) + len(after["docs"]),
                "selected": len(selected), "whole": [w["package"] for w in sel["whole"]],
                "all": sel["all"],
            })
    print("TOTAL", json.dumps(totals))
    # A missed test fails the run.
    sys.exit(1 if totals["missed"] else 0)


if __name__ == "__main__":
    main()
