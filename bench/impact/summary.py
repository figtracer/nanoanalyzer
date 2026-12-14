#!/usr/bin/env python3
"""Sums the rows of `mutate.py --coverage` runs per repository: safety, tests selected and
time without and with per-test coverage, the decay with older coverage, and the cost of
taking the coverage. Prints markdown tables.

usage: summary.py FILE.jsonl...   (a repository's name is the file name up to the first `-`)
"""

import json
import os
import statistics
import sys


def pct(a, b):
    return f"{100 * a / b:.1f}%" if b else "-"


def main():
    rows = {}
    for path in sys.argv[1:]:
        repo = os.path.basename(path).split("-")[0]
        with open(path) as f:
            rows.setdefault(repo, []).extend(json.loads(line) for line in f if line.strip())
    print("| repo | checks | failing | missed (no coverage / coverage / older coverage) |")
    print("| --- | --- | --- | --- |")
    for repo, rs in sorted(rows.items()):
        checks = [r for r in rs if r.get("check") in ("history", "mutant") and "skipped" not in r]
        stale = [s for r in checks for s in r.get("stale", [])]
        print(f"| {repo} | {len(checks)} ({sum(r['check'] == 'history' for r in checks)} commits,"
              f" {sum(r['check'] == 'mutant' for r in checks)} mutants, {len(stale)} older)"
              f" | {sum(r['failing'] for r in checks)} | {sum(r['missed'] for r in checks)} / "
              f"{sum(r.get('cov_missed', 0) for r in checks)} / {sum(s['missed'] for s in stale)} |")
    print()
    print("| repo | selected over history: without / with coverage | on mutants |"
          " time saved over history: without / with |")
    print("| --- | --- | --- | --- |")
    for repo, rs in sorted(rows.items()):
        hist = [r for r in rs if r.get("check") == "history" and "cov_selected" in r]
        muts = [r for r in rs if r.get("check") == "mutant" and "cov_selected" in r]
        tests = sum(r["tests"] for r in hist)
        mtests = sum(r["tests"] for r in muts)
        full = sum(r["suite_secs"] for r in hist)
        secs = sum(r["selected_secs"] for r in hist)
        cov_secs = sum(r["cov_selected_secs"] for r in hist)
        print(f"| {repo} | {pct(sum(r['selected'] for r in hist), tests)} / "
              f"{pct(sum(r['cov_selected'] for r in hist), tests)} | "
              f"{pct(sum(r['selected'] for r in muts), mtests)} / "
              f"{pct(sum(r['cov_selected'] for r in muts), mtests)} | "
              f"{pct(full - secs, full)} / {pct(full - cov_secs, full)} |")
    print()
    print("| repo | coverage | commits since it (median) | selected over history |")
    print("| --- | --- | --- | --- |")
    for repo, rs in sorted(rows.items()):
        hist = [r for r in rs if r.get("check") == "history" and "cov_selected" in r]
        tests = sum(r["tests"] for r in hist)
        print(f"| {repo} | none | | {pct(sum(r['selected'] for r in hist), tests)} |")
        print(f"| {repo} | parent | 0 | {pct(sum(r['cov_selected'] for r in hist), tests)} |")
        for rank in (1, 2, 4, 8):
            pairs = [(r, r["stale"][k]) for r in hist
                     for k in range(len(r.get("stale", []))) if [1, 2, 4, 8][k] == rank]
            if not pairs:
                continue
            t = sum(r["tests"] for r, _ in pairs)
            same = sum(r["cov_selected"] for r, _ in pairs)
            older = sum(s["selected"] for _, s in pairs)
            plain = sum(r["selected"] for r, _ in pairs)
            gap = statistics.median(s["commits"] for _, s in pairs)
            print(f"| {repo} | {rank} older (n={len(pairs)}) | {gap:g} | {pct(older, t)} "
                  f"(same commits: {pct(plain, t)} without, {pct(same, t)} with the parent's) |")
    print()
    print("| repo | revisions | tests (left out) | seconds: build and list / run / export /"
          " import (median) | profiles | reports | stored (bytes per test) |")
    print("| --- | --- | --- | --- | --- | --- | --- |")
    for repo, rs in sorted(rows.items()):
        cov = [r for r in rs if r.get("check") == "coverage" and "import" in r]
        if not cov:
            continue
        med = lambda k: statistics.median(r[k] for r in cov)  # noqa: E731
        left = sum(sum(r["left_out"].values()) for r in cov)
        stored = statistics.median(r["import"]["record_bytes"] for r in cov)
        tests = statistics.median(r["tests"] for r in cov)
        print(f"| {repo} | {len(cov)} | {tests:g} ({left} over all) | {med('build_list_secs'):g} / "
              f"{med('run_secs'):g} / {med('export_secs'):g} / {med('import_secs'):g} | "
              f"{med('profile_bytes') / 1e6:.0f} MB | {med('report_bytes') / 1e6:.0f} MB | "
              f"{stored / 1e3:.0f} KB ({stored / max(tests, 1):.0f}) |")


if __name__ == "__main__":
    main()
