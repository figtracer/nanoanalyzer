#!/usr/bin/env python3
"""Runs a coding agent on real tasks without the nanoanalyzer MCP server and with it.

Every arm runs the same agent, model, prompt and tools. The only differences are the MCP server
(its binary per arm) and one line of the prompt that says it is there. Arms: `without`; `with`
(v1, bin/nanoanalyzer); `old` and `new` (v2, bin/nanoanalyzer-old and bin/nanoanalyzer-new).
Each run gets a fresh checkout of the task's base commit (objects borrowed from a mirror
through git alternates), its own copy of a store warmed for that commit, its own CARGO_HOME
copy, and for tasks that build its own copy of a prebuilt target directory. Runs of one task
and repetition are queued together, arms in a random order; at most 2 run at a time.

The agent's cargo is a shim (shim/cargo, written by this script) that always takes the
machine cargo lock with 6 jobs. The agent sees no ~/.cargo/bin on PATH and an empty
RUSTUP_HOME, so the rustup proxies fail when called past the shim; the shim sets the real one.
A command that names `.cargo/bin`, `rustup` or `RUSTUP_HOME` is recorded in `bypass`.

Kinds: `loc` (v1, reth PRs), `fix` (v1), `issue` (v2 b, localization from an issue), `sig`
(v2 a, a signature change and its callers), `tests` (v2 c, the tests a diff can fail).

usage:
  harness.py warm   --tasks T.json                               warm the store for each base
  harness.py verify --cands fixcand-R.jsonl --repo R --take N    keep fixes whose tests fail at
                                                                 the parent; print fix tasks
  harness.py prebuild --tasks sig-tasks.json                     fetch and build each repo once
  harness.py selfcheck --tasks T.json                            the evaluator on parent and fix
  harness.py run    --tasks T.json --reps N [--only id,..] [--arms A,B] [--seed S]

Scratch layout (under $EVAL_SCRATCH, default ~/.cache/claude-swarm/na-eval2):
  mirror/<repo>.git   bare mirrors      stores/<repo>   warmed stores
  targets/<repo>      prebuilt targets  runs/<run id>/  one run: repo/, store/, home/, log/
  cargo-home          the fetched registry, copied per run
  results/<run id>.json                 one record per run, read by score.py
"""

import argparse
import concurrent.futures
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
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "compare"))
sys.path.insert(0, os.path.dirname(HERE))
S = os.environ.get("EVAL_SCRATCH", os.path.expanduser("~/.cache/claude-swarm/na-eval2"))
NA = os.path.join(S, "bin", "nanoanalyzer")
BINS = {"with": NA, "old": NA + "-old", "new": NA + "-new"}
ORACLE = os.path.join(S, "bin", "compare-oracle")
SHIM = os.path.join(S, "shim")
NO_RUSTUP = os.path.join(S, "no-rustup")
LOCKS = os.path.expanduser("~/.cache/claude-locks")
LOCK = os.path.join(LOCKS, "cargo-a.lock")
REAL_CARGO = os.path.expanduser("~/.cargo/bin/cargo")
RUSTUP_HOME = os.environ.get("RUSTUP_HOME", os.path.expanduser("~/.rustup"))
MODEL = os.environ.get("EVAL_MODEL", "gpt-6-sol")
EFFORT = os.environ.get("EVAL_EFFORT", "medium")
DEADLINE = {"loc": 20 * 60, "fix": 45 * 60, "issue": 20 * 60, "sig": 30 * 60, "tests": 20 * 60}
TEST_DEADLINE = 1800
# What `sig` tasks must pass after the agent ends: the packages that the commit changed.
CHECK = ["check", "--all-targets", "--locked", "--offline"]


def check_args(t, repo=None):
    """`cargo check` of the task's packages; by path in `repo` (a name can be ambiguous: the
    lockfile can hold a published tokio too), by directory for the prompt."""
    spec = [x for d in t["packages"] for x in
            ("-p", f"path+file://{os.path.join(repo, d)}" if repo else f"./{d}")]
    feats = ["--features", t["features"]] if t.get("features") else ["--all-features"]
    return [CHECK[0], *spec, *CHECK[1:3], *feats, *CHECK[3:]]

# Codex features that add tools beyond files, shell and MCP. Off in both arms.
OFF = ["apps", "plugins", "remote_plugin", "image_generation", "browser_use", "browser_use_external",
       "in_app_browser", "computer_use", "multi_agent", "goals", "hooks",
       "skill_mcp_dependency_install"]

TESTS_SCHEMA = {
    "type": "object", "additionalProperties": False, "required": ["tests"],
    "properties": {"tests": {"type": "array", "items": {"type": "string"}}},
}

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
ISSUE = """A user reported the issue below against this commit. Find the existing functions,
methods and types in this checkout that a fix must change, not counting test code, and the tests
that should be run to check the fix. Do not edit files and do not build. List the items that
must change; do not pad the list.

Answer with JSON: `items` are the existing items that must change, each with `file` (path from
the repository root) and `item` (for example `Type::method`, `function` or `Type`);
`new_items` are items you expect to be added; `tests` are the tests or test commands to run.

--- issue ---
{text}"""
SIG = """cargo works offline with the dependencies already fetched; build output goes to target/
in this directory. Make the change that the pull request below describes, with every update
that it needs elsewhere, so that `{check}` passes. Do not commit.

--- pull request ---
{text}"""
TESTS = """The change below is applied to the working tree of this checkout (`git diff` shows it).
List the tests of this workspace that could fail because of it. Do not edit files, do not build
and do not run tests. Do not pad the list.

Answer with JSON: `tests` lists each test by its package and full path, such as
`globset::glob::tests::parse_class`, or for an integration test the package, the test target
and the path, such as `ripgrep::integration::feature::f1155`.

--- diff ---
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


def cargo(args, cwd, env_extra=None, deadline=TEST_DEADLINE, home=None):
    """cargo under the machine lock, one heavy job, offline, with a private CARGO_HOME."""
    while os.getloadavg()[0] > 18:
        time.sleep(30)
    env = dict(os.environ, CARGO_HOME=home or os.path.join(S, "cargo-home"), CARGO_BUILD_JOBS="6",
               CARGO_NET_OFFLINE="true", RUSTUP_HOME=RUSTUP_HOME)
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
        na = NA if os.path.exists(NA) else BINS["new"]
        for cmd in (["index", "HEAD"], ["tests", "HEAD~1..HEAD"]):
            p = sh([na, "-C", tmp, *cmd], 900, env=env)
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


def kind_of(t):
    return t.get("kind") or ("loc" if t["id"].startswith("reth") else "fix")


def prompt(t, kind, arm, path):
    parts = [COMMON.format(repo=t["repo"], path=path)]
    if arm != "without":
        parts.append(MCP_LINE)
    parts.append({
        "loc": lambda: LOC.format(text=loc_text(t)),
        "fix": lambda: FIX.format(text=t["text"]),
        "issue": lambda: ISSUE.format(text=t["text"]),
        "sig": lambda: SIG.format(text=f"# {t['title']}\n\n{t['body'].strip()}",
                                  check="cargo " + " ".join(a for a in check_args(t, path)
                                                            if a not in ("--locked", "--offline"))),
        "tests": lambda: TESTS.format(text=t["diff"]),
    }[kind]())
    return "\n\n".join(parts)


SCHEMA = {"loc": LOC_SCHEMA, "issue": LOC_SCHEMA, "tests": TESTS_SCHEMA}
# Kinds whose agent edits and builds; the others answer read-only.
WRITES = ("fix", "sig")


def codex_cmd(kind, arm, rd, repo, store):
    cmd = ["timeout", "-s", "KILL", str(DEADLINE[kind]), "nice", "-n", "10", "codex", "exec",
           "--ignore-user-config", "--ephemeral", "--ignore-rules", "--json",
           "-m", MODEL, "-c", f"model_reasoning_effort={EFFORT}", "-c", "approval_policy=never",
           "-c", "web_search=disabled", "-C", repo, "-o", os.path.join(rd, "log", "last.txt")]
    for f in OFF:
        cmd += ["--disable", f]
    if kind in SCHEMA:
        cmd += ["-s", "read-only", "--output-schema", os.path.join(S, f"{kind}-schema.json")]
    else:
        cmd += ["-s", "workspace-write", "--add-dir", os.path.join(rd, "log"), "--add-dir", LOCKS]
    if arm != "without":
        cmd += ["-c", f'mcp_servers.nanoanalyzer.command="{BINS[arm]}"',
                "-c", f'mcp_servers.nanoanalyzer.args=["-C","{repo}","mcp"]',
                "-c", f'mcp_servers.nanoanalyzer.env={{NANOANALYZER_STORE="{store}"}}',
                "-c", "mcp_servers.nanoanalyzer.tool_timeout_sec=300",
                "-c", "mcp_servers.nanoanalyzer.startup_timeout_sec=60"]
    return cmd


def events_summary(path, repo):
    """Tokens, tool calls, MCP use, cargo test runs and test counts from codex's JSONL events."""
    s = dict(input_tokens=0, cached_input_tokens=0, output_tokens=0, reasoning_tokens=0, turns=0,
             commands=0, mcp_calls=0, mcp_errors=0, mcp_bytes=0, mcp_tools={}, mcp_parts={},
             test_runs=0, tests_run=0, outside_reads=[], spawns=0, patches=0, bypass=[])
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
            if re.search(r"\.cargo/bin|\brustup\b|RUSTUP_HOME", c):
                s["bypass"].append(c[:200])
        elif ty == "mcp_tool_call":
            s["mcp_calls"] += 1
            tool = it.get("tool", "?")
            s["mcp_tools"][tool] = s["mcp_tools"].get(tool, 0) + 1
            if tool == "context":
                part = (it.get("arguments") or {}).get("part") or "brief"
                s["mcp_parts"][part] = s["mcp_parts"].get(part, 0) + 1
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


def local(name):
    """A module of this directory; bench/compare has a `score.py` too."""
    import importlib.util
    spec = importlib.util.spec_from_file_location(f"agent_eval_{name}", os.path.join(HERE, f"{name}.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def changed_items(repo):
    """The non-test items that the working tree changed against HEAD, from the syn oracle, as
    `(file, leaf, container)`. Commits the tree first."""
    import oracle  # noqa: E402
    is_test = local("tasks").is_test
    leaf_and_container = local("score").leaf_and_container
    git(repo, "add", "-A")
    p = sh(["git", "-C", repo, "commit", "-q", "--no-verify", "-m", "agent"], 120)
    if p.returncode:
        return []
    rec = oracle.oracle_commit(ORACLE, repo, "HEAD")
    out = []
    for e in rec["items"]:
        if e["op"] in "~->" and not is_test(e):
            out.append((e.get("from_file", e["file"]) if e["op"] == ">" else e["file"],
                        *leaf_and_container(e["name"])))
    return out


def evaluate_sig(t, repo, home=None):
    """`cargo check` of the workspace, and whether the tree changed every truth item: the
    function and the callers that the commit updated."""
    leaf_and_container = local("score").leaf_and_container
    diff = git(repo, "diff", "HEAD")
    p = cargo(check_args(t, repo), repo, home=home)
    errors = len(re.findall(r"^error(\[E\d+\])?:", p.stderr, re.M))
    changed = changed_items(repo)
    missing = []
    for want in t["truth"]:
        leaf, cont = leaf_and_container(want["name"])
        if not any(f == want["file"] and l == leaf for f, l, _ in changed):
            missing.append(f"{want['file']}::{want['name']}")
    return dict(success=p.returncode == 0 and not missing, check_rc=p.returncode,
                check_errors=errors, missing=missing, updated=len(t["truth"]) - len(missing),
                n_truth=len(t["truth"]), diff_lines=len(diff.splitlines()))


def selfcheck(args):
    """The evaluator on the untouched parent must fail (with no regressions), and on the fix
    itself must succeed."""
    bad = 0
    for t in json.load(open(args.tasks))["tasks"]:
        kind = kind_of(t)
        for name, rev, want in (("parent", t["base"], False), ("fix", t["commit"], True)):
            d = os.path.join(S, "selfcheck", f"{t['id']}.{name}")
            shutil.rmtree(d, ignore_errors=True)
            checkout(t["repo"], t["base"], d)
            put_lock(t, d)
            clone_dir(os.path.join(S, "targets", t["repo"]), os.path.join(d, "target"))
            if kind == "sig":
                if name == "fix":
                    # The fix's tree, uncommitted on the parent, as an agent leaves it.
                    git(d, "read-tree", "-u", "--reset", t["commit"])
                r = evaluate_sig(t, d)
                ok = r["success"] == want
                print(f"{t['id']} {name}: success {r['success']}, check {r['check_rc']}, "
                      f"missing {len(r['missing'])}  {'ok' if ok else 'WRONG'}", flush=True)
            else:
                if name == "fix":
                    git(d, "checkout", "-q", "-f", rev)
                r = evaluate_fix(t, d)
                ok = r["success"] == want and r["n_regressions"] == 0
                print(f"{t['id']} {name}: success {r['success']}, truth failed {len(r['truth_failed'])}, "
                      f"regressions {r['n_regressions']} {r['regressions'][:3]}  {'ok' if ok else 'WRONG'}",
                      flush=True)
            bad += not ok
            shutil.rmtree(d)
    sys.exit(1 if bad else 0)


def put_lock(t, repo):
    """A base without a Cargo.lock (tokio does not commit one) gets the one that prebuild
    resolved for it, so that every run builds the same dependencies offline."""
    lock = os.path.join(S, "locks", f"{t['id']}.lock")
    if not os.path.exists(os.path.join(repo, "Cargo.lock")) and os.path.exists(lock):
        shutil.copy(lock, os.path.join(repo, "Cargo.lock"))


def prebuild(args):
    """Per repository: fetch the dependencies of every task's base into cargo-home (resolving
    a Cargo.lock for a base that has none), and build the first base's workspace into
    targets/<repo>."""
    tasks = json.load(open(args.tasks))["tasks"]
    built = set()
    os.makedirs(os.path.join(S, "locks"), exist_ok=True)
    for t in tasks:
        d = os.path.join(S, "prebuild", t["id"])
        shutil.rmtree(d, ignore_errors=True)
        checkout(t["repo"], t["base"], d)
        if not os.path.exists(os.path.join(d, "Cargo.lock")):
            p = cargo(["generate-lockfile"], d, dict(CARGO_NET_OFFLINE="false"))
            print(f"{t['id']}: lock {p.returncode} {p.stderr.strip()[-200:]}", file=sys.stderr)
            shutil.copy(os.path.join(d, "Cargo.lock"), os.path.join(S, "locks", f"{t['id']}.lock"))
        p = cargo(["fetch", "--locked"], d, dict(CARGO_NET_OFFLINE="false"))
        print(f"{t['id']}: fetch {p.returncode} {p.stderr.strip()[-200:]}", file=sys.stderr)
        if t["repo"] not in built:
            built.add(t["repo"])
            target = os.path.join(S, "targets", t["repo"])
            p = cargo(check_args(t, d), d, dict(CARGO_TARGET_DIR=target))
            print(f"{t['repo']}: check {p.returncode} {p.stderr.strip()[-300:]}", file=sys.stderr)
        shutil.rmtree(d)


SHIM_TEXT = """#!/bin/sh
# cargo for the eval agents: always under the machine cargo lock with 6 jobs, offline, with
# the real RUSTUP_HOME; logs each call with the time it waited for the lock.
now() { perl -MTime::HiRes=time -e 'printf "%.3f", time'; }
t0=$(now)
log=${EVAL_CARGO_LOG:-/dev/null}
export CARGO_BUILD_JOBS=6 CARGO_NET_OFFLINE=true RUSTUP_HOME=@RUSTUP@ PATH=@CARGOBIN@:$PATH
exec lockf -k @LOCK@ sh -c '
  t1=$(perl -MTime::HiRes=time -e "printf \\"%.3f\\", time")
  @CARGO@ "$@"; rc=$?
  t2=$(perl -MTime::HiRes=time -e "printf \\"%.3f\\", time")
  printf "%s\\t%s\\t%s\\t%s\\t%s\\n" "$0" "$t1" "$t2" "$rc" "$*" >> "'"$log"'"
  exit $rc' "$t0" "$@"
"""


def write_shim():
    os.makedirs(SHIM, exist_ok=True)
    os.makedirs(NO_RUSTUP, exist_ok=True)
    path = os.path.join(SHIM, "cargo")
    with open(path, "w") as f:
        f.write(SHIM_TEXT.replace("@RUSTUP@", RUSTUP_HOME).replace("@LOCK@", LOCK)
                .replace("@CARGO@", REAL_CARGO).replace("@CARGOBIN@", os.path.dirname(REAL_CARGO)))
    os.chmod(path, 0o755)


def agent_path():
    """PATH without the rustup proxies: cargo is the shim's."""
    cargo_bin = os.path.dirname(REAL_CARGO)
    keep = [p for p in os.environ["PATH"].split(":") if p and os.path.realpath(p) != os.path.realpath(cargo_bin)]
    return ":".join([SHIM, *keep])


def score_tests(answer, truth):
    """`(recall, named, matched)`: a truth test `package::target$path` is named when an answer,
    split on `::`, `/` and `$` and without `.rs`, ends with the path's segments."""
    segs = lambda a: [x for x in re.split(r"::|/|\$|\s+", re.sub(r"\.rs\b", "", a)) if x]  # noqa: E731
    answers = [segs(a) for a in dict.fromkeys((answer or {}).get("tests", []))]
    matched = 0
    for t in truth:
        path = segs(t.split("$", 1)[1])
        if any(a[-len(path):] == path for a in answers if len(a) >= len(path)):
            matched += 1
    return matched / len(truth), len(answers), matched


def one_run(t, kind, arm, rep, slot, out_dir):
    rid = f"{t['id']}.{arm}.{rep}"
    res_path = os.path.join(out_dir, f"{rid}.json")
    if os.path.exists(res_path):
        return
    rd = os.path.join(S, "runs", rid)
    shutil.rmtree(rd, ignore_errors=True)
    os.makedirs(os.path.join(rd, "log"))
    repo, store, home = (os.path.join(rd, x) for x in ("repo", "store", "cargo-home"))
    checkout(t["repo"], t["base"], repo)
    put_lock(t, repo)
    clone_dir(os.path.join(S, "stores", t["repo"]), store)
    clone_dir(os.path.join(S, "cargo-home"), home)
    if kind in WRITES:
        clone_dir(os.path.join(S, "targets", t["repo"]), os.path.join(repo, "target"))
    if kind == "tests":
        p = subprocess.run(["git", "-C", repo, "apply"], input=t["diff"], text=True,
                           capture_output=True)
        if p.returncode:
            raise RuntimeError(f"git apply: {p.stderr}")
    p = prompt(t, kind, arm, repo)
    binary = BINS.get(arm)
    na_commit = (open(binary + ".commit").read().strip()
                 if binary and os.path.exists(binary + ".commit") else None)
    with open(os.path.join(rd, "log", "prompt.txt"), "w") as f:
        f.write(p)
    env = dict(os.environ, PATH=agent_path(), CARGO_HOME=home, RUSTUP_HOME=NO_RUSTUP,
               CARGO_NET_OFFLINE="true", CARGO_BUILD_JOBS="6",
               EVAL_CARGO_LOG=os.path.join(rd, "log", "cargo.tsv"))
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
    if kind in SCHEMA:
        try:
            rec["answer"] = json.loads(last)
        except ValueError:
            rec["answer"], rec["answer_raw"] = None, last[-4000:]
    elif kind == "fix":
        rec["final"] = last[-4000:]
        rec.update(evaluate_fix(t, repo))
    else:
        rec["final"] = last[-4000:]
        rec.update(evaluate_sig(t, repo, home))
    with open(res_path, "w") as f:
        json.dump(rec, f, indent=1, sort_keys=True)
    for d in (repo, store, home):
        shutil.rmtree(d, ignore_errors=True)
    print(f"{rid}: {rec['wall_s']} s, tokens {rec['input_tokens']}+{rec['output_tokens']}, "
          f"mcp {rec['mcp_calls']}" + (f", success {rec['success']}" if kind in WRITES else ""),
          file=sys.stderr, flush=True)


def run(args):
    tasks = json.load(open(args.tasks))["tasks"]
    if args.only:
        tasks = [t for t in tasks if t["id"] in args.only.split(",")]
    for kind, schema in SCHEMA.items():
        with open(os.path.join(S, f"{kind}-schema.json"), "w") as f:
            json.dump(schema, f)
    write_shim()
    os.makedirs(args.out, exist_ok=True)
    rng = random.Random(args.seed)
    arms = args.arms.split(",")
    pairs = [(t, rep) for rep in range(args.reps) for t in tasks]
    rng.shuffle(pairs)
    if len(arms) == 2:
        # The arms of one pair start together, in a random slot order; the next pair starts
        # when both end, so both arms of a pair see the same machine.
        for t, rep in pairs:
            order = rng.sample(arms, len(arms))
            th = [threading.Thread(target=guarded, args=(t, kind_of(t), arm, rep, i, args.out))
                  for i, arm in enumerate(order)]
            for x in th:
                x.start()
            for x in th:
                x.join()
        return
    # More arms: the runs of one pair are queued together, arms in a random order, 2 at a time.
    jobs = [(t, arm, rep) for t, rep in pairs for arm in rng.sample(arms, len(arms))]
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        for i, (t, arm, rep) in enumerate(jobs):
            pool.submit(guarded, t, kind_of(t), arm, rep, i % 2, args.out)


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
    p = sub.add_parser("prebuild")
    p.add_argument("--tasks", required=True)
    p = sub.add_parser("run")
    p.add_argument("--tasks", required=True)
    p.add_argument("--reps", type=int, default=2)
    p.add_argument("--only")
    p.add_argument("--arms", default="with,without")
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("--out", default=os.path.join(S, "results"))
    args = ap.parse_args()
    {"warm": warm, "verify": verify, "selfcheck": selfcheck, "prebuild": prebuild,
     "run": run}[args.cmd](args)


if __name__ == "__main__":
    main()
