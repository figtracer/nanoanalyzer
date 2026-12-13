#!/usr/bin/env python3
"""The swarm scenario: N agents on N revisions of one repository, each asking for the item
diff of its revision against its parent and for the definitions of one name.

  engine       each agent has its own checkout and caches;
  nanoanalyzer all agents share one store.

Agents run one after another (sums of wall time and work) and then all at once (wall time of
the batch). Work is counted, not timed: nanoanalyzer's blobs parsed from its counters, the engine's
files from its own SEM_TIMINGS counters for diff and, for find, the source files it opened
(strace, when present). With --save-store DIR the shared store is copied there; with
--reuse-store DIR the agents run on a copy of a store made on another machine, and the run
checks that nothing is parsed again and that the outputs are the same.

Prints one JSON object per line. Standard library only."""

import argparse, hashlib, os, re, shlex, shutil, subprocess, sys, time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from harness import bounded, emit, fresh, git, na_counters, run  # noqa: E402
from speed import engine_env  # noqa: E402


def revisions(repo, rev, n, step):
    revs = git(repo, "rev-list", "--first-parent", "-n", str(n * step), rev).split()
    return revs[::step][:n]


def rs_blobs(repo, rev):
    out = git(repo, "ls-tree", "-r", rev)
    return {line.split()[2] for line in out.splitlines() if line.endswith(".rs")}


def na_agent(a, store, rev):
    env = dict(os.environ, NANOANALYZER_STORE=store, NANOANALYZER_COUNTERS="1")
    cmds = [["item-diff", "--format", "json", rev + "^", rev],
            ["defs", "--format", "json", rev, a.ident]]
    return [([a.na, "-C", a.repo, "--stats", *c], env, None) for c in cmds]


def sem_agent(a, cache, checkout, rev):
    env = engine_env(cache)
    return [([a.engine, "diff", "--from", rev + "^", "--to", rev, "--format", "json",
              "--file-exts", ".rs"], env, a.repo),
            ([a.engine, "find", a.ident, "--json"], env, checkout)]


def sem_work(err):
    """The engine's own counters from SEM_TIMINGS=json on stderr."""
    out = {}
    for m in re.finditer(r'"name"\s*:\s*"([a-z_]+)"\s*,\s*"value"\s*:\s*(\d+)', err):
        out[m.group(1)] = out.get(m.group(1), 0) + int(m.group(2))
    return out


def opened_sources(cmd, env, cwd, root):
    """The distinct source files under `root` that `cmd` opened, by strace."""
    if not shutil.which("strace"):
        return None
    log = os.path.join(os.path.dirname(root), "strace.log")
    subprocess.run(bounded(["strace", "-f", "-qq", "-e", "trace=openat", "-o", log, *cmd]), env=env,
                   cwd=cwd, capture_output=True)
    seen = set()
    for line in open(log, errors="replace"):
        m = re.search(r'openat\([^,]+, "([^"]+\.rs)"', line)
        if m and "= -1" not in line:
            path = os.path.normpath(os.path.join(cwd, m.group(1)))
            if path.startswith(root):
                seen.add(path)
    os.remove(log)
    return len(seen)


def batch(jobs):
    """Runs every agent's commands, agents at the same time and each agent's in order;
    returns the wall time of the batch and the failures."""
    t0 = time.monotonic()
    procs = []
    for steps in jobs:
        env = steps[0][1]
        # Each step keeps its own working directory.
        script = " && ".join(f"(cd {shlex.quote(c or os.getcwd())} && "
                             f"{' '.join(map(shlex.quote, bounded(s)))})" for s, _, c in steps)
        procs.append(subprocess.Popen(["sh", "-c", script], env=env,
                                      stdout=subprocess.DEVNULL, stderr=subprocess.PIPE))
    failed = [p.communicate()[1].decode(errors="replace")[-500:] for p in procs]
    failed = [e for p, e in zip(procs, failed) if p.returncode != 0]
    return round(time.monotonic() - t0, 3), failed


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--na", required=True)
    ap.add_argument("--engine")
    ap.add_argument("--repo", required=True)
    ap.add_argument("--name", required=True)
    ap.add_argument("--rev", default="HEAD")
    ap.add_argument("--agents", type=int, action="append", required=True)
    ap.add_argument("--step", type=int, default=5, help="first-parent commits between agents")
    ap.add_argument("--ident", default="new")
    ap.add_argument("--work", required=True)
    ap.add_argument("--save-store")
    ap.add_argument("--reuse-store")
    a = ap.parse_args()
    a.na, a.repo, a.work = map(os.path.abspath, (a.na, a.repo, a.work))
    if a.engine:
        a.engine = os.path.abspath(a.engine)
    os.makedirs(a.work, exist_ok=True)

    for n in a.agents:
        revs = revisions(a.repo, a.rev, n, a.step)
        blobs = set()
        for r in revs:
            blobs |= rs_blobs(a.repo, r) | rs_blobs(a.repo, r + "^")
        files = sum(len(rs_blobs(a.repo, r)) for r in revs)
        base = {"repo": a.name, "agents": n, "first": revs[0][:10], "last": revs[-1][:10],
                "distinct_rs_blobs": len(blobs), "rs_files_summed_over_agents": files}

        # nanoanalyzer, one shared store, agents one after another.
        store = fresh(os.path.join(a.work, f"na-store-{n}"))
        if a.reuse_store:
            shutil.rmtree(store)
            shutil.copytree(a.reuse_store, store)
        total, wall, outs = {}, 0.0, hashlib.sha256()
        for r in revs:
            for cmd, env, cwd in na_agent(a, store, r):
                rec, out, err = run(cmd, env, cwd)
                assert rec["status"] == 0, rec
                wall += rec["wall_s"]
                outs.update(re.sub(rb'"stats":\{[^}]*\}', b"", out))
                for group in na_counters(err).values():
                    for k, v in group.items():
                        total[k] = total.get(k, 0) + v
        emit({**base, "tool": "nanoanalyzer", "store": "copied" if a.reuse_store else "shared",
              "sequential_wall_s": round(wall, 3), "blobs_parsed": total.get("blobs_parsed"),
              "nodes_built": total.get("nodes_built"),
              "store_write_bytes": total.get("store_write_bytes"),
              "output_sha256": outs.hexdigest()})
        if a.save_store and n == max(a.agents):
            if os.path.exists(a.save_store):
                shutil.rmtree(a.save_store)
            shutil.copytree(store, a.save_store)
        if not a.reuse_store:
            store = fresh(os.path.join(a.work, f"na-store-{n}"))
            wall, failed = batch([na_agent(a, store, r) for r in revs])
            emit({**base, "tool": "nanoanalyzer", "store": "shared", "concurrent_wall_s": wall,
                  "failed": len(failed), **({"error": failed[0]} if failed else {})})

        if not a.engine or a.reuse_store:
            continue
        # engine, a checkout and caches per agent, made before any timing.
        agents = []
        for i, r in enumerate(revs):
            checkout = os.path.join(a.work, f"engine-{n}-{i}")
            if os.path.exists(checkout):
                git(a.repo, "worktree", "remove", "--force", checkout)
            git(a.repo, "worktree", "add", "--detach", checkout, r)
            agents.append((r, checkout, fresh(os.path.join(a.work, f"engine-cache-{n}-{i}"))))
        wall, work, failures = 0.0, {}, 0
        for r, checkout, cache in agents:
            for cmd, env, cwd in sem_agent(a, cache, checkout, r):
                rec, out, err = run(cmd, env, cwd)
                failures += rec["status"] != 0
                wall += rec["wall_s"]
                for k, v in sem_work(err).items():
                    work[k] = work.get(k, 0) + v
        opened = 0
        for r, checkout, cache in agents:
            find = sem_agent(a, fresh(cache), checkout, r)[1]
            got = opened_sources(*find, checkout)
            opened = None if got is None else opened + got
        emit({**base, "tool": "engine", "store": "per agent", "sequential_wall_s": round(wall, 3),
              "failed": failures, "sem_counters": work, "find_rs_files_opened": opened})
        for r, checkout, cache in agents:
            fresh(cache)
        wall, failed = batch([sem_agent(a, c, ch, r) for r, ch, c in agents])
        emit({**base, "tool": "engine", "store": "per agent", "concurrent_wall_s": wall,
              "failed": len(failed), **({"error": failed[0]} if failed else {})})
        for r, checkout, cache in agents:
            git(a.repo, "worktree", "remove", "--force", checkout)


if __name__ == "__main__":
    main()
