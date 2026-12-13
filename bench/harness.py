"""Shared helpers of the speed runs: run a command with its wall time and peak RSS, and read
nanoanalyzer's counters. Standard library only. Wall time and RSS are only as good as the
machine; the counters do not depend on it."""

import json, os, re, shutil, statistics, subprocess, sys, time

GNU_TIME = sys.platform.startswith("linux") and os.path.exists("/usr/bin/time")

# Every command runs under a hard deadline, killed with SIGKILL when it passes it.
DEADLINE_S = 600


def bounded(cmd, deadline=DEADLINE_S):
    """`cmd` under `timeout -s KILL`, where `timeout` exists."""
    tool = shutil.which("timeout") or shutil.which("gtimeout")
    return ([tool, "-s", "KILL", str(deadline)] if tool else []) + list(cmd)

NA_LINES = {
    "counters": (re.compile(
        r"counters: store reads (\d+) \((\d+) bytes\), misses (\d+), writes (\d+) \((\d+) bytes\); "
        r"git objects read (\d+) \((\d+) bytes\); parse processes (\d+)"),
        ["store_reads", "store_read_bytes", "store_misses", "store_writes", "store_write_bytes",
         "git_objects", "git_bytes", "parse_processes"]),
    "derive": (re.compile(r"derive: blobs parsed (\d+), reused (\d+); nodes built (\d+), reused (\d+)"),
               ["blobs_parsed", "blobs_reused", "nodes_built", "nodes_reused"]),
    "query": (re.compile(r"query: nodes read (\d+), outlines read (\d+), blobs read (\d+)"),
              ["nodes_read", "outlines_read", "blobs_read"]),
    "diff": (re.compile(r"diff: nodes read (\d+), outlines read (\d+)"),
             ["nodes_read", "outlines_read"]),
}


def run(cmd, env=None, cwd=None):
    """Runs `cmd` and returns status, wall time, peak RSS (Linux only) and its output."""
    full = (["/usr/bin/time", "-f", "maxrss_kb %M"] if GNU_TIME else []) + bounded(cmd)
    t0 = time.monotonic()
    p = subprocess.run(full, env=env, cwd=cwd, capture_output=True)
    wall = time.monotonic() - t0
    err = p.stderr.decode(errors="replace")
    rec = {"status": p.returncode, "wall_s": round(wall, 4)}
    m = re.search(r"^maxrss_kb (\d+)$", err, re.M)
    if m:
        rec["maxrss_kb"] = int(m.group(1))
        err = err[:m.start()] + err[m.end():]
    if p.returncode != 0:
        rec["stderr"] = err[-1500:]
        rec["stdout"] = p.stdout.decode(errors="replace")[:500]
    return rec, p.stdout, err


def na_counters(err):
    """The `--stats` and NANOANALYZER_COUNTERS lines of a nanoanalyzer run, as numbers."""
    out = {}
    for name, (rx, keys) in NA_LINES.items():
        m = rx.search(err)
        if m:
            out[name] = dict(zip(keys, map(int, m.groups())))
    return out


def fresh(path):
    """An empty directory at `path`, which this run created or owns."""
    if os.path.exists(path):
        shutil.rmtree(path)
    os.makedirs(path)
    return path


def summary(recs):
    """Median wall time and peak RSS of repeated runs, with the run count and any failure."""
    ok = [r for r in recs if r["status"] == 0]
    out = {"runs": len(recs), "failed": len(recs) - len(ok)}
    if ok:
        out["median_s"] = round(statistics.median(r["wall_s"] for r in ok), 4)
        rss = [r["maxrss_kb"] for r in ok if "maxrss_kb" in r]
        if rss:
            out["median_maxrss_mb"] = round(statistics.median(rss) / 1024, 1)
    bad = [r for r in recs if r["status"] != 0]
    if bad:
        out["stderr"] = bad[0].get("stderr", "")
        out["stdout"] = bad[0].get("stdout", "")
    return out


def emit(obj):
    print(json.dumps(obj), flush=True)


def git(repo, *args):
    return subprocess.run(["git", "-C", repo, *args], capture_output=True, text=True,
                          check=True).stdout.strip()
