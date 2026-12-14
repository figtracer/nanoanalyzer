#!/usr/bin/env python3
"""Scores the agent runs of harness.py: with nanoanalyzer's MCP against without.

Localization: an answered item matches a truth item when the file is the same and the last
segment of the name is the same; among several, the one whose container the answer names wins.
Each item matches at most once. Fix tasks: success as harness.py measured it.

Means per arm with 95% bootstrap intervals over tasks (10000 resamples, seed 7), and the mean
paired difference (with minus without) per task, resampled the same way.

usage:
  score.py --results DIR [--save]   reads DIR/*.json, writes results.jsonl, prints tables
  score.py --check                  rescores the committed results.jsonl against baseline.json
"""

import argparse
import json
import os
import random
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
RESULTS = os.path.join(HERE, "results.jsonl")
BASELINE = os.path.join(HERE, "baseline.json")
KEEP = ("id", "task", "kind", "arm", "rep", "slot", "agent", "model", "effort", "na_commit", "wall_s", "lock_wait_s",
        "work_s", "rc", "timed_out", "input_tokens", "cached_input_tokens", "output_tokens",
        "reasoning_tokens", "turns", "commands", "mcp_calls", "mcp_errors", "mcp_bytes", "mcp_tools",
        "test_runs", "tests_run", "outside_reads", "spawns", "patches", "answer", "success",
        "truth_failed", "n_regressions", "diff_lines", "load", "cargo")


def tasks():
    out = {}
    for f in ("loc-tasks.json", "fix-tasks.json"):
        p = os.path.join(HERE, f)
        if os.path.exists(p):
            out.update({t["id"]: t for t in json.load(open(p))["tasks"]})
    return out


def leaf_and_container(name):
    """`(last segment, container text)` of an item name, without generics, spaces or `impl`."""
    n = re.sub(r"\s+", "", name)
    n = re.sub(r"^(impl|fn|struct|enum|trait|type|const|static|mod)(?=[A-Z_a-z<])", "", n)
    depth, out = 0, []
    for ch in n:
        if ch == "<" and out and (out[-1].isalnum() or out[-1] == "_"):
            depth += 1
        elif ch == ">" and depth:
            depth -= 1
        elif not depth:
            out.append(ch)
    n = "".join(out).rstrip("()")
    parts = n.split("::")
    return parts[-1], "::".join(parts[:-1])


def norm_file(f):
    f = f.strip().lstrip("./")
    m = re.search(r"/repo/(.*)$", f)
    return m.group(1) if m else f.split(":")[0]


def score_loc(answer, truth):
    """`(precision, recall, f1, answered, matched)`."""
    ans = {(norm_file(a["file"]), a["item"].strip()) for a in (answer or {}).get("items", [])}
    free = [(t["file"], *leaf_and_container(t["name"])) for t in truth]
    matched = 0
    for f, item in sorted(ans):
        leaf, cont = leaf_and_container(item)
        cands = [i for i, (tf, tl, _) in enumerate(free) if tf == f and tl == leaf]
        if not cands:
            continue
        last = cont.split("::")[-1] if cont else ""
        best = next((i for i in cands if last and last in free[i][2]), cands[0])
        free.pop(best)
        matched += 1
    p = matched / len(ans) if ans else 0.0
    r = matched / len(truth) if truth else 1.0
    f1 = 2 * p * r / (p + r) if p + r else 0.0
    return p, r, f1, len(ans), matched


def metrics(rec, task):
    m = dict(tokens=rec["input_tokens"] + rec["output_tokens"],
             uncached=rec["input_tokens"] - rec["cached_input_tokens"] + rec["output_tokens"],
             output=rec["output_tokens"], time=rec["work_s"],
             calls=rec["commands"] + rec["mcp_calls"], mcp=rec["mcp_calls"])
    if rec["kind"] == "loc":
        p, r, f1, n, _ = score_loc(rec.get("answer"), task["truth"])
        m.update(precision=p, recall=r, f1=f1, answered=n)
    else:
        m.update(success=1.0 if rec.get("success") else 0.0, test_runs=rec["test_runs"],
                 tests_run=rec["tests_run"])
    return m


def mean(xs):
    return sum(xs) / len(xs) if xs else float("nan")


def boot(by_task, stat, n=10000, seed=7):
    """95% interval of `stat` over tasks resampled with replacement."""
    rng = random.Random(seed)
    keys = sorted(by_task)
    vals = sorted(stat([by_task[rng.choice(keys)] for _ in keys]) for _ in range(n))
    return vals[int(0.025 * n)], vals[int(0.975 * n) - 1]


def summarize(recs, all_tasks):
    out = {}
    for kind in ("loc", "fix"):
        rs = [r for r in recs if r["kind"] == kind]
        if not rs:
            continue
        names = list(metrics(rs[0], all_tasks[rs[0]["task"]]))
        per = {}  # task -> arm -> metric -> [values]
        for r in rs:
            m = metrics(r, all_tasks[r["task"]])
            d = per.setdefault(r["task"], {}).setdefault(r["arm"], {})
            for k, v in m.items():
                d.setdefault(k, []).append(v)
        both = {t: a for t, a in per.items() if "with" in a and "without" in a}
        rows = {}
        for k in names:
            row = {}
            for arm in ("with", "without"):
                tm = {t: mean(a[arm][k]) for t, a in both.items()}
                row[arm] = mean(list(tm.values()))
                row[arm + "_ci"] = boot(tm, lambda v: mean(v))
            dm = {t: mean(a["with"][k]) - mean(a["without"][k]) for t, a in both.items()}
            row["diff"] = mean(list(dm.values()))
            row["diff_ci"] = boot(dm, lambda v: mean(v))
            rows[k] = {x: (round(y, 4) if isinstance(y, float) else [round(z, 4) for z in y])
                       for x, y in row.items()}
        out[kind] = dict(tasks=len(both), runs=len(rs), metrics=rows)
    return out


def table(summary):
    lines = []
    for kind, s in summary.items():
        lines.append(f"## {kind}: {s['tasks']} tasks, {s['runs']} runs")
        lines.append("| Metric | With | Without | With − without |")
        lines.append("| --- | --- | --- | --- |")
        for k, r in s["metrics"].items():
            f = (lambda v: f"{v:.3f}") if max(abs(r["with"]), abs(r["without"])) < 10 else (lambda v: f"{v:,.0f}")
            lines.append(f"| {k} | {f(r['with'])} [{f(r['with_ci'][0])}, {f(r['with_ci'][1])}] "
                         f"| {f(r['without'])} [{f(r['without_ci'][0])}, {f(r['without_ci'][1])}] "
                         f"| {f(r['diff'])} [{f(r['diff_ci'][0])}, {f(r['diff_ci'][1])}] |")
        lines.append("")
    return "\n".join(lines)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--results")
    ap.add_argument("--save", action="store_true")
    ap.add_argument("--check", action="store_true")
    args = ap.parse_args()
    all_tasks = tasks()
    if args.results:
        recs = []
        for f in sorted(os.listdir(args.results)):
            if f.endswith(".json"):
                r = json.load(open(os.path.join(args.results, f)))
                recs.append({k: r.get(k) for k in KEEP})
        if args.save:
            with open(RESULTS, "w") as f:
                for r in recs:
                    f.write(json.dumps(r, sort_keys=True).replace(os.path.expanduser("~"), "~") + "\n")
    else:
        recs = [json.loads(line) for line in open(RESULTS)]
    summary = summarize(recs, all_tasks)
    print(table(summary))
    if args.check:
        base = json.load(open(BASELINE))
        if base != json.loads(json.dumps(summary)):
            sys.exit("score.py --check: the scores differ from baseline.json")
        print("check: matches baseline.json")
    elif args.save:
        with open(BASELINE, "w") as f:
            json.dump(summary, f, indent=1, sort_keys=True)
            f.write("\n")


if __name__ == "__main__":
    main()
