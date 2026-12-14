#!/usr/bin/env python3
"""Checks that `coverage` gives each item exactly the line coverage of its span.

Imports an lcov report, and the `llvm-cov export` JSON of the same run, into two private
stores, then for each `.rs` file of the report compares, item by item:

1. `coverage <rev> <path> --format json` from the lcov import against the `DA` lines of the
   report inside the item's first and last line, counted here: instrumented and covered.
2. The same from the JSON import: the line coverage that nanoanalyzer derives from the
   segments must equal llvm-cov's own lcov.
3. With --per-test DIR of `<test>.info` files, each imported as that test: the tests of each
   item are those whose report runs a line of its span. The same files imported as one suite
   (`--suite`) must give each item the same tests, from their bits: `suite_mismatch`, with
   the bytes and rows that the suite stored.

--check compares the counts with baseline.json. Python 3 standard library only.

usage: check.py --repo DIR --lcov FILE [--json FILE] [--per-test DIR] [--rev HEAD]
                [--bin PATH] [--name NAME --check | --update]
"""

import argparse
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import benchlib  # noqa: E402

BASELINE = os.path.join(HERE, "baseline.json")


def lcov_files(path):
    """`{report path: {line: count}}` of an lcov report."""
    out, cur = {}, None
    with open(path) as f:
        for line in f:
            line = line.strip()
            if line.startswith("SF:"):
                cur = out.setdefault(line[3:], {})
            elif line.startswith("DA:") and cur is not None:
                n, c = line[3:].split(",")[:2]
                cur[int(n)] = cur.get(int(n), 0) + int(c)
            elif line == "end_of_record":
                cur = None
    return out


def run(binary, repo, store, *args):
    env = dict(os.environ, NANOANALYZER_STORE=store)
    p = benchlib.run([binary, "-C", repo, *args], env=env)
    if p.returncode != 0:
        sys.exit(f"{' '.join(args)}: {p.stderr.decode(errors='replace')}")
    return p.stdout.decode()


def report(binary, repo, store, rev, path):
    return json.loads(run(binary, repo, store, "--format", "json", "coverage", rev, path))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--lcov", required=True)
    ap.add_argument("--json")
    ap.add_argument("--per-test")
    ap.add_argument("--rev", default="HEAD")
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    ap.add_argument("--name")
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--update", action="store_true")
    a = ap.parse_args()
    repo = os.path.realpath(a.repo)
    files = lcov_files(a.lcov)
    tests = {}
    if a.per_test:
        for f in sorted(os.listdir(a.per_test)):
            if f.endswith(".info"):
                tests[f[:-5]] = lcov_files(os.path.join(a.per_test, f))
    counts = {"files": 0, "items": 0, "instrumented_items": 0, "lcov_mismatch": 0,
              "json_mismatch": 0, "tested_items": 0, "test_mismatch": 0}
    if tests:
        counts.update(suite_mismatch=0, suite_rows=0, suite_record_bytes=0)
    bad = []
    with benchlib.private_store() as s1, benchlib.private_store() as s2:
        run(a.bin, repo, s1, "coverage", "import", a.rev, os.path.abspath(a.lcov))
        listed = ""
        for name in tests:
            path = os.path.join(os.path.abspath(a.per_test), name + ".info")
            run(a.bin, repo, s1, "coverage", "import", a.rev, path, "--test", name)
            listed += f"{name}\t{path}\n"
        if tests:
            suite = os.path.join(s1, "suite.tsv")
            with open(suite, "w") as f:
                f.write(listed)
            done = json.loads(run(a.bin, repo, s1, "--format", "json", "coverage", "import",
                                  a.rev, "--suite", suite))
            counts["suite_rows"] = done["rows"]
            counts["suite_record_bytes"] = done["record_bytes"]
        if a.json:
            run(a.bin, repo, s2, "coverage", "import", a.rev, os.path.abspath(a.json))
        for src, lines in sorted(files.items()):
            rel = os.path.relpath(src, repo) if src.startswith(repo + "/") else src
            if rel.startswith("..") or not rel.endswith(".rs"):
                continue
            got = report(a.bin, repo, s1, a.rev, rel)
            if got["blob"] is None:
                continue
            counts["files"] += 1
            other = report(a.bin, repo, s2, a.rev, rel)["items"] if a.json else None
            for k, it in enumerate(got["items"]):
                counts["items"] += 1
                span = [n for n in lines if it["first"] <= n <= it["last"]]
                want = (len(span), sum(1 for n in span if lines[n] > 0))
                counts["instrumented_items"] += want[0] > 0
                if (it["instrumented"], it["covered"]) != want:
                    counts["lcov_mismatch"] += 1
                    bad.append(f"lcov {rel} {it['name']}: {it['instrumented']}/{it['covered']} != {want}")
                if other is not None and other[k] != it:
                    if (other[k]["instrumented"], other[k]["covered"]) != want:
                        counts["json_mismatch"] += 1
                        bad.append(f"json {rel} {it['name']}: {other[k]} != {want}")
                ran = sorted(t for t, rep in tests.items()
                             if any(c > 0 and it["first"] <= n <= it["last"]
                                    for n, c in rep.get(src, {}).items()))
                counts["tested_items"] += bool(ran)
                if ran != sorted(it["tests"]):
                    counts["test_mismatch"] += 1
                    bad.append(f"tests {rel} {it['name']}: {it['tests']} != {ran}")
                if tests and ran != sorted(it.get("suite_tests", [])):
                    counts["suite_mismatch"] += 1
                    bad.append(f"suite {rel} {it['name']}: {it.get('suite_tests')} != {ran}")
    print(json.dumps(counts, indent=1))
    for b in bad[:50]:
        print(b)
    if a.check or a.update:
        key = a.name or os.path.basename(repo)
        base = benchlib.load_baseline(BASELINE) or {}
        if a.update:
            base[key] = counts
            benchlib.save_baseline(BASELINE, base)
        elif base.get(key) != counts:
            sys.exit(f"coverage check of {key} differs from baseline.json: {base.get(key)}")
        else:
            print(f"check: {key} same as baseline.json")
    if any(counts.get(k) for k in ("lcov_mismatch", "json_mismatch", "test_mismatch",
                                   "suite_mismatch")):
        sys.exit("item coverage differs from line coverage")


if __name__ == "__main__":
    main()
