"""Score pinned builds on a disposable Actions runner. See docs/proofs/na-peers.md."""

import json
import os
import sys
from collections import defaultdict
from contextlib import closing
from pathlib import Path

BENCH = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(BENCH), str(BENCH / "compare")]
import benchlib
import callers
import edges
import mutants
from impact import mutate
from mcp import score as mcp


def checked(server, tool, **args):
    text, error, _ = server.call(tool, args)
    if error:
        raise RuntimeError(f"{tool}: {text[:500]}")
    return text


def span(node):
    return node["file_path"], node["start_line"], node["end_line"]


class Graph(mcp.Tool):
    def start(self, cold):
        return mcp.Server([self.binary, "serve"], self.clone, dict(os.environ, HOME=self.home))

    def target(self, server, name, path, line):
        text, error, _ = server.call("get_ast_node", dict(symbol_name=name, file_path=path,
                                                        compact=True))
        if error:
            return None
        node = json.loads(text)
        for candidate in node.get("suggestions", []):
            if candidate["start_line"] == line and candidate["file_path"] == path:
                node = json.loads(checked(server, "get_ast_node", node_id=candidate["node_id"],
                                          compact=True))
                break
        if "node_id" in node and node["name"] == name and span(node)[:2] == (path, line):
            return node

    def callers(self, server, name, path, line):
        node = self.target(server, name, path, line)
        if not node:
            return "", True, 0
        return server.call("get_call_graph", dict(symbol_name=node["qualified_name"] or name,
                                                  file_path=path, direction="callers", depth=1,
                                                  include_tests=True, max_tokens=100000))

    def ranges(self, server, name, path, line):
        text, error, _ = self.callers(server, name, path, line)
        if error:
            return None
        data = json.loads(text)
        if "error" in data:
            return None
        # get_call_graph caps traversal at 200 rows and offers no next page.
        if data.get("limit_hit"):
            print("caller row limit", self.kind, name, path, line, len(data["callers"]))
        if data.get("budget", {}).get("omitted"):
            raise ValueError(f"caller output budget exhausted for {name}")
        return {span(json.loads(checked(server, "get_ast_node", node_id=c["node_id"],
                                        compact=True))) for c in data["callers"]}

    def context(self, server, name, path, line, budget):
        node = self.targets[name, path, line]
        if not node:
            return "", True, 0
        # This server counts three bytes per token. Give all engines the same byte ceiling.
        return server.call("get_ast_node", dict(node_id=node["node_id"], include_tests=True,
                                                include_references=True, max_tokens=budget * 4 // 3))

    def covers(self, text):
        data = json.loads(text) if text else {}
        entries = {(row["file"], row["name"]) for k in ("called_by", "calls")
                   for row in data.get(k, [])}
        if data.get("code_content"):
            entries.add((data["file_path"], data["name"]))
        return lambda p, line, name: (p, name) in entries


def trace_rows(data, direction):
    for group in data[direction]["groups"]:
        prefix = group["qn_prefix"]
        for name, hop, *_ in group["rows"]:
            if hop == 1:
                yield f"{prefix}.{name}" if prefix else name


class Memory(mcp.Tool):
    def start(self, cold):
        env = dict(os.environ, HOME=self.home, CBM_CACHE_DIR=os.path.join(self.home, "cache"))
        # Start outside the clone so that only the explicit index request selects a project.
        server = mcp.Server([self.binary], self.home, env)
        if cold:
            checked(server, "index_repository", repo_path=self.clone, name="sample")
        return server

    def symbols(self, server):
        # trace_path takes and returns qualified names. Look up ranges in its own graph.
        self.nodes = {}
        self.by_place = defaultdict(list)
        args = dict(project="sample", format="json", max_rows=99998, max_output_tokens=1000000,
                    query="MATCH (n) RETURN n.qualified_name, n.name, n.file_path, "
                          "n.start_line, n.end_line LIMIT 99998")
        while True:
            page = json.loads(checked(server, "query_graph", **args))
            for qn, name, path, start, end in page["rows"]:
                if path.endswith(".rs") and start.isdigit() and end.isdigit():
                    self.nodes[qn] = (name, path, int(start), int(end))
                    self.by_place[name, path, int(start)].append(qn)
            if not page["has_more"]:
                break
            args["cursor"] = page["next_cursor"]
        print("memory symbols", len(self.nodes))

    def target(self, server, name, path, line):
        matches = self.by_place[name, path, line]
        if len(matches) == 1:
            return matches[0]

    def trace(self, server, qn, direction, budget):
        if not qn:
            return "", True, 0
        return server.call("trace_path", dict(project="sample", function_name=qn, depth=1,
                                              direction=direction, include_tests=True, limit=5000,
                                              format="json", max_output_tokens=budget))

    def callers(self, server, name, path, line):
        return self.trace(server, self.target(server, name, path, line), "inbound", 1000000)

    def ranges(self, server, name, path, line):
        text, error, _ = self.callers(server, name, path, line)
        if error:
            return None
        data = json.loads(text)
        if data.get("truncated"):
            raise ValueError(f"incomplete caller traversal for {name}")
        return {self.nodes[q][1:] for q in trace_rows(data, "callers") if q in self.nodes}

    def context(self, server, name, path, line, budget):
        return self.trace(server, self.targets[name, path, line], "both", budget)

    def covers(self, text):
        data = json.loads(text) if text else {}
        entries = {(self.nodes[q][1], self.nodes[q][0]) for k in ("callers", "callees")
                   if k in data for q in trace_rows(data, k) if q in self.nodes}
        return lambda p, line, name: (p, name) in entries


def score_callers(tools, truth, sample, fns):
    n = sum(len(sites) for *_, sites in sample)
    print("functions", len(sample), "truth sites", n)
    counts = defaultdict(int)
    nano, *peers = tools
    for _, name, at, sites in sample:
        got = callers.nano_answer(nano.binary, nano.clone, nano.home, name, at)
        if got is not None:
            callers.tally_nano(counts, truth, sites, got)
    for tool in peers:
        with closing(tool.start(cold=True)) as server:
            if isinstance(tool, Memory):
                tool.symbols(server)
            tool.targets = {f[:3]: tool.target(server, *f[:3]) for f in fns}
            for _, name, at, sites in sample:
                ranges = tool.ranges(server, name, *at)
                if ranges is not None:
                    callers.tally_ranges(counts, tool.kind, truth, sites, ranges, set())
    for tool in tools:
        key = tool.kind
        if not counts[key + "_entities"]:
            raise ValueError(f"no scored callers from {key}")
        print("callers", key, json.dumps({k: v for k, v in counts.items() if k.startswith(key)}),
              "recall", counts[key + "_covered"] / n,
              "precision", counts[key + "_entities_right"] / counts[key + "_entities"])


def latency(tools, fns):
    # A missing target must never contribute a zero-duration call.
    shared = [f[:3] for f in fns if all(t.targets[f[:3]] for t in tools[1:])]
    if not shared:
        raise ValueError("no common targets")
    times = defaultdict(list)
    for i in range(3):
        for tool in tools[i:] + tools[:i]:
            with closing(tool.start(cold=False)) as server:
                for args in shared:
                    for repeat in range(2):
                        text, error, secs = tool.context(server, *args, 2000)
                        if error or not text:
                            raise ValueError(f"{tool.kind} context {args}: {text[:200]}")
                        if repeat:
                            times[tool.kind].append(secs)
    for key, values in times.items():
        print("warm context", key, "calls", len(values), "p50 ms", mcp.pct(values, 0.5))


def main(root, name):
    if os.getenv("GITHUB_ACTIONS") != "true" or sys.platform != "linux":
        sys.exit("Run only in the proof-peers workflow")
    repo = str(root / name)
    scip = root / "index.scip"
    truth = edges.Truth(repo, scip)
    sample = callers.samples(truth, repo, 100)
    fns = mcp.samples(mcp.Truth(repo, scip), 30)
    expected = benchlib.load_baseline(callers.BASELINE)[name]["truth_sites"]
    if len(sample) != 100 or len(fns) != 30 or sum(len(s) for *_, s in sample) != expected:
        sys.exit("incomplete SCIP sample")
    tools = []
    for cls, key, binary in [(mcp.Tool, "nano", "nanoanalyzer"), (Graph, "graph", "code-graph-mcp"),
                             (Memory, "memory", "codebase-memory-mcp")]:
        home = root / key
        home.mkdir()
        clone = str(home / name)
        mutate.git(repo, "clone", "-q", "--local", repo, clone)
        tools.append(cls(key, str(root / "bin" / binary), clone, str(home / "store")))
        Path(tools[-1].home).mkdir()
    score_callers(tools, truth, sample, fns)
    for tool in tools:
        result = mcp.quality(tool, fns, [2000, 8000], None)
        # quality includes lookup misses with no MCP call. Time common targets separately.
        del result["latency_ms"]
        print("context", tool.kind, json.dumps(result))
    latency(tools, fns)
    rows = mcp.mutant_rows(name)
    if rows:
        for tool in tools:
            mutants.replay(tool, rows)


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2])
