"""Helpers shared by the benchmark scorers. Python 3 standard library only."""

import json
import os
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DEFAULT_BIN = os.path.join(ROOT, "target", "release", "nanoanalyzer")
# The JSON schema version that the scorers read (docs/cli.md). Version 2 added item moves.
JSON_VERSION = 2


def run_json(binary, repo, args, store):
    """Runs `nanoanalyzer -C repo --format json args` with a private store and returns the
    parsed JSON object."""
    env = dict(os.environ, NANOANALYZER_STORE=store)
    p = subprocess.run([binary, "-C", repo, "--format", "json", *args],
                       capture_output=True, env=env)
    if p.returncode != 0:
        sys.exit(f"nanoanalyzer {' '.join(args)} failed in {repo}:\n{p.stderr.decode(errors='replace')}")
    out = json.loads(p.stdout)
    if out.get("version") != JSON_VERSION:
        sys.exit(f"nanoanalyzer {' '.join(args)}: JSON version {out.get('version')}, "
                 f"the scorers read version {JSON_VERSION}")
    return out


def private_store():
    """A temporary directory for one run's store. The caller removes it."""
    return tempfile.TemporaryDirectory(prefix="nanoanalyzer-bench-")


def has_commit(repo, sha):
    p = subprocess.run(["git", "-C", repo, "cat-file", "-e", f"{sha}^{{commit}}"],
                       capture_output=True)
    return p.returncode == 0


def read_tsv(path):
    """Rows of a tab-separated file, without blank lines and `#` comment lines."""
    rows = []
    with open(path) as f:
        for line in f:
            line = line.rstrip("\n")
            if line.strip() and not line.startswith("#"):
                rows.append(line.split("\t"))
    return rows


def load_baseline(path):
    if not os.path.exists(path):
        return None
    with open(path) as f:
        return json.load(f)


def save_baseline(path, data):
    with open(path, "w") as f:
        json.dump(data, f, indent=1, sort_keys=True)
        f.write("\n")


def ratio(a, b):
    return a / b if b else 1.0
