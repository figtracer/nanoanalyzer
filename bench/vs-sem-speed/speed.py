#!/usr/bin/env python3
"""Head-to-head speed of nanoanalyzer and sem on one repository: item-diff against sem diff
on commit pairs, and the queries against sem find, each cold (empty caches) and warm (caches
left by an earlier run), with medians over --runs runs. Prints one JSON object per line.

nanoanalyzer reads every revision from git objects. sem diff reads git objects too, but sem
find answers about a working tree, so it runs in a checkout of the revision, made before the
timed runs. Both tools get private cache directories under --work."""

import argparse, os, sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from harness import emit, fresh, git, na_counters, run, summary  # noqa: E402


def na_cmd(a, store, *args):
    env = dict(os.environ, NANOANALYZER_STORE=store, NANOANALYZER_COUNTERS="1")
    return [a.na, "-C", a.repo, "--stats", *args], env


def sem_env(cache):
    # sem's SQLite cache and its parse cache, with the disk tier on so that warm runs can use
    # it. No telemetry or update checks.
    return dict(os.environ, SEM_CACHE_DIR=os.path.join(cache, "cache"),
                SEM_PARSE_CACHE_DISK="1", SEM_PARSE_CACHE_DIR=os.path.join(cache, "parse"),
                SEM_NO_TELEMETRY="1", SEM_NO_UPDATE_CHECK="1", SEM_TIMINGS="json",
                NO_COLOR="1")


def measure(a, label, make):
    """Runs `make(cache, i)` cold (a new cache each run) and warm (one cache, filled by one
    untimed run first). `make` returns (cmd, env, cwd)."""
    for mode in ("cold", "warm"):
        recs, counters = [], None
        cache = fresh(os.path.join(a.work, "cache"))
        if mode == "warm":
            cmd, env, cwd = make(cache)
            run(cmd, env, cwd)
        for i in range(a.runs):
            if mode == "cold":
                cache = fresh(os.path.join(a.work, "cache"))
            cmd, env, cwd = make(cache)
            rec, out, err = run(cmd, env, cwd)
            recs.append(rec)
            if i == 0:
                counters = na_counters(err) or None
                lines = out.count(b"\n")
        emit({"repo": a.name, "case": label, "mode": mode, **summary(recs),
              "stdout_lines": lines, **({"counters": counters} if counters else {})})


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--na", required=True)
    ap.add_argument("--sem", required=True)
    ap.add_argument("--repo", required=True)
    ap.add_argument("--name", required=True)
    ap.add_argument("--diff", action="append", default=[], help="FROM..TO")
    ap.add_argument("--rev", default="HEAD", help="revision for the queries")
    ap.add_argument("--ident", action="append", default=[])
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--work", required=True)
    a = ap.parse_args()
    a.na, a.sem, a.repo, a.work = map(os.path.abspath, (a.na, a.sem, a.repo, a.work))
    os.makedirs(a.work, exist_ok=True)

    for rng in a.diff:
        frm, to = rng.split("..")
        frm_id, to_id = git(a.repo, "rev-parse", frm), git(a.repo, "rev-parse", to)
        files = git(a.repo, "diff", "--name-only", frm_id, to_id, "--", "*.rs").split()
        emit({"repo": a.name, "case": f"diff {rng}", "from": frm_id, "to": to_id,
              "rs_files_changed": len(files)})
        measure(a, f"nanoanalyzer item-diff {rng}", lambda c: (
            *na_cmd(a, c, "item-diff", "--format", "json", frm_id, to_id), None))
        measure(a, f"sem diff {rng}", lambda c: (
            [a.sem, "diff", "--from", frm_id, "--to", to_id, "--format", "json",
             "--file-exts", ".rs"], sem_env(c), a.repo))

    rev = git(a.repo, "rev-parse", a.rev)
    checkout = os.path.join(a.work, "checkout")
    if os.path.exists(checkout):
        git(a.repo, "worktree", "remove", "--force", checkout)
    git(a.repo, "worktree", "add", "--detach", checkout, rev)
    rs = sum(f.endswith(".rs") for f in git(a.repo, "ls-tree", "-r", "--name-only", rev).split())
    emit({"repo": a.name, "case": "queries", "rev": rev, "rs_files": rs})
    for ident in a.ident:
        for cmd in ("defs", "refs", "symbols"):
            measure(a, f"nanoanalyzer {cmd} {ident}", lambda c: (
                *na_cmd(a, c, cmd, rev, ident), None))
        for extra in ([], ["--callers"]):
            measure(a, f"sem find {ident} {' '.join(extra)}".strip(), lambda c: (
                [a.sem, "find", ident, "--json", *extra], sem_env(c), checkout))
        measure(a, f"sem grep {ident}", lambda c: (
            [a.sem, "grep", ident, "--json"], sem_env(c), checkout))
    git(a.repo, "worktree", "remove", "--force", checkout)


if __name__ == "__main__":
    main()
