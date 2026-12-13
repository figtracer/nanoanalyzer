#!/usr/bin/env python3
"""Latency of nanoanalyzer's MCP tools on one repository, per tool: the first call of a
server, then each call of a fixed query set twice in one session (the second warm).

usage: latency.py --repo DIR [--bin PATH] [--store DIR] [--n 20] [--rev HEAD]

The queries are `n` functions picked with a fixed seed from the outlines of the repository's
`.rs` files. The store is a private directory: --store keeps one between runs (warm store),
else a new one is made and removed. Prints JSON: milliseconds p50 and p99 per tool, and the
peak RSS of the server. Python 3 standard library only.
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
    a = ap.parse_args()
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
    print(json.dumps({"repo": os.path.basename(repo), "functions": len(fns), "errors": errors,
                      "peak_rss_mb": round(rss / 1024), "ms": times}, indent=1))
    if scratch:
        shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    main()
