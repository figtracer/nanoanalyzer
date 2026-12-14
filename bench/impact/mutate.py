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
`cargo test --workspace --doc`. A nextest test counts only if its result repeats: it is run
twice more on each side, and one that changes its result is flaky and left out. A missed
test must also repeat its result twice when it runs by itself; one that fails only next to
other tests is flaky too.

With --coverage DIR, the per-test coverage of the suite is taken first at each commit's
parent (`bench/coverage/suite.py`, one row per revision), and each check runs `tests` again
with `--coverage`: at the parent for history; for mutants at C if C is the parent of another
commit, else at the parent. History is also checked with the coverage of up to four older
parents (`stale`), to see how the gain decays with the commits since the coverage. A test
missed by any of these selections counts.

Writes one JSON line per check to --out, and a summary to stdout. Exits 1 if a test is
missed. Python 3 standard library only.
"""

import argparse
import importlib.util
import json
import os
import random
import re
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from benchlib import run  # noqa: E402

BUILD_DEADLINE = 3600
MUTANT = 'panic!("nanoanalyzer mutant");'
REPEATS = 2
# A test that runs longer is stopped and counts as failed, so that a mutant that makes a test
# wait forever cannot stall a run.
TIMEOUT = """[profile.default]
slow-timeout = { period = "30s", terminate-after = 2 }
"""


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


def nextest(repo, env, expr=None):
    """`{package::binary$name: passed}` of a nextest run, its seconds, and whether it built.
    Names are as nextest's libtest JSON gives them."""
    env = dict(env, NEXTEST_EXPERIMENTAL_LIBTEST_JSON="1")
    cmd = ["cargo", "nextest", "run", "--workspace", "--no-fail-fast", "--no-tests=pass",
           "--message-format", "libtest-json", "--tool-config-file", f"mutate:{timeout_config()}"]
    if expr:
        cmd += ["-E", expr]
    t = time.monotonic()
    p = sh(cmd, repo, env)
    secs = time.monotonic() - t
    out = {}
    for line in p.stdout.decode(errors="replace").splitlines():
        try:
            ev = json.loads(line)
        except json.JSONDecodeError:
            continue
        if ev.get("type") == "test" and ev.get("event") in ("ok", "failed", "timeout"):
            out[ev["name"]] = ev["event"] == "ok"
    return out, secs, bool(out) or p.returncode == 0


def timeout_config(made=[]):
    """The path of a nextest config with TIMEOUT, written once outside the repository."""
    if not made:
        f = tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False)
        f.write(TIMEOUT)
        f.close()
        made.append(f.name)
    return made[0]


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
            out[f"{crate}${m.group(1)}"] = m.group(2) == "ok"
    return out, secs


def suite(repo, env):
    tests, secs, built = nextest(repo, env)
    docs, doc_secs = doc_results(repo, env)
    return {"tests": tests, "docs": docs, "secs": secs + doc_secs, "built": built}


def only(names):
    """A nextest filter for exactly these tests."""
    terms = []
    for n in sorted(names):
        binary, test = n.split("$", 1)
        package, name = binary.split("::", 1)
        terms.append(f"(package(={package}) & binary(={name}) & test(={test}))")
    return " | ".join(terms)


def steady(repo, env, results):
    """The tests of `{name: passed}` that give the same result in REPEATS more runs."""
    keep = set(results)
    for _ in range(REPEATS):
        if not keep:
            break
        again, _, _ = nextest(repo, env, only(keep))
        keep = {t for t in keep if again.get(t) == results[t]}
    return keep


def alone(repo, env, results):
    """The tests of `{name: passed}` that give that result in REPEATS runs of each test by
    itself: a test that fails only next to others, such as one that shares a temporary
    directory, is flaky."""
    keep = set()
    for t, want in results.items():
        runs = (nextest(repo, env, only([t]))[0].get(t) for _ in range(REPEATS))
        if all(r == want for r in runs):
            keep.add(t)
    return keep


def load_suite():
    """bench/coverage/suite.py as a module."""
    path = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
                        "coverage", "suite.py")
    spec = importlib.util.spec_from_file_location("suite", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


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
    """The nextest tests that `expr` matches, named as in `nextest`."""
    p = sh(["cargo", "nextest", "list", "--workspace", "-E", expr, "--message-format", "json"],
           repo, env)
    if p.returncode != 0:
        err = p.stderr.decode(errors="replace")[:6000]
        sys.exit(f"nextest list -E {expr}: {err}")
    out = set()
    for bid, s in json.loads(p.stdout)["rust-suites"].items():
        binary = f"{bid.split('::')[0]}::{s['binary-name']}"
        for name, case in s["testcases"].items():
            if case["filter-match"]["status"] == "matches":
                out.add(f"{binary}${name}")
    return out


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


def missed(sel, repo, env, libs, failing, docs):
    """The tests of `failing` that the selection misses, and the nextest tests it selects."""
    selected = listed(repo, env, sel["nextest"])
    out = []
    for t in sorted(failing):
        ok = doc_selected(sel, libs, t) if t in docs else t in selected
        if not ok:
            out.append(t)
    return out, selected


def selected_secs(sel, repo, env, full):
    """The seconds of a run of the selection: nextest with the filter, then the doc tests of
    the printed commands. A selection of everything takes the full suite's time."""
    if sel["all"]:
        return full
    _, secs, _ = nextest(repo, env, sel["nextest"])
    for c in sel["cargo"]:
        whole = c.startswith("cargo test -p ") and len(c.split()) == 4
        if " --doc" in c or whole:
            cmd = c.split() + ([] if " --doc" in c else ["--doc"])
            # `cargo test -p k --doc -- 'a' 'b'`: the filters are quoted for a shell.
            _, s = doc_results(repo, env, [w.strip("'") for w in cmd])
            secs += s
    return secs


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


def mutate(repo, path, line, name, kind):
    """Puts a mutant into the body of `fn name` at `line`. Returns what it did, or None."""
    full = os.path.join(repo, path)
    with open(full) as f:
        text = f.read()
    starts = [0]
    for ln in text.splitlines(keepends=True):
        starts.append(starts[-1] + len(ln))
    at = starts[min(line - 1, len(starts) - 1)]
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
    if kind == "constant":
        lit = re.compile(r"(?<![\w.])(\d+)(?![\w.])").search(text, i + 1, matching_brace(text, i))
        if not lit:
            return None
        new = str(int(lit.group(1)) + 1)
        text = text[:lit.start()] + new + text[lit.end():]
        what = f"{lit.group(1)} -> {new}"
    else:
        text = text[:i + 1] + MUTANT + text[i + 1:]
        what = "panic"
    with open(full, "w") as f:
        f.write(text)
    return what


def changed_results(before, after, broke_only):
    """Tests whose result differs between two runs, as `{name: result after}`. A test new
    in `after` counts when it fails. With `broke_only`, only tests that fail after and did
    not fail before."""
    out = {}
    for kind in ("tests", "docs"):
        for t, ok in after[kind].items():
            was = before[kind].get(t)
            if broke_only:
                if not ok and was is not False:
                    out[t] = ok
            elif (was is not None and was != ok) or (was is None and not ok):
                out[t] = ok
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
    ap.add_argument("--base-bin", help="an older binary whose selections are recorded too")
    ap.add_argument("--coverage", help="a work directory: check `tests --coverage` too")
    ap.add_argument("--jobs", type=int, default=os.cpu_count() or 2)
    a = ap.parse_args()
    env = dict(os.environ, RUSTFLAGS="--cap-lints=warn", CARGO_TERM_COLOR="never")
    rng = random.Random(a.seed)
    out = open(a.out, "a")
    totals = {"history": 0, "mutants": 0, "failing": 0, "flaky": 0, "missed": 0}
    if a.coverage:
        totals.update(cov_missed=0, stale_checks=0, stale_missed=0)

    def emit(row):
        out.write(json.dumps(row) + "\n")
        out.flush()
        hidden = ("missed_tests", "failing_tests", "filter")
        shown = {k: v for k, v in row.items() if k not in hidden}
        print(json.dumps(shown), flush=True)
        if row.get("missed_tests"):
            print("  MISSED:", row["missed_tests"], flush=True)
            print("  FILTER:", row["filter"][:2000], flush=True)

    def base(args, docs, sel=None, full=None, cov=None):
        """What --base-bin selects: `base_selected`. With `sel` and `full`, the seconds of
        both selections, `selected_secs` and `base_selected_secs`: each the shorter of two
        runs, in turns, so that neither gains from a warm cache. With `cov` and no
        --base-bin, the same for `sel` and the selection with coverage, `cov_selected_secs`."""
        if not a.base_bin:
            if full is None:
                return {}
            if cov is None:
                return {"selected_secs": round(selected_secs(sel, a.repo, env, full), 1)}
            runs = [selected_secs(s, a.repo, env, full) for s in (sel, cov, sel, cov)]
            return {"selected_secs": round(min(runs[0], runs[2]), 1),
                    "cov_selected_secs": round(min(runs[1], runs[3]), 1)}
        was = selection(a.base_bin, a.repo, a.store + "-base", args)
        listed_tests = listed(a.repo, env, was["nextest"])
        row = {"base_selected": len(listed_tests) + sum(doc_selected(was, libs, t) for t in docs)}
        if full is not None:
            runs = [selected_secs(s, a.repo, env, full) for s in (sel, was, sel, was)]
            row["selected_secs"] = round(min(runs[0], runs[2]), 1)
            row["base_selected_secs"] = round(min(runs[1], runs[3]), 1)
        return row

    def count(row, check):
        totals[check] += 1
        for k in ("failing", "flaky", "missed"):
            totals[k] += row[k]
        if "cov_missed" in row:
            totals["cov_missed"] += row["cov_missed"]
        for st in row.get("stale", []):
            totals["stale_checks"] += 1
            totals["stale_missed"] += st["missed"]
        emit(row)

    def judge(sels, failing, docs, results, before=None, parent=None, commit=None):
        """For each selection of `sels`: the failing tests it misses and the tests it selects.
        A missed nextest test counts only if it gives its result of `results` in runs by
        itself, and with `before`, its result there too, at `parent`. Returns the misses of
        each selection, the tests left out as flaky, and the count selected."""
        found = {k: missed(sel, a.repo, env, libs, failing, docs) for k, sel in sels.items()}
        union = sorted(set().union(*(set(m) for m, _ in found.values())))
        real = alone(a.repo, env, {t: results[t] for t in union if t in results})
        if before is not None:
            git(a.repo, "checkout", "-q", "--force", parent)
            real = alone(a.repo, env, {t: before[t] for t in real if t in before}) | {
                t for t in real if t not in before}
            git(a.repo, "checkout", "-q", "--force", commit)
        flaky = [t for t in union if t in results and t not in real]
        miss = {k: [t for t in m if t not in flaky] for k, (m, _) in found.items()}
        selected = {k: len(chosen) + sum(doc_selected(sels[k], libs, t) for t in docs)
                    for k, (_, chosen) in found.items()}
        return miss, flaky, selected

    def cov_fields(sel, cov, miss, selected):
        if cov is None:
            return {}
        return {"cov_rev": cov[0], "cov_selected": selected["cov"],
                "cov_dropped": sel["coverage"]["dropped"], "cov_tests_secs": round(sel["secs"], 2),
                "cov_missed": len(miss["cov"]), "cov_missed_tests": miss["cov"]}

    picked = commits(a.repo, a.rev, a.commits, a.skip)
    parents = {c: git(a.repo, "rev-parse", f"{c}^") for c in picked}
    # Revisions with per-test coverage, newest first.
    covered = []
    if a.coverage:
        suite_py = load_suite()
        for c in reversed(picked):
            p = parents[c]
            if p in covered:
                continue
            git(a.repo, "checkout", "-q", "--force", p)
            opts = argparse.Namespace(repo=a.repo, rev=p, work=a.coverage, bin=a.bin,
                                      store=a.store, jobs=a.jobs, keep=False)
            try:
                emit({"check": "coverage", **suite_py.collect(opts, env)})
                covered.insert(0, p)
            except SystemExit as e:
                emit({"check": "coverage", "rev": p, "failed": str(e)[-2000:]})

    def cov_select(args, rev):
        sel = selection(a.bin, a.repo, a.store, [*args, "--coverage", rev])
        return rev, sel

    for k, commit in enumerate(picked):
        parent = parents[commit]
        git(a.repo, "checkout", "-q", "--force", parent)
        before = suite(a.repo, env)
        git(a.repo, "checkout", "-q", "--force", commit)
        after = suite(a.repo, env)
        if not (before["built"] and after["built"]):
            emit({"commit": commit, "check": "history", "skipped": "does not build"})
            continue
        libs = lib_packages(a.repo)
        total = len(after["tests"]) + len(after["docs"])
        # History: the tests whose result changed, if it repeats on both sides.
        flipped = changed_results(before, after, False)
        keep = steady(a.repo, env, {t: ok for t, ok in flipped.items() if t in after["tests"]})
        git(a.repo, "checkout", "-q", "--force", parent)
        old = {t: before["tests"][t] for t in keep if t in before["tests"]}
        keep = steady(a.repo, env, old) | {t for t in keep if t not in old}
        git(a.repo, "checkout", "-q", "--force", commit)
        failing = keep | {t for t in flipped if t in after["docs"]}
        sels = {"": selection(a.bin, a.repo, a.store, [parent, commit])}
        cov = cov_select([parent, commit], parent) if parent in covered else None
        if cov:
            sels["cov"] = cov[1]
        # Older coverage: the 1st, 2nd, 4th and 8th older revision with coverage.
        older = [r for r in covered if r != parent and r in [parents[c] for c in picked[k + 1:]]]
        stale = [older[i - 1] for i in (1, 2, 4, 8) if i <= len(older)]
        for r in stale:
            sels[r] = cov_select([parent, commit], r)[1]
        miss, alone_flaky, selected = judge(sels, failing, after["docs"], after["tests"],
                                            before["tests"], parent, commit)
        failing -= set(alone_flaky)
        sel = sels[""]
        count({
            "commit": commit, "check": "history", "failing": len(failing),
            "flaky": len(flipped) - len(failing), "missed": len(miss[""]),
            "missed_tests": miss[""], "flaky_alone": alone_flaky,
            "failing_tests": sorted(failing), "filter": sel["nextest"],
            "tests": total, "selected": selected[""],
            "whole": [w["package"] for w in sel["whole"]], "all": sel["all"],
            "suite_secs": round(after["secs"], 1),
            "tests_secs": round(sel["secs"], 2),
            **cov_fields(sels.get("cov"), cov, miss, selected),
            "stale": [{"rev": r, "commits": int(git(a.repo, "rev-list", "--count",
                                                     f"{r}..{parent}")),
                       "selected": selected[r], "dropped": sels[r]["coverage"]["dropped"],
                       "missed": len(miss[r]), "missed_tests": miss[r]} for r in stale],
            **base([parent, commit], after["docs"], sel, after["secs"], sels.get("cov")),
        }, "history")
        fns = changed_fns(a.bin, a.repo, a.store, parent, commit)
        rng.shuffle(fns)
        done = 0
        for path, line, name in fns:
            if done >= a.mutants:
                break
            kind = "constant" if done % 2 else "panic"
            what = mutate(a.repo, path, line, name, kind)
            if not what and kind == "constant":
                kind, what = "panic", mutate(a.repo, path, line, name, "panic")
            if not what:
                continue
            mutant = suite(a.repo, env)
            if not mutant["built"]:
                git(a.repo, "checkout", "-q", "--force", commit)
                continue
            done += 1
            sels = {"": selection(a.bin, a.repo, a.store, [commit])}
            rev = commit if commit in covered else parent
            cov = cov_select([commit], rev) if rev in covered else None
            if cov:
                sels["cov"] = cov[1]
            broke = changed_results(after, mutant, True)
            keep = steady(a.repo, env, {t: ok for t, ok in broke.items() if t in mutant["tests"]})
            # The mutant's failures must pass again without it.
            git(a.repo, "checkout", "-q", "--force", commit)
            keep = steady(a.repo, env, {t: True for t in keep})
            failing = keep | {t for t in broke if t in mutant["docs"]}
            # The selection is listed on the mutant's tree, where it was made.
            mutate(a.repo, path, line, name, kind)
            miss, alone_flaky, selected = judge(sels, failing, mutant["docs"],
                                                {t: False for t in mutant["tests"]})
            failing -= set(alone_flaky)
            was = base([commit], mutant["docs"])
            git(a.repo, "checkout", "-q", "--force", commit)
            sel = sels[""]
            count({
                "commit": commit, "check": "mutant", "path": path, "fn": name, "line": line,
                "mutant": what, "failing": len(failing), "flaky": len(broke) - len(failing),
                "missed": len(miss[""]), "missed_tests": miss[""],
                "failing_tests": sorted(failing), "flaky_alone": alone_flaky,
                "filter": sel["nextest"], "tests": total, "selected": selected[""],
                "whole": [w["package"] for w in sel["whole"]], "all": sel["all"],
                **cov_fields(sels.get("cov"), cov, miss, selected), **was,
            }, "mutants")
    print("TOTAL", json.dumps(totals))
    bad = totals["missed"] + totals.get("cov_missed", 0) + totals.get("stale_missed", 0)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
