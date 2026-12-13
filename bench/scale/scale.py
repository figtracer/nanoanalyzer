#!/usr/bin/env python3
"""Scale run of nanoanalyzer on one repository: cold and warm index, queries, a history of
first-parent commits indexed one after another into one store, and item-diff over long ranges.
Prints one JSON object per measurement. Counters come from `--stats` and
NANOANALYZER_COUNTERS; wall time and peak RSS come from os.wait4 and are only as good as the
machine. Standard library only."""

import argparse, hashlib, json, os, re, shutil, subprocess, sys, tempfile, time

COUNTERS = re.compile(
    r"counters: store reads (\d+) \((\d+) bytes\), misses (\d+), writes (\d+) \((\d+) bytes\); "
    r"git objects read (\d+) \((\d+) bytes\); parse processes (\d+)")
DERIVE = re.compile(r"derive: blobs parsed (\d+), reused (\d+); nodes built (\d+), reused (\d+)")
QUERY = re.compile(r"query: nodes read (\d+), outlines read (\d+), blobs read (\d+)")
DIFF = re.compile(r"diff: nodes read (\d+), outlines read (\d+)")


def run(bin, repo, store, args):
    env = dict(os.environ, NANOANALYZER_STORE=store, NANOANALYZER_COUNTERS="1")
    t0 = time.monotonic()
    p = subprocess.Popen([bin, "-C", repo, "--stats", *args], env=env,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    out, err = p.communicate()
    wall = time.monotonic() - t0
    err = err.decode(errors="replace")
    rec = {"args": args, "status": p.returncode, "wall_s": round(wall, 3)}
    for name, rx, keys in [
        ("counters", COUNTERS, ["store_reads", "store_read_bytes", "store_misses", "store_writes",
                                "store_write_bytes", "git_objects", "git_bytes", "parse_processes"]),
        ("derive", DERIVE, ["blobs_parsed", "blobs_reused", "nodes_built", "nodes_reused"]),
        ("query", QUERY, ["nodes_read", "outlines_read", "blobs_read"]),
        ("diff", DIFF, ["nodes_read", "outlines_read"]),
    ]:
        m = rx.search(err)
        if m:
            rec[name] = dict(zip(keys, map(int, m.groups())))
    m = re.search(r"maxrss_kb (\d+)", err)
    if m:
        rec["maxrss_kb"] = int(m.group(1))
    if p.returncode != 0:
        rec["stderr"] = err[-2000:]
    rec["stdout_lines"] = out.count(b"\n")
    return rec, out


def store_size(store):
    out = {}
    for space in ("outline", "symtree", "names"):
        n = b = 0
        distinct = {}
        for root in os.listdir(store) if os.path.isdir(store) else []:
            for d, _, fs in os.walk(os.path.join(store, root, space)):
                for f in fs:
                    data = open(os.path.join(d, f), "rb").read()
                    n += 1
                    b += len(data)
                    distinct.setdefault(hashlib.sha256(data).digest(), len(data))
        out[space] = {"records": n, "bytes": b, "distinct": len(distinct),
                      "distinct_bytes": sum(distinct.values())}
    return out


def emit(obj):
    print(json.dumps(obj), flush=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--repo", required=True)
    ap.add_argument("--name", required=True)
    ap.add_argument("--rev", default="HEAD")
    ap.add_argument("--history", type=int, default=0, help="first-parent commits to index in order")
    ap.add_argument("--diff", action="append", default=[], help="FROM..TO range for item-diff")
    ap.add_argument("--ident", action="append", default=[], help="identifier for defs and refs")
    ap.add_argument("--work", default=tempfile.gettempdir())
    a = ap.parse_args()
    bin = os.path.abspath(a.bin)
    wrap = os.path.join(a.work, "rss-wrap")
    with open(wrap, "w") as f:
        # GNU time prints the peak RSS of the command, children included, in KB.
        f.write('#!/bin/sh\nexec /usr/bin/time -f "maxrss_kb %%M" "%s" "$@"\n' % bin)
    os.chmod(wrap, 0o755)
    if sys.platform.startswith("linux") and os.path.exists("/usr/bin/time"):
        bin = wrap

    def store(tag):
        path = os.path.join(a.work, f"store-{a.name}-{tag}")
        if os.path.exists(path):
            shutil.rmtree(path)
        return path

    files = subprocess.run(["git", "-C", a.repo, "ls-tree", "-r", "--name-only", a.rev],
                           capture_output=True, text=True, check=True).stdout.split()
    emit({"repo": a.name, "rev": subprocess.run(["git", "-C", a.repo, "rev-parse", a.rev],
          capture_output=True, text=True).stdout.strip(),
          "rs_files": sum(f.endswith(".rs") for f in files)})

    s = store("cold")
    rec, _ = run(bin, a.repo, s, ["index", a.rev])
    emit({"repo": a.name, "step": "cold index", **rec, "store": store_size(s)})
    rec, _ = run(bin, a.repo, s, ["index", a.rev])
    emit({"repo": a.name, "step": "warm index", **rec})
    for ident in a.ident:
        for cmd in ("defs", "refs"):
            rec, _ = run(bin, a.repo, s, [cmd, a.rev, ident])
            emit({"repo": a.name, "step": f"warm {cmd}", **rec})
    rec, _ = run(bin, a.repo, s, ["symbols", a.rev, "new", "--limit", "1"])
    emit({"repo": a.name, "step": "warm symbols", **rec})

    for rng in a.diff:
        frm, to = rng.split("..")
        s = store("diff")
        rec, _ = run(bin, a.repo, s, ["item-diff", frm, to])
        emit({"repo": a.name, "step": f"cold item-diff {rng}", **rec})
        rec, _ = run(bin, a.repo, s, ["item-diff", frm, to])
        emit({"repo": a.name, "step": f"warm item-diff {rng}", **rec})

    if a.history:
        revs = subprocess.run(["git", "-C", a.repo, "rev-list", "--first-parent", "-n",
                               str(a.history), a.rev], capture_output=True, text=True,
                              check=True).stdout.split()[::-1]
        s = store("history")
        totals = {}
        per = []
        for i, r in enumerate(revs):
            rec, _ = run(bin, a.repo, s, ["index", r])
            c = rec.get("counters", {})
            d = rec.get("derive", {})
            row = {"i": i, "rev": r[:10], "wall_s": rec["wall_s"], "maxrss_kb": rec.get("maxrss_kb"),
                   **{k: c.get(k, 0) for k in ("store_writes", "store_write_bytes", "store_reads",
                                               "store_read_bytes", "git_objects")},
                   **{k: d.get(k, 0) for k in ("blobs_parsed", "nodes_built")}}
            per.append(row)
            if i == 0:
                emit({"repo": a.name, "step": "history first", **row})
                continue
            for k, v in row.items():
                if isinstance(v, (int, float)) and k != "i":
                    totals[k] = totals.get(k, 0) + v
        emit({"repo": a.name, "step": f"history {len(revs) - 1} commits after the first",
              "totals": totals, "store": store_size(s)})
        with open(os.path.join(a.work, f"history-{a.name}.jsonl"), "w") as f:
            for row in per:
                f.write(json.dumps(row) + "\n")


if __name__ == "__main__":
    main()
