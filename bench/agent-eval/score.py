#!/usr/bin/env python3
"""Scores the agent runs of harness.py: with nanoanalyzer's MCP against without.

Localization (v1 `loc`, v2 `issue`): an answered item matches a truth item when the file is
the same and the last segment of the name is the same; among several, the one whose container
the answer names wins. Each item matches at most once. Fix tasks (v1 `fix`): success as
harness.py measured it. Signature changes (v2 `sig`): success is `cargo check` passing with
every truth item changed; `updated` is the share of truth items changed. Tests (v2 `tests`):
recall of the failing tests (see harness.score_tests) and the number of tests named.

Means per arm with 95% bootstrap intervals over tasks (10000 resamples, seed 7), and the mean
paired difference per task, resampled the same way: with minus without (v1); old, new minus
without and new minus old (v2).

usage:
  score.py --results DIR [--save] [--v2]   reads DIR/*.json, writes results(-v2).jsonl, prints
                                           tables, with --save the baseline
  score.py --check                         rescores the committed results.jsonl and
                                           results-v2.jsonl against their baselines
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
RESULTS2 = os.path.join(HERE, "results-v2.jsonl")
BASELINE2 = os.path.join(HERE, "baseline-v2.json")
# Arms, and the paired differences reported, per version.
V1 = (("with", "without"), (("with", "without"),))
V2 = (("without", "old", "new"), (("old", "without"), ("new", "without"), ("new", "old")))
KEEP = ("id", "task", "kind", "arm", "rep", "slot", "agent", "model", "effort", "na_commit", "wall_s", "lock_wait_s",
        "work_s", "rc", "timed_out", "input_tokens", "cached_input_tokens", "output_tokens",
        "reasoning_tokens", "turns", "commands", "mcp_calls", "mcp_errors", "mcp_bytes", "mcp_tools",
        "test_runs", "tests_run", "outside_reads", "spawns", "patches", "answer", "success",
        "truth_failed", "n_regressions", "diff_lines", "load", "cargo", "bypass", "mcp_parts",
        "check_rc", "check_errors", "missing", "updated", "n_truth")


def tasks():
    out = {}
    for f in ("loc-tasks.json", "fix-tasks.json", "issue-tasks.json", "sig-tasks.json",
              "tests-tasks.json"):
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
    if rec["kind"] in ("loc", "issue"):
        p, r, f1, n, _ = score_loc(rec.get("answer"), task["truth"])
        m.update(precision=p, recall=r, f1=f1, answered=n)
    elif rec["kind"] == "fix":
        m.update(success=1.0 if rec.get("success") else 0.0, test_runs=rec["test_runs"],
                 tests_run=rec["tests_run"])
    elif rec["kind"] == "sig":
        m.update(success=1.0 if rec.get("success") else 0.0,
                 check_ok=1.0 if rec.get("check_rc") == 0 else 0.0,
                 updated=rec["updated"] / rec["n_truth"])
    else:
        from harness import score_tests
        r, named, _ = score_tests(rec.get("answer"), task["truth_tests"])
        m.update(recall=r, named=named)
    if rec["kind"] in ("issue", "sig", "tests"):
        m["mcp_tokens"] = (rec.get("mcp_bytes") or 0) / 4
    return m


def mean(xs):
    return sum(xs) / len(xs) if xs else float("nan")


def boot(by_task, stat, n=10000, seed=7):
    """95% interval of `stat` over tasks resampled with replacement."""
    rng = random.Random(seed)
    keys = sorted(by_task)
    vals = sorted(stat([by_task[rng.choice(keys)] for _ in keys]) for _ in range(n))
    return vals[int(0.025 * n)], vals[int(0.975 * n) - 1]


def summarize(recs, all_tasks, version=V1):
    arms, pairs = version
    out = {}
    for kind in ("loc", "fix", "issue", "sig", "tests"):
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
        every = {t: a for t, a in per.items() if all(arm in a for arm in arms)}
        rows = {}
        for k in names:
            row = {}
            for arm in arms:
                tm = {t: mean(a[arm][k]) for t, a in every.items()}
                row[arm] = mean(list(tm.values()))
                row[arm + "_ci"] = boot(tm, lambda v: mean(v))
            for x, y in pairs:
                key = "diff" if version is V1 else f"{x}-{y}"
                dm = {t: mean(a[x][k]) - mean(a[y][k]) for t, a in every.items()}
                row[key] = mean(list(dm.values()))
                row[key + "_ci"] = boot(dm, lambda v: mean(v))
            rows[k] = {x: (round(y, 4) if isinstance(y, float) else [round(z, 4) for z in y])
                       for x, y in row.items()}
        out[kind] = dict(tasks=len(every), runs=len(rs), metrics=rows)
    return out


def table(summary, version=V1):
    arms, pairs = version
    keys = list(arms) + ["diff" if version is V1 else f"{x}-{y}" for x, y in pairs]
    heads = [a.capitalize() for a in arms] + [
        f"{x.capitalize()} − {y}" for x, y in pairs]
    lines = []
    for kind, s in summary.items():
        lines.append(f"## {kind}: {s['tasks']} tasks, {s['runs']} runs")
        lines.append("| Metric | " + " | ".join(heads) + " |")
        lines.append("| --- " * (len(heads) + 1) + "|")
        for k, r in s["metrics"].items():
            big = max(abs(r[a]) for a in arms) >= 10
            f = (lambda v: f"{v:,.0f}") if big else (lambda v: f"{v:.3f}")
            cells = [f"{f(r[c])} [{f(r[c + '_ci'][0])}, {f(r[c + '_ci'][1])}]" for c in keys]
            lines.append(f"| {k} | " + " | ".join(cells) + " |")
        lines.append("")
    return "\n".join(lines)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--results")
    ap.add_argument("--save", action="store_true")
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--v2", action="store_true")
    args = ap.parse_args()
    all_tasks = tasks()
    sets = [(RESULTS, BASELINE, V1), (RESULTS2, BASELINE2, V2)]
    if args.results:
        sets = [sets[1] if args.v2 else sets[0]]
    failed = False
    for results, baseline, version in sets:
        if args.results:
            recs = []
            for f in sorted(os.listdir(args.results)):
                if f.endswith(".json"):
                    r = json.load(open(os.path.join(args.results, f)))
                    recs.append({k: r.get(k) for k in KEEP if k in r or version is V1})
            if args.save:
                with open(results, "w") as f:
                    for r in recs:
                        f.write(json.dumps(r, sort_keys=True).replace(os.path.expanduser("~"), "~") + "\n")
        elif os.path.exists(results):
            recs = [json.loads(line) for line in open(results)]
        else:
            continue
        summary = summarize(recs, all_tasks, version)
        print(table(summary, version))
        name = os.path.basename(baseline)
        if args.check:
            base = json.load(open(baseline))
            if base != json.loads(json.dumps(summary)):
                print(f"score.py --check: the scores differ from {name}", file=sys.stderr)
                failed = True
            else:
                print(f"check: matches {name}")
        elif args.save:
            with open(baseline, "w") as f:
                json.dump(summary, f, indent=1, sort_keys=True)
                f.write("\n")
    if failed:
        sys.exit(1)


if __name__ == "__main__":
    main()
