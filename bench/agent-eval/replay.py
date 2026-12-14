#!/usr/bin/env python3
"""Replays the MCP calls that agents made in recorded runs against two nanoanalyzer binaries
and reports whether the answers are the same. Used to check that a run set stays valid across
a binary change.

usage: replay.py --tasks loc-tasks.json --old BIN --new BIN [--runs N]
"""

import argparse
import glob
import json
import os
import shutil
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness  # noqa: E402


def calls_of(events):
    out = []
    for line in open(events):
        d = json.loads(line)
        it = d.get("item", {})
        if d.get("type") == "item.completed" and it.get("type") == "mcp_tool_call":
            out.append((it["tool"], it["arguments"]))
    return out


def serve(binary, repo, store, calls):
    """The text of each call's answer from one `mcp` process."""
    msgs = [dict(jsonrpc="2.0", id=0, method="initialize",
                 params=dict(protocolVersion="2025-06-18", capabilities={},
                             clientInfo=dict(name="replay", version="0")))]
    msgs += [dict(jsonrpc="2.0", id=i + 1, method="tools/call", params=dict(name=t, arguments=a))
             for i, (t, a) in enumerate(calls)]
    p = subprocess.run(["timeout", "-s", "KILL", "600", binary, "-C", repo, "mcp"],
                       input="".join(json.dumps(m) + "\n" for m in msgs), capture_output=True,
                       text=True, env=dict(os.environ, NANOANALYZER_STORE=store))
    res = {}
    for line in p.stdout.splitlines():
        d = json.loads(line)
        if d.get("id"):
            r = d.get("result") or {}
            res[d["id"]] = "".join(c.get("text", "") for c in r.get("content", []))
    return [res.get(i + 1) for i in range(len(calls))]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tasks", required=True)
    ap.add_argument("--old", required=True)
    ap.add_argument("--new", required=True)
    ap.add_argument("--runs", type=int, default=12)
    args = ap.parse_args()
    tasks = {t["id"]: t for t in json.load(open(args.tasks))["tasks"]}
    same = diff = 0
    runs = sorted(glob.glob(os.path.join(harness.S, "runs", "*.with.*", "log", "events.jsonl")))
    for ev in runs[:args.runs]:
        rid = ev.split("/")[-3]
        t = tasks.get(rid.split(".")[0])
        calls = calls_of(ev)
        if not t or not calls:
            continue
        d = os.path.join(harness.S, "replay", rid)
        shutil.rmtree(d, ignore_errors=True)
        harness.checkout(t["repo"], t["base"], os.path.join(d, "repo"))
        a = serve(args.old, os.path.join(d, "repo"), os.path.join(d, "store-old"), calls)
        b = serve(args.new, os.path.join(d, "repo"), os.path.join(d, "store-new"), calls)
        for (tool, arg), x, y in zip(calls, a, b):
            if x == y:
                same += 1
            else:
                diff += 1
                print(f"{rid} {tool} {json.dumps(arg)}: differs ({len(x or '')} vs {len(y or '')} bytes)")
        shutil.rmtree(d)
    print(f"same {same}, different {diff}")


if __name__ == "__main__":
    main()
