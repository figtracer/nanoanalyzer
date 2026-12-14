#!/usr/bin/env python3
"""MCP servers head to head: answer quality of `context` at equal token budgets, and the
latency of tool calls, for nanoanalyzer and, with --sem, sem.

Both servers run over stdio, one process each, and answer the same calls in the same order.
Each budget has a session of its own; the first starts on an empty store or index.

- quality: N functions (fixed seed) that a rust-analyzer SCIP index defines once, with a body
  and a caller. Truth callers are the functions around the references to the function (SCIP
  enclosing ranges, `use` lines left out); truth callees are the repository functions that
  SCIP references inside its range. The context holds one when it names a function of that
  name in that file, the rule for both tools since sem gives no lines; for nanoanalyzer a
  source block that holds the line counts too. Reported per budget: mean recall of callers
  and of callees over the functions, the share where the target's source is there, and the
  tokens returned (bytes / 4 for both). sem is asked by name and file; when the name has
  several candidates it is asked again for the nearest one, as an agent would.
- tests: rows of mutants.tsv, functions that the impact benchmark mutated at a commit, with
  the tests that then failed. A failing test counts when the context names a test of that
  name, or (nanoanalyzer) lists a `tests` filter that selects it. sem reads a checkout, so
  the clone is checked out at each commit and put back at the end.
- brief: nanoanalyzer's `context` answers the brief by default; the numbers per budget ask
  for `part: all` (every part, ranked and cut to the budget), and the `brief` rows ask with no
  part and no budget: what the first answer holds, and its tokens.
- latency: wall time of each call, p50 and p99: `callers` and `context`, the first call of
  the first session (it builds the store or index) apart, and the start of a server.

usage: score.py --repo DIR --scip FILE --name NAME [--bin PATH] [--sem PATH] [--n 30]
                [--budgets 2000,8000] [--out DIR] [--check | --save]

--check compares nanoanalyzer's numbers with baseline.json: none may fall by more than 0.005.
--save writes them there. The clone must
be at the revision that the index was built from, and sem writes into its `.git`: use a copy.
sem starts a daemon per clone; the script stops the ones that it started. Python 3 standard
library only.
"""

import argparse
import json
import os
import random
import re
import select
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from collections import defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import benchlib  # noqa: E402

BASELINE = os.path.join(HERE, "baseline.json")
MUTANTS = os.path.join(HERE, "mutants.tsv")
# How far a number may fall under the baseline before --check fails.
TOLERANCE = 0.005
FN_KINDS = {17, 26, 70, 80}  # function, method, trait method, associated function
FN_NAME = re.compile(r"([A-Za-z_][A-Za-z0-9_]*)\(\)\.$")
IMPORT = re.compile(r"^\s*(pub(\([^)]*\))?\s+)?use\s")
SEM_ENV = dict(DO_NOT_TRACK="1", SEM_NO_TELEMETRY="1", SEM_NO_UPDATE_CHECK="1")
DEADLINE = 600
# nanoanalyzer: `(fn, path:line)`; sem: `(path:start-end, ~N tokens)`.
NANO_PLACE = re.compile(r"^  (\S+?)(?: \([^)]*\))?  \((?:[a-z_ ]+), ([^\s():]+):(\d+)\)", re.M)
NANO_SOURCE = re.compile(r"^## .+?  ([^\s:]+):(\d+)\n((?:(?!## |# ).*\n)*)", re.M)
# sem: `── role · name · path · N tok`; with several candidates, `exact ID: <id> (line N), ...`.
SEM_ENTRY = re.compile(r"^── \w+ · (?:\w+ )?(\w+)(?: \(\w+\))? · (\S+) · \d+ tok", re.M)
SEM_CANDIDATE = re.compile(r"(?:exact ID: |, )(.+?) \(line (\d+)\)")


def read_scip(path):
    """`(relative path, [(symbol, line, end line, roles, enclosing (start, end) or None)],
    kinds)` of each document; lines are 1-based."""
    with open(path, "rb") as f:
        data = f.read()
    docs = []
    for f, _, v in benchlib._fields(data):
        if f != 2:
            continue
        rel, occs, kinds = "", [], {}
        for g, _, w in benchlib._fields(v):
            if g == 1:
                rel = w.decode()
            elif g == 2:
                rng, enc, sym, roles = [], [], "", 0
                for h, hwt, x in benchlib._fields(w):
                    if h == 1:
                        rng += benchlib._packed(x) if hwt == 2 else [x]
                    elif h == 2:
                        sym = x.decode()
                    elif h == 3:
                        roles = x
                    elif h == 7:
                        enc += benchlib._packed(x) if hwt == 2 else [x]
                enclosing = None
                if len(enc) == 3:
                    enclosing = (enc[0] + 1, enc[0] + 1)
                elif len(enc) == 4:
                    enclosing = (enc[0] + 1, enc[2] + 1)
                occs.append((sym, rng[0] + 1, roles, enclosing))
            elif g == 3:
                sym, kind = "", 0
                for h, _, x in benchlib._fields(w):
                    if h == 1:
                        sym = x.decode()
                    elif h == 5:
                        kind = x
                kinds[sym] = kind
        docs.append((rel, occs, kinds))
    return docs


class Truth:
    def __init__(self, repo, scip):
        self.kinds = {}
        self.defs = defaultdict(list)  # symbol -> [(path, line, (start, end))]
        self.refs = defaultdict(list)  # symbol -> [(path, line)]
        self.fns = defaultdict(list)  # path -> [(start, end, symbol)]
        self.at = defaultdict(list)  # path -> [(line, symbol)] references
        for rel, occs, kinds in read_scip(scip):
            self.kinds.update(kinds)
            with open(os.path.join(repo, rel), encoding="utf-8", errors="replace") as f:
                lines = f.read().split("\n")
            for sym, line, roles, enc in occs:
                if not sym or sym.startswith("local "):
                    continue
                if roles & 1:
                    self.defs[sym].append((rel, line, enc))
                elif line <= len(lines) and not IMPORT.match(lines[line - 1]):
                    self.refs[sym].append((rel, line))
                    self.at[rel].append((line, sym))
        for sym, ds in self.defs.items():
            if self.kinds.get(sym, 0) in FN_KINDS:
                for rel, line, enc in ds:
                    if enc:
                        self.fns[rel].append((enc[0], enc[1], sym))

    def around(self, path, line):
        """The innermost function whose range holds a line."""
        best = None
        for start, end, sym in self.fns.get(path, ()):
            if start <= line <= end and (best is None or end - start < best[1] - best[0]):
                best = (start, end, sym)
        return best and best[2]

    def place(self, sym):
        rel, line, _ = self.defs[sym][0]
        m = FN_NAME.search(sym)
        return rel, line, m.group(1) if m else ""

    def callers(self, sym):
        out = {self.around(p, l) for p, l in self.refs[sym]}
        return {self.place(s) for s in out
                if s and s != sym and len(self.defs[s]) == 1 and FN_NAME.search(s)}

    def callees(self, sym):
        rel, _, (start, end) = self.defs[sym][0]
        out = set()
        for line, s in self.at[rel]:
            if (start <= line <= end and s != sym and self.kinds.get(s, 0) in FN_KINDS
                    and len(self.defs.get(s, ())) == 1 and FN_NAME.search(s)):
                out.add(self.place(s))
        return out


def samples(truth, n):
    """`(name, path, line, callers, callees)` of up to `n` functions."""
    out = []
    for sym in sorted(truth.defs):
        m = FN_NAME.search(sym)
        ds = truth.defs[sym]
        if truth.kinds.get(sym, 0) not in FN_KINDS or not m or len(ds) != 1 or not ds[0][2]:
            continue
        rel, line, (start, end) = ds[0]
        callers = truth.callers(sym)
        if end > start and callers:
            out.append((m.group(1), rel, line, callers, truth.callees(sym)))
    return random.Random(1).sample(out, min(n, len(out)))


class Server:
    """One MCP server over stdio."""

    def __init__(self, cmd, cwd, env):
        self.p = subprocess.Popen(cmd, cwd=cwd, env=env, stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.id = 0
        self.request("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                    "clientInfo": {"name": "bench", "version": "1"}})
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def send(self, msg):
        self.p.stdin.write((json.dumps(msg) + "\n").encode())
        self.p.stdin.flush()

    def request(self, method, params):
        self.id += 1
        self.send({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params})
        while True:
            ready, _, _ = select.select([self.p.stdout], [], [], DEADLINE)
            if not ready:
                self.close()
                sys.exit(f"no answer to {method} in {DEADLINE} s")
            msg = json.loads(self.p.stdout.readline())
            if msg.get("id") == self.id:
                return msg

    def call(self, tool, args):
        """The text of a tool call, whether it failed, and its wall time in seconds."""
        t = time.perf_counter()
        msg = self.request("tools/call", {"name": tool, "arguments": args})
        secs = time.perf_counter() - t
        result = msg.get("result") or {}
        text = "".join(c.get("text", "") for c in result.get("content", []))
        return text, bool(result.get("isError")) or "error" in msg, secs

    def close(self):
        self.p.stdin.close()
        try:
            self.p.wait(timeout=60)
        except subprocess.TimeoutExpired:
            self.p.kill()


def sem_daemons(clone):
    """The sem processes that run in the clone: the daemons that this script started."""
    out = subprocess.run(["pgrep", "-f", "sem mcp"], capture_output=True, text=True).stdout
    pids = []
    for pid in out.split():
        cwd = subprocess.run(["lsof", "-a", "-p", pid, "-d", "cwd", "-Fn"],
                             capture_output=True, text=True).stdout
        if f"n{os.path.realpath(clone)}\n" in cwd + "\n":
            pids.append(int(pid))
    return pids


def stop_sem(clone):
    for pid in sem_daemons(clone):
        os.kill(pid, signal.SIGTERM)
    time.sleep(0.5)


class Tool:
    """One engine: how to start its server and phrase its calls."""

    def __init__(self, kind, binary, clone, home):
        self.kind, self.binary, self.clone, self.home = kind, binary, clone, home

    def start(self, cold):
        if self.kind == "nano":
            if cold:
                shutil.rmtree(self.home, ignore_errors=True)
            env = dict(os.environ, NANOANALYZER_STORE=self.home)
            return Server([self.binary, "-C", self.clone, "mcp"], self.clone, env)
        stop_sem(self.clone)
        if cold:
            shutil.rmtree(os.path.join(self.clone, ".git", "sem"), ignore_errors=True)
            shutil.rmtree(self.home, ignore_errors=True)
        os.makedirs(self.home, exist_ok=True)
        env = dict(os.environ, HOME=self.home, **SEM_ENV)
        return Server([self.binary, "mcp"], self.clone, env)

    def stop(self, server):
        server.close()
        if self.kind == "sem":
            stop_sem(self.clone)

    def budgets(self, budgets):
        """The budgets asked: for nanoanalyzer also `brief`, its first answer."""
        return budgets + ["brief"] if self.kind == "nano" else budgets

    def context(self, server, name, path, line, budget, rev=None):
        if self.kind == "nano":
            args = {"target": f"{path}:{line}"}
            if budget != "brief":
                args.update(budget=budget, part="all")
            if rev:
                args["rev"] = rev
            return server.call("context", args)
        args = {"query": name, "file": path, "mode": "context", "token_budget": budget,
                "fresh": True}
        return self.sem_call(server, args, line)

    def callers(self, server, name, path, line):
        if self.kind == "nano":
            return server.call("callers", {"item": name})
        return self.sem_call(server, {"query": name, "file": path, "mode": "callers"}, line)

    def sem_call(self, server, args, line):
        """A sem call. When the name has several candidates, a second call asks for the one
        that starts nearest at or before the line, as an agent would; the time is the sum."""
        text, err, secs = server.call("sem_find", args)
        found = [(int(at), full) for full, at in SEM_CANDIDATE.findall(text)]
        if "ambiguous" in text and found:
            at, full = max((f for f in found if f[0] <= line), default=min(found))
            text, err, more = server.call("sem_find", dict(args, query=full))
            secs += more
        return text, err, secs

    def covers(self, text):
        """A function that says whether the text holds an entity `(path, line, name)`: one
        of that name in that file, for both tools, as sem gives no lines; for nanoanalyzer
        also a source block that holds the line."""
        if self.kind == "nano":
            entries = {(p, item.rsplit("::", 1)[-1]) for item, p, _ in NANO_PLACE.findall(text)}
            # A source block holds its item, and the functions declared inside it.
            blocks = [(p, int(a), int(a) + body.count("\n")) for p, a, body
                      in NANO_SOURCE.findall(text)]
            return lambda p, line, name: (p, name) in entries or any(
                q == p and a <= line < b for q, a, b in blocks)
        entries = {(p, n) for n, p in SEM_ENTRY.findall(text)}
        return lambda p, line, name: (p, name) in entries

    def selects(self, text):
        """A function that says whether the text names a test `package::target$path`: by a
        filter that `tests` prints (nanoanalyzer), or by its name (both)."""
        names = set(re.findall(r"\b(?:fn|function|method) (\w+)\b", text))
        names |= set(re.findall(r"(?:^|\s)[\w:]*::(\w+) ->", text, re.M))
        filters = []
        if self.kind == "nano":
            section = None
            for line in text.split("\n"):
                if line.startswith("## "):
                    section = line[3:]
                elif section in ("tests", "possible tests") and line.startswith("  ") \
                        and not line.startswith("      "):
                    words = line[2:].split("  ")[0].split()
                    if len(words) >= 3:
                        filters.append((words[0], words[1:-1], words[-1]))

        def selects(test):
            head, _, path = test.partition("$")
            package, _, target = head.partition("::")
            if path.split("::")[-1] in names:
                return True
            for pkg, bin, what in filters:
                if pkg != package:
                    continue
                if bin == ["lib"]:
                    if target != pkg.replace("-", "_"):
                        continue
                elif bin[-1:] != [target]:
                    continue
                if what == "(all)" or what == path or (
                        what.endswith("::*") and path.startswith(what[:-1])):
                    return True
            return False
        return selects


def covered(covers, want):
    """The truth entities that the text holds."""
    return [w for w in want if covers(*w)]


def pct(values, q):
    values = sorted(values)
    if not values:
        return None
    return round(values[min(len(values) - 1, int(q * len(values)))] * 1000, 2)


def quality(tool, fns, budgets, out_dir):
    """Recall and tokens of `context` per budget, and the latency of every call. Each budget
    has its own session, as sem answers a repeated entity of a session in one line; the first
    session starts on an empty store or index."""
    c = defaultdict(float)
    times = defaultdict(list)
    for n, b in enumerate(tool.budgets(budgets)):
        t = time.perf_counter()
        server = tool.start(cold=n == 0)
        times["start_cold" if n == 0 else "start_warm"].append(time.perf_counter() - t)
        for i, (name, path, line, callers, callees) in enumerate(fns):
            text, err, secs = tool.callers(server, name, path, line)
            times["first_call" if n == 0 and i == 0 else "callers"].append(secs)
            text, err, secs = tool.context(server, name, path, line, b)
            times["context"].append(secs)
            if out_dir:
                with open(os.path.join(out_dir, f"{tool.kind}-{b}-{i}.txt"), "w") as f:
                    f.write(text)
            covers = tool.covers(text)
            k = f"b{b}_"
            c[k + "calls"] += 1
            c[k + "errors"] += err
            c[k + "tokens"] += len(text.encode()) / 4
            c[k + "target"] += bool(covered(covers, [(path, line, name)]))
            # Recall per function, then the mean: a function with hundreds of callers does not
            # outweigh the others.
            c[k + "callers_found"] += len(covered(covers, callers)) / len(callers)
            if callees:
                c[k + "with_callees"] += 1
                c[k + "callees_found"] += len(covered(covers, callees)) / len(callees)
        tool.stop(server)
    out = {}
    for b in tool.budgets(budgets):
        k = f"b{b}_"
        n = c[k + "calls"] or 1
        out[f"budget_{b}"] = {
            "caller_recall": benchlib.ratio(c[k + "callers_found"], c[k + "calls"]),
            "callee_recall": benchlib.ratio(c[k + "callees_found"], c[k + "with_callees"]),
            "target_found": benchlib.ratio(c[k + "target"], c[k + "calls"]),
            "tokens_mean": round(c[k + "tokens"] / n),
            "errors": int(c[k + "errors"]),
        }
    out["latency_ms"] = {
        **{k: pct(times[k], 0.5) for k in ("start_cold", "start_warm", "first_call")},
        **{f"{k}_p50": pct(times[k], 0.5) for k in ("callers", "context")},
        **{f"{k}_p99": pct(times[k], 0.99) for k in ("callers", "context")},
    }
    return out


def tests(tool, rows, budgets, out_dir):
    """Failing tests of mutated functions that the context lists."""
    c = defaultdict(int)
    server = None
    head = None
    for i, (commit, path, fn, line, failing) in enumerate(rows):
        if tool.kind == "sem" and commit != head:
            if server:
                tool.stop(server)
            subprocess.run(["git", "-C", tool.clone, "checkout", "-q", "--force", commit],
                           check=True)
            server, head = tool.start(cold=False), commit
        elif server is None:
            server = tool.start(cold=False)
        for b in tool.budgets(budgets):
            text, err, _ = tool.context(server, fn, path, line, b, rev=commit)
            if out_dir:
                with open(os.path.join(out_dir, f"{tool.kind}-tests-{b}-{i}.txt"), "w") as f:
                    f.write(text)
            selects = tool.selects(text)
            hit = sum(selects(t) for t in failing)
            c[f"b{b}_failing"] += len(failing)
            c[f"b{b}_listed"] += hit
            c[f"b{b}_any"] += hit > 0
            c[f"b{b}_rows"] += 1
    if server:
        tool.stop(server)
    return {f"budget_{b}": {
        "rows": c[f"b{b}_rows"],
        "failing_listed": benchlib.ratio(c[f"b{b}_listed"], c[f"b{b}_failing"]),
        "rows_with_a_failing_test": benchlib.ratio(c[f"b{b}_any"], c[f"b{b}_rows"]),
    } for b in tool.budgets(budgets)}


def mutant_rows(name):
    rows = []
    for r in benchlib.read_tsv(MUTANTS):
        if r[0] == name:
            rows.append((r[1], r[2], r[3], int(r[4]), r[5].split(",")))
    return rows


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--scip", required=True)
    ap.add_argument("--name", required=True)
    ap.add_argument("--bin", default=benchlib.DEFAULT_BIN)
    ap.add_argument("--sem")
    ap.add_argument("--n", type=int, default=30)
    ap.add_argument("--budgets", default="2000,8000")
    ap.add_argument("--out")
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--save", action="store_true")
    a = ap.parse_args()
    repo = os.path.abspath(a.repo)
    budgets = [int(b) for b in a.budgets.split(",")]
    head = subprocess.run(["git", "-C", repo, "rev-parse", "HEAD"], capture_output=True,
                          text=True, check=True).stdout.strip()
    fns = samples(Truth(repo, a.scip), a.n)
    rows = mutant_rows(a.name)
    if a.out:
        os.makedirs(a.out, exist_ok=True)
    scratch = tempfile.mkdtemp(prefix="nanoanalyzer-mcp-")
    tools = [Tool("nano", os.path.abspath(a.bin), repo, os.path.join(scratch, "store"))]
    if a.sem:
        tools.append(Tool("sem", os.path.abspath(a.sem), repo, os.path.join(scratch, "semhome")))
    result = {"repo": a.name, "functions": len(fns), "mutants": len(rows)}
    try:
        for tool in tools:
            result[tool.kind] = quality(tool, fns, budgets, a.out)
            if rows:
                result[tool.kind]["tests"] = tests(tool, rows, budgets, a.out)
    finally:
        subprocess.run(["git", "-C", repo, "checkout", "-q", "--force", head], check=True)
        for tool in tools:
            if tool.kind == "sem":
                stop_sem(repo)
        shutil.rmtree(scratch, ignore_errors=True)
    print(json.dumps(result, indent=1, sort_keys=True))
    if not (a.check or a.save):
        return
    nano_budgets = budgets + ["brief"]
    keep = {f"{k}/{b}": round(result["nano"][f"budget_{b}"][k], 4) for b in nano_budgets
            for k in ("caller_recall", "callee_recall", "target_found")}
    if rows:
        listed = result["nano"]["tests"]
        keep.update({f"failing_listed/{b}": round(listed[f"budget_{b}"]["failing_listed"], 4)
                     for b in nano_budgets})
    base = benchlib.load_baseline(BASELINE) or {}
    if a.save:
        base[a.name] = keep
        benchlib.save_baseline(BASELINE, base)
        return
    want = base.get(a.name)
    if want is None:
        sys.exit(f"no baseline for {a.name}")
    failed = [f"{k} {keep.get(k)} is under the baseline {v}" for k, v in want.items()
              if keep.get(k) is None or keep[k] < v - TOLERANCE]
    if failed:
        sys.exit(f"mcp check failed for {a.name}: " + "; ".join(failed))
    print(f"mcp check passed for {a.name}")


if __name__ == "__main__":
    main()
