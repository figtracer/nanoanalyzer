#!/usr/bin/env python3
"""Latency of nanoanalyzer's MCP tools on one repository, per tool: the first call of a
server, then each call of a fixed query set twice in one session (the second warm).

usage: latency.py --repo DIR [--bin PATH] [--store DIR] [--n 20] [--rev HEAD]
                  [--name NAME --check | --save]

The queries are `n` functions picked with a fixed seed from the outlines of the repository's
`.rs` files. The store is a private directory: --store keeps one between runs (warm store),
else a new one is made and removed. Prints JSON: milliseconds p50 and p99 per tool, and the
peak RSS of the server. Python 3 standard library only.

--check compares with latency-baseline.json, under the key `NAME/<platform>`: a warm p50 of
`context` or `tests` may be at most 1.5 times its baseline and 1 ms more, a first call 1.5
times and 20 ms more, and the peak RSS 1.1 times. --save writes the numbers there.
"""

import argparse
import json
import os
import random
import re
import resource
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import benchlib  # noqa: E402
from score import Server, pct  # noqa: E402

BASELINE = os.path.join(HERE, "latency-baseline.json")
# `(metric, factor, slack)`: --check fails if a number is over factor * baseline + slack.
LIMITS = [("context/warm_p50", 1.5, 1.0), ("tests/warm_p50", 1.5, 1.0),
          ("context/first", 1.5, 20.0), ("tests/first", 1.5, 20.0), ("peak_rss_mb", 1.1, 0.0)]

FN = re.compile(r"^\s*(\d+)  (?:pub(?:\([^)]*\))? )?(?:const )?(?:async )?(?:unsafe )?fn (\w+)", re.M)


def functions(binary, repo, rev, store, n):
    files = subprocess.run(["git", "-C", repo, "ls-tree", "-r", "--name-only", rev],
                           capture_output=True, text=True, check=True).stdout.split("\n")
    files = [f for f in files if f.endswith(".rs")]
    rng = random.Random(1)
    out = []
    env = dict(os.environ, NANOANALYZER_STORE=store)
    for path in rng.sample(files, min(len(files), 4 * n)):
        p = benchlib.run([binary, "-C", repo, "outline", rev, path], env=env)
        fns = FN.findall(p.stdout.decode(errors="replace"))
        if fns:
            line, name = rng.choice(fns)
            out.append((path, int(line), name))
        if len(out) == n:
            break
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    ap.add_argument("--store")
    ap.add_argument("--n", type=int, default=20)
    ap.add_argument("--rev", default="HEAD")
    ap.add_argument("--name", help="the repository's key in the baseline")
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--save", action="store_true")
    a = ap.parse_args()
    if (a.check or a.save) and not a.name:
        sys.exit("--check and --save need --name")
    repo = os.path.abspath(a.repo)
    scratch = None
    store = a.store
    if not store:
        scratch = tempfile.mkdtemp(prefix="nanoanalyzer-latency-")
        store = scratch
    fns = functions(a.bin, repo, a.rev, store, a.n)
    rev = a.rev
    queries = {
        "defs": [{"name": name} for _, _, name in fns],
        "refs": [{"name": name} for _, _, name in fns],
        "callers": [{"item": name} for _, _, name in fns],
        "callees": [{"item": name} for _, _, name in fns],
        "outline": [{"path": path} for path, _, _ in fns],
        "context": [{"target": f"{path}:{line}"} for path, line, _ in fns],
        "item_diff": [{"from": f"{rev}~{i + 1}", "to": rev} for i in range(3)],
        "tests": [{"range": f"{rev}~{i + 1}..{rev}"} for i in range(3)],
    }
    env = dict(os.environ, NANOANALYZER_STORE=store)
    server = Server([os.path.abspath(a.bin), "-C", repo, "mcp"], repo, env)
    times = {}
    errors = 0
    for tool, qs in queries.items():
        cold, warm = [], []
        for q in qs:
            q = dict(q, rev=rev) if tool not in ("item_diff", "tests") else q
            for into in (cold, warm):
                _, err, secs = server.call(tool, q)
                errors += err
                into.append(secs)
        times[tool] = {"first": round(cold[0] * 1000, 1), "warm_p50": pct(warm, 0.5),
                       "warm_p99": pct(warm, 0.99), "calls": len(warm)}
    server.close()
    rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    if sys.platform == "darwin":
        rss //= 1024
    peak = round(rss / 1024)
    print(json.dumps({"repo": os.path.basename(repo), "functions": len(fns), "errors": errors,
                      "peak_rss_mb": peak, "ms": times}, indent=1))
    if scratch:
        shutil.rmtree(scratch, ignore_errors=True)
    if not (a.check or a.save):
        return
    got = {"peak_rss_mb": peak}
    for tool in ("context", "tests"):
        got[f"{tool}/warm_p50"] = times[tool]["warm_p50"]
        got[f"{tool}/first"] = times[tool]["first"]
    key = f"{a.name}/{sys.platform}"
    base = benchlib.load_baseline(BASELINE) or {}
    if a.save:
        base[key] = got
        benchlib.save_baseline(BASELINE, base)
        return
    want = base.get(key)
    if want is None:
        sys.exit(f"no latency baseline for {key}")
    if errors:
        sys.exit(f"latency check failed for {key}: {errors} errors")
    failed = [f"{m} {got[m]} is over {f} x {want[m]} + {d}" for m, f, d in LIMITS
              if got[m] > f * want[m] + d]
    if failed:
        sys.exit(f"latency check failed for {key}: " + "; ".join(failed))
    print(f"latency check passed for {key}")


if __name__ == "__main__":
    main()
