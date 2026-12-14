#!/usr/bin/env python3
"""Replays the MCP calls that agents made in recorded runs against two nanoanalyzer binaries.

Default: reports whether the answers are the same, to check that a run set stays valid across
a binary change.

--brief: for a binary whose `context` answers a brief first (`new`) against one that answered
everything up to the budget (`old`), per recorded `context` call:
- the tokens (bytes / 4) of the old answer and of the brief, with the agent's own arguments;
- `part: all` on the new binary must give the old answer, byte for byte;
- the truth of the run's task that each holds: for a localization task the items the commit
  changed (a line that names the item's file and last name segment), for a fix task the tests
  that fail before the fix (their last name segment). Reported for the old answers of the run,
  the briefs, and the briefs with their five parts (`source`, `callers`, `callees`, `tests`,
  `history`, each at its default budget), as counts of the truth that the old answers held.
Other tools must answer the same on both binaries.

usage: replay.py --tasks T.json[,T2.json] --old BIN --new BIN [--runs N] [--runs-dir DIR]
                 [--brief --store DIR] [--out FILE]
"""

import argparse
import glob
import json
import os
import re
import shutil
import statistics
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness  # noqa: E402

PARTS = ["source", "callers", "callees", "tests", "history"]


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
    p = subprocess.run(["timeout", "-s", "KILL", "1200", binary, "-C", repo, "mcp"],
                       input="".join(json.dumps(m) + "\n" for m in msgs), capture_output=True,
                       text=True, env=dict(os.environ, NANOANALYZER_STORE=store))
    res = {}
    for line in p.stdout.splitlines():
        d = json.loads(line)
        if d.get("id"):
            r = d.get("result") or {}
            res[d["id"]] = "".join(c.get("text", "") for c in r.get("content", []))
    return [res.get(i + 1) for i in range(len(calls))]


def word(name):
    return re.compile(r"(?<![A-Za-z0-9_])" + re.escape(name) + r"(?![A-Za-z0-9_])")


def leaf(name):
    return re.sub(r"<.*", "", name.split("::")[-1]).strip("()")


def held(text, task):
    """The indices of the task's truth that a text holds."""
    if not text:
        return set()
    if "truth" in task:
        lines = text.splitlines()
        return {i for i, t in enumerate(task["truth"])
                if any(t["file"] in line and word(leaf(t["name"])).search(line) for line in lines)}
    return {i for i, t in enumerate(task["truth_tests"]) if word(t.split("::")[-1]).search(text)}


def tok(text):
    return (len((text or "").encode()) + 3) // 4


def checkout(t, rid):
    d = os.path.join(harness.S, "replay", rid)
    shutil.rmtree(d, ignore_errors=True)
    harness.checkout(t["repo"], t["base"], os.path.join(d, "repo"))
    return d


def brief(args, tasks, runs):
    rows = []
    agree = dict(all_same=0, all_different=0, other_same=0, other_different=0)
    for ev in runs:
        rid = ev.split("/")[-3]
        t = tasks.get(rid.split(".")[0])
        calls = calls_of(ev)
        ctx = [a for tool, a in calls if tool == "context"]
        rest = [(tool, a) for tool, a in calls if tool != "context"]
        if not t or not calls:
            continue
        d = checkout(t, rid)
        repo = os.path.join(d, "repo")
        n, k = len(ctx), len(PARTS)
        no_budget = [{x: v for x, v in a.items() if x != "budget"} for a in ctx]
        new_calls = ([("context", a) for a in ctx] + [("context", dict(a, part="all")) for a in ctx]
                     + [("context", dict(a, part=p)) for a in no_budget for p in PARTS] + rest)
        old = serve(args.old, repo, args.store, [("context", a) for a in ctx] + rest)
        new = serve(args.new, repo, args.store, new_calls)
        old_ctx, briefs, alls = old[:n], new[:n], new[n:2 * n]
        parts = [new[2 * n + i * k:2 * n + (i + 1) * k] for i in range(n)]
        for a, b in zip(old_ctx, alls):
            agree["all_same" if a == b else "all_different"] += 1
        for a, b in zip(old[n:], new[2 * n + n * k:]):
            agree["other_same" if a == b else "other_different"] += 1
        h_old, h_brief, h_parts = set(), set(), set()
        for i in range(n):
            h_old |= held(old_ctx[i], t)
            h_brief |= held(briefs[i], t)
            h_parts |= held(briefs[i], t).union(*(held(p, t) for p in parts[i]))
        rows.append(dict(run=rid, calls=n, old_tokens=[tok(x) for x in old_ctx],
                         brief_tokens=[tok(x) for x in briefs],
                         parts_tokens=[sum(tok(p) for p in ps) for ps in parts],
                         truth=len(t.get("truth") or t.get("truth_tests")), held_old=len(h_old),
                         held_brief=len(h_brief & h_old), held_parts=len(h_parts & h_old),
                         held_parts_any=len(h_parts)))
        print(json.dumps(rows[-1]), file=sys.stderr, flush=True)
        shutil.rmtree(d)
    col = lambda k: [x for r in rows for x in r[k]]  # noqa: E731
    stat = lambda xs: dict(mean=round(statistics.mean(xs)), median=statistics.median(xs),  # noqa: E731
                           max=max(xs), total=sum(xs))
    total = lambda k: sum(r[k] for r in rows)  # noqa: E731
    summary = dict(runs=len(rows), context_calls=len(col("old_tokens")),
                   old_tokens=stat(col("old_tokens")), brief_tokens=stat(col("brief_tokens")),
                   brief_and_all_parts_tokens=stat([a + b for a, b in zip(col("brief_tokens"),
                                                                           col("parts_tokens"))]),
                   **agree, truth=total("truth"), held_by_old=total("held_old"),
                   of_those_in_a_brief=total("held_brief"),
                   of_those_in_a_brief_or_its_parts=total("held_parts"),
                   in_a_brief_or_its_parts=total("held_parts_any"))
    print(json.dumps(summary, indent=1))
    if args.out:
        with open(args.out, "w") as f:
            json.dump(dict(summary=summary, runs=rows), f, indent=1, sort_keys=True)
            f.write("\n")


def same(args, tasks, runs):
    same_n = diff = 0
    for ev in runs:
        rid = ev.split("/")[-3]
        t = tasks.get(rid.split(".")[0])
        calls = calls_of(ev)
        if not t or not calls:
            continue
        d = checkout(t, rid)
        a = serve(args.old, os.path.join(d, "repo"), os.path.join(d, "store-old"), calls)
        b = serve(args.new, os.path.join(d, "repo"), os.path.join(d, "store-new"), calls)
        for (tool, arg), x, y in zip(calls, a, b):
            if x == y:
                same_n += 1
            else:
                diff += 1
                print(f"{rid} {tool} {json.dumps(arg)}: differs ({len(x or '')} vs {len(y or '')} bytes)")
        shutil.rmtree(d)
    print(f"same {same_n}, different {diff}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tasks", required=True)
    ap.add_argument("--old", required=True)
    ap.add_argument("--new", required=True)
    ap.add_argument("--runs", type=int, default=12)
    ap.add_argument("--runs-dir", default=os.path.join(harness.S, "runs"))
    ap.add_argument("--brief", action="store_true")
    ap.add_argument("--store")
    ap.add_argument("--out")
    args = ap.parse_args()
    tasks = {}
    for f in args.tasks.split(","):
        tasks.update({t["id"]: t for t in json.load(open(f))["tasks"]})
    runs = sorted(glob.glob(os.path.join(args.runs_dir, "*.with.*", "log", "events.jsonl")))
    runs = runs[:args.runs]
    if args.brief:
        if not args.store:
            sys.exit("--brief needs --store")
        brief(args, tasks, runs)
    else:
        same(args, tasks, runs)


if __name__ == "__main__":
    main()
