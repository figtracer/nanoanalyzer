#!/usr/bin/env python3
"""Per-test coverage of a workspace's nextest suite, imported with one `coverage import --suite`.

Builds the tests with `-C instrument-coverage` in a target directory of their own and runs
`cargo nextest run` with this script as the target runner. Nextest runs each test in its own
process; the runner points `LLVM_PROFILE_FILE` at a directory of the test, with `%1m`, so the
test and every process it starts write one profile per binary there, merged online. Then, per
test, `llvm-profdata merge` and `llvm-cov export -format=lcov` with the binaries whose profiles
are there, and one `nanoanalyzer coverage import <rev> --suite <list>`.

A test is left out of the list, so that `tests --coverage` keeps it, when its own binary wrote
no profile (it was killed or timed out), or a process it started is of a binary that is not
known: neither a test binary nor a binary target of the workspace.

The repository must be checked out at <rev>. Prints a JSON summary: counts, sizes and seconds
of each phase. Python 3 standard library only.

usage: suite.py --repo DIR --rev REV --work DIR [--bin PATH] [--store DIR] [--jobs N]
       suite.py wrap <binary> <args>...   (the target runner)
"""

import argparse
import concurrent.futures
import glob
import hashlib
import json
import os
import shutil
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from benchlib import run  # noqa: E402

DEADLINE = 3600
# Files that are not the repository's: the standard library and dependencies.
IGNORE = r"/rustc/|/\.cargo/registry/|/\.cargo/git/|/\.rustup/"
# As mutate.py: a test that runs longer is stopped, and then writes no profile.
TIMEOUT = """[profile.default]
slow-timeout = { period = "30s", terminate-after = 2 }
"""


def wrap(argv):
    """The target runner: runs a test binary with its profile directory. A run that lists
    tests writes under `list/`, one that runs a test under `t/`."""
    binary, args = argv[0], argv[1:]
    root = os.environ["COVSEL_PROFILES"]
    listing = "--list" in args
    names = [a for a in args if not a.startswith("-")]
    name = "" if listing or not names else names[0]
    kind = "t" if name else "list"
    key = hashlib.sha1(f"{binary}\0{name}".encode()).hexdigest()[:24]
    d = os.path.join(root, kind, key)
    os.makedirs(d, exist_ok=True)
    with open(os.path.join(d, "meta"), "w") as f:
        f.write(f"{binary}\n{name}\n")
    env = dict(os.environ, LLVM_PROFILE_FILE=os.path.join(d, "%1m.profraw"))
    os.execve(binary, [binary, *args], env)


def host():
    out = subprocess.run(["rustc", "-vV"], capture_output=True, text=True, check=True).stdout
    return next(line.split(": ", 1)[1] for line in out.splitlines() if line.startswith("host: "))


def tools():
    sysroot = subprocess.run(["rustc", "--print", "sysroot"], capture_output=True, text=True,
                             check=True).stdout.strip()
    d = os.path.join(sysroot, "lib", "rustlib", host(), "bin")
    return os.path.join(d, "llvm-profdata"), os.path.join(d, "llvm-cov")


def signatures(d):
    """The binary signatures of the profiles in a directory: `<signature>_<pool>.profraw`."""
    out = set()
    for p in glob.glob(os.path.join(d, "*.profraw")):
        out.add(os.path.basename(p)[:-len(".profraw")].rsplit("_", 1)[0])
    return out


def meta(d):
    with open(os.path.join(d, "meta")) as f:
        binary, name = f.read().split("\n")[:2]
    return binary, name


def bin_targets(repo, env):
    """The names of the binary targets of the workspace's members."""
    p = run(["cargo", "metadata", "--no-deps", "--format-version", "1"], cwd=repo, env=env)
    if p.returncode != 0:
        sys.exit(f"cargo metadata: {p.stderr.decode(errors='replace')}")
    out = set()
    for pkg in json.loads(p.stdout)["packages"]:
        out.update(t["name"] for t in pkg["targets"] if "bin" in t["kind"])
    return sorted(out)


def probe(exe, d):
    """Runs a binary once with `--help` to learn its signature."""
    os.makedirs(d, exist_ok=True)
    env = dict(os.environ, LLVM_PROFILE_FILE=os.path.join(d, "%1m.profraw"))
    try:
        subprocess.run([exe, "--help"], env=env, stdin=subprocess.DEVNULL,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)
    except (subprocess.TimeoutExpired, OSError):
        pass
    return signatures(d)


def export(profdata, llvm_cov, d, by_sig, out_dir):
    """`(binary, name, report or None, why)` of one test's directory."""
    binary, name = meta(d)
    sigs = signatures(d)
    own = by_sig.get(("own", binary))
    if not own or not own & sigs:
        return binary, name, None, "no profile of its own binary"
    objects = set()
    for s in sigs:
        if s not in by_sig:
            return binary, name, None, "a process of an unknown binary"
        objects |= by_sig[s]
    merged = os.path.join(d, "t.profdata")
    raws = sorted(glob.glob(os.path.join(d, "*.profraw")))
    p = subprocess.run([profdata, "merge", "-sparse", *raws, "-o", merged], capture_output=True)
    if p.returncode != 0:
        return binary, name, None, "llvm-profdata failed"
    objects = sorted(objects)
    cmd = [llvm_cov, "export", "-format=lcov", f"-instr-profile={merged}", objects[0]]
    for o in objects[1:]:
        cmd += ["-object", o]
    cmd += [f"-ignore-filename-regex={IGNORE}"]
    report = os.path.join(out_dir, os.path.basename(d) + ".info")
    with open(report, "wb") as f:
        p = subprocess.run(cmd, stdout=f, stderr=subprocess.PIPE)
    if p.returncode != 0:
        return binary, name, None, "llvm-cov failed"
    return binary, name, report, None


def collect(a, base=None):
    """Collects and imports the suite's coverage as `a` says, in the environment `base`."""
    base = os.environ if base is None else base
    t0 = time.monotonic()
    work = os.path.abspath(a.work)
    profiles = os.path.join(work, "profiles")
    reports = os.path.join(work, "reports")
    for d in (profiles, reports):
        shutil.rmtree(d, ignore_errors=True)
        os.makedirs(d)
    config = os.path.join(work, "nextest.toml")
    with open(config, "w") as f:
        f.write(TIMEOUT)
    runner = f"{sys.executable} {os.path.abspath(__file__)} wrap"
    env = dict(base, CARGO_TARGET_DIR=os.path.join(work, "target"),
               RUSTFLAGS=(base.get("RUSTFLAGS", "") + " -C instrument-coverage").strip(),
               COVSEL_PROFILES=profiles, CARGO_TERM_COLOR="never")
    env[f"CARGO_TARGET_{host().upper().replace('-', '_')}_RUNNER"] = runner
    summary = {"rev": a.rev}
    # Build and list: the binary id of each test binary.
    p = run(["cargo", "nextest", "list", "--workspace", "--message-format", "json"],
            cwd=a.repo, env=env, deadline=DEADLINE)
    if p.returncode != 0:
        sys.exit(f"nextest list: {p.stderr.decode(errors='replace')[-4000:]}")
    ids = {}
    for bid, s in json.loads(p.stdout)["rust-suites"].items():
        ids[s["binary-path"]] = bid
    summary["build_list_secs"] = round(time.monotonic() - t0, 1)
    t1 = time.monotonic()
    run(["cargo", "nextest", "run", "--workspace", "--no-fail-fast", "--no-tests=pass",
         "--tool-config-file", f"covsel:{config}"], cwd=a.repo, env=env, deadline=DEADLINE)
    summary["run_secs"] = round(time.monotonic() - t1, 1)
    t2 = time.monotonic()
    # The signature of each binary: a test binary's from its listing, a binary target's from
    # one run of it.
    by_sig = {}
    for d in glob.glob(os.path.join(profiles, "list", "*")):
        binary, _ = meta(d)
        sigs = signatures(d)
        by_sig[("own", binary)] = sigs
        for s in sigs:
            by_sig.setdefault(s, set()).add(binary)
    exe = ".exe" if os.name == "nt" else ""
    for name in bin_targets(a.repo, env):
        path = os.path.join(work, "target", "debug", name + exe)
        if os.path.isfile(path):
            d = os.path.join(profiles, "probe", name)
            for s in probe(path, d):
                by_sig.setdefault(s, set()).add(path)
    profdata, llvm_cov = tools()
    dirs = sorted(glob.glob(os.path.join(profiles, "t", "*")))
    summary["profile_bytes"] = sum(os.path.getsize(f) for d in dirs
                                   for f in glob.glob(os.path.join(d, "*.profraw")))
    with concurrent.futures.ThreadPoolExecutor(a.jobs) as pool:
        done = list(pool.map(lambda d: export(profdata, llvm_cov, d, by_sig, reports), dirs))
    summary["export_secs"] = round(time.monotonic() - t2, 1)
    listed, left_out = [], {}
    for binary, name, report, why in done:
        bid = ids.get(binary)
        if bid is None:
            why = "binary not listed"
        if why:
            left_out[why] = left_out.get(why, 0) + 1
            continue
        listed.append(f"{bid}${name}\t{report}")
    listed.sort()
    suite = os.path.join(work, "suite.tsv")
    with open(suite, "w") as f:
        f.write("".join(line + "\n" for line in listed))
    summary["tests"] = len(listed)
    summary["left_out"] = left_out
    summary["report_bytes"] = sum(os.path.getsize(r.split("\t")[1]) for r in listed)
    if a.bin:
        t3 = time.monotonic()
        store_env = dict(os.environ, NANOANALYZER_STORE=a.store)
        p = run([a.bin, "-C", a.repo, "--format", "json", "coverage", "import", a.rev,
                 "--suite", suite], env=store_env, deadline=DEADLINE)
        if p.returncode != 0:
            sys.exit(f"coverage import: {p.stderr.decode(errors='replace')}")
        summary["import"] = json.loads(p.stdout)
        summary["import_secs"] = round(time.monotonic() - t3, 1)
    if not a.keep:
        shutil.rmtree(profiles, ignore_errors=True)
        if a.bin:
            shutil.rmtree(reports, ignore_errors=True)
    summary["secs"] = round(time.monotonic() - t0, 1)
    return summary


def main():
    if len(sys.argv) > 2 and sys.argv[1] == "wrap":
        wrap(sys.argv[2:])
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--repo", required=True)
    ap.add_argument("--rev", required=True)
    ap.add_argument("--work", required=True, help="the target directory, profiles and reports")
    ap.add_argument("--bin", help="nanoanalyzer: import the suite into --store")
    ap.add_argument("--store")
    ap.add_argument("--jobs", type=int, default=os.cpu_count() or 2)
    ap.add_argument("--keep", action="store_true",
                    help="keep the profiles, and the reports once imported")
    a = ap.parse_args()
    if a.bin and not a.store:
        sys.exit("--bin needs --store")
    print(json.dumps(collect(a)), flush=True)


if __name__ == "__main__":
    main()
