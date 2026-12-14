#!/usr/bin/env python3
"""Runs a coding agent on real tasks with and without the nanoanalyzer MCP server.

Both arms run the same agent, model, prompt and tools. The only differences are the MCP server
and one line of the prompt that says it is there. Each run gets a fresh checkout of the task's
base commit (objects borrowed from a mirror through git alternates), its own copy of a store
warmed for that commit, and for fix tasks its own copy of a prebuilt target directory. The two
arms of one task and repetition run at the same time, one in each of the 2 slots, in a random
slot order.

usage:
  harness.py warm   --tasks loc-tasks.json                       warm the store for each base
  harness.py verify --cands fixcand-R.jsonl --repo R --take N    keep fixes whose tests fail at
                                                                 the parent; print fix tasks
  harness.py selfcheck --tasks fix-tasks.json                    the evaluator on parent and fix
  harness.py run    --tasks T.json --reps N [--only id,..] [--arms with,without] [--seed S]

Scratch layout (under $EVAL_SCRATCH, default ~/.cache/claude-swarm/na-eval):
  mirror/<repo>.git   bare mirrors      stores/<repo>   warmed stores
  targets/<repo>      prebuilt targets  runs/<run id>/  one run: repo/, store/, log/
  results/<run id>.json                 one record per run, read by score.py
"""

import argparse
import json
import os
import random
import re
import shutil
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
S = os.environ.get("EVAL_SCRATCH", os.path.expanduser("~/.cache/claude-swarm/na-eval"))
NA = os.path.join(S, "bin", "nanoanalyzer")
SHIM = os.path.join(S, "shim")
LOCKS = os.path.expanduser("~/.cache/claude-locks")
LOCK = os.path.join(LOCKS, "cargo-a.lock")
REAL_CARGO = os.path.expanduser("~/.cargo/bin/cargo")
MODEL = os.environ.get("EVAL_MODEL", "gpt-6-sol")
EFFORT = os.environ.get("EVAL_EFFORT", "medium")
DEADLINE = {"loc": 20 * 60, "fix": 45 * 60}
TEST_DEADLINE = 1800

# Codex features that add tools beyond files, shell and MCP. Off in both arms.
OFF = ["apps", "plugins", "remote_plugin", "image_generation", "browser_use", "browser_use_external",
       "in_app_browser", "computer_use", "multi_agent", "goals", "hooks",
       "skill_mcp_dependency_install"]

LOC_SCHEMA = {
    "type": "object", "additionalProperties": False,
    "required": ["items", "new_items", "tests"],
    "properties": {
        "items": {"type": "array", "items": {
            "type": "object", "additionalProperties": False, "required": ["file", "item"],
            "properties": {"file": {"type": "string"}, "item": {"type": "string"}}}},
        "new_items": {"type": "array", "items": {"type": "string"}},
        "tests": {"type": "array", "items": {"type": "string"}},
    },
}

COMMON = """You are working in a checkout of the Rust repository {repo} in {path}.
Work only inside this directory: do not read files outside it, and do not spawn other agents."""
MCP_LINE = """The nanoanalyzer MCP server is available. It answers questions about this repository's
Rust code: definitions, references, callers, callees, an item's context, and the tests that reach
a change."""
LOC = """A pull request was merged on top of this commit. Its title and description follow.
Find the existing functions, methods and types in this checkout that the pull request must
change to do what it describes, not counting test code, and the tests that should be run to
check the change. Do not edit files and do not build. List the items that must change; do not
pad the list.

Answer with JSON: `items` are the existing items that must change, each with `file` (path from
the repository root) and `item` (for example `Type::method`, `function` or `Type`);
`new_items` are items you expect to be added; `tests` are the tests or test commands to run.

--- pull request ---
{text}"""
FIX = """cargo works offline with the dependencies already fetched; build output goes to target/
in this directory. Fix the bug that the report below describes: change the code so that the bug
is fixed, and add a test for it if you can. Do not commit.

--- report ---
{text}"""


def sh(cmd, deadline=600, **kw):
    """Runs a command under `timeout -s KILL` and returns the CompletedProcess."""
    return subprocess.run(["timeout", "-s", "KILL", str(deadline), *cmd], capture_output=True,
                          text=True, **kw)


def git(repo, *args, deadline=600):
    p = sh(["git", "-C", repo, *args], deadline)
    if p.returncode:
        raise RuntimeError(f"git {' '.join(args)}: {p.stderr}")
    return p.stdout


def checkout(repo_name, rev, dest):
    """A repository at `dest` whose only branch, main, is `rev`; objects come from the mirror."""
    os.makedirs(dest)
    git(dest, "init", "-q")
    with open(os.path.join(dest, ".git", "objects", "info", "alternates"), "w") as f:
        f.write(os.path.join(S, "mirror", f"{repo_name}.git", "objects") + "\n")
    git(dest, "update-ref", "refs/heads/main", rev)
    git(dest, "symbolic-ref", "HEAD", "refs/heads/main")
    git(dest, "checkout", "-q", "-f", "main")
    git(dest, "config", "user.email", "eval@localhost")
    git(dest, "config", "user.name", "eval")


def clone_dir(src, dst):
    """A copy-on-write copy of a directory (APFS clonefile)."""
    if os.path.isdir(src):
        p = sh(["cp", "-cR", src, dst], 1800)
        if p.returncode:
            raise RuntimeError(p.stderr)


def cargo(args, cwd, env_extra=None, deadline=TEST_DEADLINE):
    """cargo under the machine lock, one heavy job, offline, with a private CARGO_HOME."""
    while os.getloadavg()[0] > 18:
        time.sleep(30)
    env = dict(os.environ, CARGO_HOME=os.path.join(S, "cargo-home"), CARGO_BUILD_JOBS="6",
               CARGO_NET_OFFLINE="true")
    env.update(env_extra or {})
    return subprocess.run(["timeout", "-s", "KILL", str(deadline), "nice", "-n", "10", "lockf", "-k",
                           LOCK, REAL_CARGO, *args], cwd=cwd, env=env, capture_output=True,
                          text=True)


TEST_LINE = re.compile(r"^test (\S+?)(?: - .*)? \.\.\. (ok|FAILED|ignored)", re.M)
RUNNING = re.compile(r"^\s*(?:Running|Doc-tests)\s+(\S+)", re.M)


def test_results(out):
    """`{binary::test: passed}` from `cargo test` output. The binary is `?` when the output
    comes as stdout then stderr, which loses the `Running` lines; tasks keep that form."""
    res, binary = {}, "?"
    for line in out.splitlines():
        m = RUNNING.match(line)
        if m:
            binary = re.sub(r"-[0-9a-f]{16}\)?$", "", os.path.basename(m.group(1).strip("()")))
            continue
        m = TEST_LINE.match(line)
        if m and m.group(2) != "ignored":
            # A name in two binaries passes only if it passes in both.
            k = f"{binary}::{m.group(1)}"
            res[k] = res.get(k, True) and m.group(2) == "ok"
    return res


def run_tests(repo, cmd):
    p = cargo(["test", "--locked", "--no-fail-fast", *cmd], repo)
    return test_results(p.stdout + "\n" + p.stderr), p.returncode


# ---------------------------------------------------------------------------------- warm, verify


def warm(args):
    tasks = json.load(open(args.tasks))["tasks"]
    for t in tasks:
        store = os.path.join(S, "stores", t["repo"])
        tmp = os.path.join(S, "warm", t["id"])
        shutil.rmtree(tmp, ignore_errors=True)
        checkout(t["repo"], t["base"], tmp)
        env = dict(os.environ, NANOANALYZER_STORE=store)
        t0 = time.time()
        for cmd in (["index", "HEAD"], ["tests", "HEAD~1..HEAD"]):
            p = sh([NA, "-C", tmp, *cmd], 900, env=env)
            if p.returncode:
                print(f"{t['id']}: {' '.join(cmd)} failed: {p.stderr.strip()}", file=sys.stderr)
        print(f"{t['id']}: warm in {time.time() - t0:.1f} s", file=sys.stderr)
        shutil.rmtree(tmp)


def verify(args):
    """Keeps a fix when its test files, put on the parent, fail some test that passes at the
    fix. Truth is those tests; the regression set is every test that passes at both."""
    target = os.path.join(S, "targets", args.repo)
    os.makedirs(target, exist_ok=True)
    env = {"CARGO_TARGET_DIR": target}
    kept = 0
    for line in open(args.cands):
        c = json.loads(line)
        if args.only and c["sha"][:8] not in args.only.split(","):
            continue
        d = os.path.join(S, "verify", c["sha"][:8])
        shutil.rmtree(d, ignore_errors=True)
        checkout(args.repo, c["base"], d)
        git(d, "checkout", c["sha"], "--", *c["test_files"])
        cargo(["fetch", "--locked"], d, dict(env, CARGO_NET_OFFLINE="false"))
        p = cargo(["test", "--locked", "--no-fail-fast", "--workspace"], d, env)
        before = test_results(p.stdout + p.stderr)
        compiled = "error[E" not in p.stderr and "could not compile" not in p.stderr
        git(d, "checkout", "-q", "-f", c["sha"])
        cargo(["fetch", "--locked"], d, dict(env, CARGO_NET_OFFLINE="false"))
        p2 = cargo(["test", "--locked", "--no-fail-fast", "--workspace"], d, env)
        after = test_results(p2.stdout + p2.stderr)
        truth = sorted(k for k, ok in after.items() if ok and before.get(k) is False)
        keep = sorted(k for k, ok in after.items() if ok and before.get(k) is True)
        print(f"{c['sha'][:8]} compiled {compiled} tests {len(before)}/{len(after)} "
              f"truth {len(truth)} keep {len(keep)}  {c['subject'][:60]}", file=sys.stderr)
        shutil.rmtree(d)
        if not compiled or not truth:
            continue
        text = issue_text(args.repo, c)
        print(json.dumps(dict(id=f"{args.repo}-{c['sha'][:8]}", repo=args.repo, base=c["base"],
                              commit=c["sha"], subject=c["subject"], test_files=c["test_files"],
                              src_files=c["src_files"], text=text, truth_tests=truth,
                              keep_tests=keep)), flush=True)
        kept += 1
        if kept == args.take:
            break


def issue_text(repo, c):
    """The linked issues' title and text, else the PR's, else the commit message subject."""
    slug = {"ripgrep": "BurntSushi/ripgrep", "axum": "tokio-rs/axum"}[repo]
    parts = []
    for n in c["issues"]:
        p = sh(["gh", "issue", "view", str(n), "-R", slug, "--json", "title,body"], 60)
        if p.returncode == 0:
            d = json.loads(p.stdout)
            parts.append(f"# {d['title']}\n\n{d['body']}")
    if not parts and c.get("pr"):
        p = sh(["gh", "pr", "view", str(c["pr"]), "-R", slug, "--json", "title,body"], 60)
        if p.returncode == 0:
            d = json.loads(p.stdout)
            parts.append(f"# {d['title']}\n\n{d['body']}")
    return "\n\n".join(parts) or c["subject"]


# ------------------------------------------------------------------------------------------ run


def loc_text(t):
    text = f"# {t['title']}\n\n{t['body'].strip()}"
    for i in t["issues"]:
        text += f"\n\n--- linked issue ---\n# {i['title']}\n\n{i['body'].strip()}"
    return text


def prompt(t, kind, arm, path):
    parts = [COMMON.format(repo=t["repo"], path=path)]
    if arm == "with":
        parts.append(MCP_LINE)
    parts.append(LOC.format(text=loc_text(t)) if kind == "loc" else FIX.format(text=t["text"]))
    return "\n\n".join(parts)


def codex_cmd(kind, arm, rd, repo, store):
    cmd = ["timeout", "-s", "KILL", str(DEADLINE[kind]), "nice", "-n", "10", "codex", "exec",
           "--ignore-user-config", "--ephemeral", "--ignore-rules", "--json",
           "-m", MODEL, "-c", f"model_reasoning_effort={EFFORT}", "-c", "approval_policy=never",
           "-c", "web_search=disabled", "-C", repo, "-o", os.path.join(rd, "log", "last.txt")]
    for f in OFF:
        cmd += ["--disable", f]
    if kind == "loc":
        cmd += ["-s", "read-only", "--output-schema", os.path.join(S, "loc-schema.json")]
    else:
        cmd += ["-s", "workspace-write", "--add-dir", os.path.join(rd, "log"), "--add-dir", LOCKS]
    if arm == "with":
        cmd += ["-c", f'mcp_servers.nanoanalyzer.command="{NA}"',
                "-c", f'mcp_servers.nanoanalyzer.args=["-C","{repo}","mcp"]',
                "-c", f'mcp_servers.nanoanalyzer.env={{NANOANALYZER_STORE="{store}"}}',
                "-c", "mcp_servers.nanoanalyzer.tool_timeout_sec=300",
                "-c", "mcp_servers.nanoanalyzer.startup_timeout_sec=60"]
    return cmd


def events_summary(path, repo):
    """Tokens, tool calls, MCP use, cargo test runs and test counts from codex's JSONL events."""
    s = dict(input_tokens=0, cached_input_tokens=0, output_tokens=0, reasoning_tokens=0, turns=0,
             commands=0, mcp_calls=0, mcp_errors=0, mcp_bytes=0, mcp_tools={}, test_runs=0,
             tests_run=0, outside_reads=[], spawns=0, patches=0)
    for line in open(path, errors="replace"):
        try:
            d = json.loads(line)
        except ValueError:
            continue
        if d.get("type") == "turn.completed":
            u = d.get("usage", {})
            s["turns"] += 1
            for k, k2 in (("input_tokens", "input_tokens"), ("cached_input_tokens", "cached_input_tokens"),
                          ("output_tokens", "output_tokens"), ("reasoning_output_tokens", "reasoning_tokens")):
                s[k2] += u.get(k, 0)
        if d.get("type") != "item.completed":
            continue
        it = d["item"]
        ty = it.get("type")
        if ty == "command_execution":
            s["commands"] += 1
            c = it.get("command", "")
            out = it.get("aggregated_output") or ""
            if re.search(r"\bcargo\b[^|;&]*\b(test|nextest)\b", c):
                s["test_runs"] += 1
                s["tests_run"] += sum(int(a) + int(b) for a, b in
                                      re.findall(r"test result: \w+\. (\d+) passed; (\d+) failed", out))
            for p in re.findall(r"(/Users/\S+|~/\S+)", c):
                if not p.startswith(repo) and "/claude-locks" not in p:
                    s["outside_reads"].append(p[:120])
        elif ty == "mcp_tool_call":
            s["mcp_calls"] += 1
            tool = it.get("tool", "?")
            s["mcp_tools"][tool] = s["mcp_tools"].get(tool, 0) + 1
            res = it.get("result") or {}
            s["mcp_bytes"] += sum(len(c.get("text", "")) for c in res.get("content", []) or [])
            if it.get("error") or res.get("isError") or it.get("status") == "failed":
                s["mcp_errors"] += 1
        elif ty == "file_change":
            s["patches"] += 1
        elif ty in ("collab_tool_call", "agent_spawn"):
            s["spawns"] += 1
    return s


def lock_wait(path):
    """Seconds the agent's cargo calls waited for the machine lock, and the calls."""
    wait, calls = 0.0, []
    if os.path.exists(path):
        for line in open(path):
            t0, t1, t2, rc, argv = line.rstrip("\n").split("\t", 4)
            wait += float(t1) - float(t0)
            calls.append(dict(args=argv, rc=int(rc), secs=round(float(t2) - float(t1), 1)))
    return wait, calls


def evaluate_fix(t, repo):
    """Puts the fix's test files on the agent's tree and runs the workspace's tests. Success:
    every truth test passes and every test that passed at both the parent and the fix passes."""
    diff = git(repo, "diff", "HEAD")
    untracked = git(repo, "ls-files", "--others", "--exclude-standard")
    git(repo, "checkout", t["commit"], "--", *t["test_files"])
    res, rc = run_tests(repo, ["--workspace"])
    truth_fail = [k for k in t["truth_tests"] if res.get(k) is not True]
    regress = [k for k in t["keep_tests"] if res.get(k) is not True]
    return dict(success=not truth_fail and not regress, truth_failed=truth_fail,
                regressions=regress[:50], n_regressions=len(regress), tests_seen=len(res),
                diff_lines=len(diff.splitlines()), untracked=untracked.split())


def selfcheck(args):
    """The evaluator on the untouched parent must fail with no regressions, and on the fix
    itself must succeed."""
    bad = 0
    for t in json.load(open(args.tasks))["tasks"]:
        for name, rev, want in (("parent", t["base"], False), ("fix", t["commit"], True)):
            d = os.path.join(S, "selfcheck", f"{t['id']}.{name}")
            shutil.rmtree(d, ignore_errors=True)
            checkout(t["repo"], rev, d)
            clone_dir(os.path.join(S, "targets", t["repo"]), os.path.join(d, "target"))
            r = evaluate_fix(t, d)
            ok = r["success"] == want and r["n_regressions"] == 0
            bad += not ok
            print(f"{t['id']} {name}: success {r['success']}, truth failed {len(r['truth_failed'])}, "
                  f"regressions {r['n_regressions']} {r['regressions'][:3]}  {'ok' if ok else 'WRONG'}",
                  flush=True)
            shutil.rmtree(d)
    sys.exit(1 if bad else 0)


def one_run(t, kind, arm, rep, slot, out_dir):
    rid = f"{t['id']}.{arm}.{rep}"
    res_path = os.path.join(out_dir, f"{rid}.json")
    if os.path.exists(res_path):
        return
    rd = os.path.join(S, "runs", rid)
    shutil.rmtree(rd, ignore_errors=True)
    os.makedirs(os.path.join(rd, "log"))
    repo, store = os.path.join(rd, "repo"), os.path.join(rd, "store")
    checkout(t["repo"], t["base"], repo)
    clone_dir(os.path.join(S, "stores", t["repo"]), store)
    if kind == "fix":
        clone_dir(os.path.join(S, "targets", t["repo"]), os.path.join(repo, "target"))
    p = prompt(t, kind, arm, repo)
    na_commit = open(NA + ".commit").read().strip() if os.path.exists(NA + ".commit") else None
    with open(os.path.join(rd, "log", "prompt.txt"), "w") as f:
        f.write(p)
    # CARGO_BUILD_JOBS also bounds an agent that calls the real cargo past the shim.
    env = dict(os.environ, PATH=f"{SHIM}:{os.environ['PATH']}", CARGO_HOME=os.path.join(S, "cargo-home"),
               CARGO_NET_OFFLINE="true", CARGO_BUILD_JOBS="6", EVAL_CARGO_LOG=os.path.join(rd, "log", "cargo.tsv"))
    env.pop("CARGO_TARGET_DIR", None)
    events = os.path.join(rd, "log", "events.jsonl")
    t0 = time.time()
    with open(events, "w") as ev, open(os.path.join(rd, "log", "stderr.txt"), "w") as er:
        rc = subprocess.run(codex_cmd(kind, arm, rd, repo, store) + [p], stdin=subprocess.DEVNULL,
                            stdout=ev, stderr=er, env=env, cwd=repo).returncode
    wall = time.time() - t0
    wait, calls = lock_wait(os.path.join(rd, "log", "cargo.tsv"))
    last = open(os.path.join(rd, "log", "last.txt")).read() if os.path.exists(
        os.path.join(rd, "log", "last.txt")) else ""
    rec = dict(id=rid, task=t["id"], kind=kind, arm=arm, rep=rep, slot=slot, agent="codex",
               model=MODEL, effort=EFFORT, started=t0, na_commit=na_commit, wall_s=round(wall, 1),
               lock_wait_s=round(wait, 1), work_s=round(wall - wait, 1), rc=rc,
               timed_out=rc in (124, 137) or wall >= DEADLINE[kind] - 1, cargo=calls,
               load=os.getloadavg()[0], **events_summary(events, repo))
    if kind == "loc":
        try:
            rec["answer"] = json.loads(last)
        except ValueError:
            rec["answer"], rec["answer_raw"] = None, last[-4000:]
    else:
        rec["final"] = last[-4000:]
        rec.update(evaluate_fix(t, repo))
    with open(res_path, "w") as f:
        json.dump(rec, f, indent=1, sort_keys=True)
    shutil.rmtree(repo)
    shutil.rmtree(store, ignore_errors=True)
    print(f"{rid}: {rec['wall_s']} s, tokens {rec['input_tokens']}+{rec['output_tokens']}, "
          f"mcp {rec['mcp_calls']}" + (f", success {rec['success']}" if kind == "fix" else ""),
          file=sys.stderr, flush=True)


def run(args):
    tasks = json.load(open(args.tasks))["tasks"]
    kind = "loc" if tasks[0]["id"].startswith("reth") else "fix"
    if args.only:
        tasks = [t for t in tasks if t["id"] in args.only.split(",")]
    with open(os.path.join(S, "loc-schema.json"), "w") as f:
        json.dump(LOC_SCHEMA, f)
    os.makedirs(args.out, exist_ok=True)
    rng = random.Random(args.seed)
    arms = args.arms.split(",")
    pairs = [(t, rep) for rep in range(args.reps) for t in tasks]
    rng.shuffle(pairs)
    # The arms of one pair start together, in a random slot order; the next pair starts when
    # both end, so both arms of a pair see the same machine.
    for t, rep in pairs:
        order = rng.sample(arms, len(arms))
        th = [threading.Thread(target=guarded, args=(t, kind, arm, rep, i, args.out))
              for i, arm in enumerate(order)]
        for x in th:
            x.start()
        for x in th:
            x.join()


def guarded(t, kind, arm, rep, slot, out):
    try:
        one_run(t, kind, arm, rep, slot, out)
    except Exception as e:  # noqa: BLE001  one failed run must not stop the others
        print(f"{t['id']}.{arm}.{rep}: harness error {e}", file=sys.stderr, flush=True)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("warm")
    p.add_argument("--tasks", required=True)
    p = sub.add_parser("verify")
    p.add_argument("--cands", required=True)
    p.add_argument("--repo", required=True)
    p.add_argument("--take", type=int, default=8)
    p.add_argument("--only")
    p = sub.add_parser("selfcheck")
    p.add_argument("--tasks", required=True)
    p = sub.add_parser("run")
    p.add_argument("--tasks", required=True)
    p.add_argument("--reps", type=int, default=2)
    p.add_argument("--only")
    p.add_argument("--arms", default="with,without")
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("--out", default=os.path.join(S, "results"))
    args = ap.parse_args()
    {"warm": warm, "verify": verify, "selfcheck": selfcheck, "run": run}[args.cmd](args)


if __name__ == "__main__":
    main()
