#!/usr/bin/env python3
"""Replays the checks of `mutate.py` output through `sem impact --diff <range> --tests`.

For each row of the JSON lines that `mutate.py` wrote, the script rebuilds the same change in
a local clone (a history range, or the mutant in the working tree), asks sem for the tests,
and counts the failing tests that sem's list has. A failing test counts as listed when sem
lists a test function of the same name, or is the mutated function, which favours sem. Doc tests have no such name and
count as missed when they fail. Local only.

usage: sem.py --repo PATH --sem PATH results.jsonl...
"""

import argparse
import json
import os
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mutate import git, mutate  # noqa: E402


def sem_tests(sem, repo, rng):
    p = subprocess.run(["timeout", "-s", "KILL", "600", sem, "impact", "--diff", rng, "--tests",
                        "--format", "json"], cwd=repo, capture_output=True)
    names = set()
    for line in p.stdout.decode(errors="replace").splitlines():
        try:
            row = json.loads(line)
        except json.JSONDecodeError:
            continue
        names |= {t["name"] for t in row.get("tests", [])}
    return names, p.returncode


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--sem", required=True)
    ap.add_argument("results", nargs="+")
    a = ap.parse_args()
    n = {"checks": 0, "failing": 0, "sem_missed": 0, "sem_errors": 0, "sem_tests": 0}
    for path in a.results:
        for line in open(path):
            row = json.loads(line)
            if row.get("skipped") or not row.get("failing_tests"):
                continue
            commit = row["commit"]
            git(a.repo, "checkout", "-q", "--force", commit)
            if row["check"] == "history":
                names, code = sem_tests(a.sem, a.repo, f"{commit}^..{commit}")
            else:
                kind = "panic" if row["mutant"] == "panic" else "constant"
                if not mutate(a.repo, row["path"], row["line"], row["fn"], kind):
                    sys.exit(f"cannot rebuild the mutant of {row}")
                names, code = sem_tests(a.sem, a.repo, "HEAD")
                git(a.repo, "checkout", "-q", "--force", commit)
            listed = len(names)
            # A mutated test counts as listed: sem does not list the changed test itself.
            names.add(row.get("fn"))
            missed = [t for t in row["failing_tests"]
                      if t.rsplit("::", 1)[-1].split("$")[-1] not in names]
            n["checks"] += 1
            n["failing"] += len(row["failing_tests"])
            n["sem_missed"] += len(missed)
            n["sem_errors"] += code != 0
            n["sem_tests"] += listed
            print(json.dumps({"commit": commit[:10], "check": row["check"],
                              "failing": len(row["failing_tests"]), "sem_missed": len(missed),
                              "sem_tests": listed, "missed": missed[:5]}), flush=True)
    print("TOTAL", json.dumps(n))


if __name__ == "__main__":
    main()
