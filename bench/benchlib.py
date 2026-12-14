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


# Every external command runs under `timeout -s KILL` with a deadline in seconds.
DEADLINE = 300


def run(cmd, cwd=None, env=None, deadline=DEADLINE):
    """Runs `cmd` and kills it after `deadline` seconds. Returns the CompletedProcess."""
    return subprocess.run(["timeout", "-s", "KILL", str(deadline), *cmd], capture_output=True,
                          cwd=cwd, env=env)


def add_macros_arg(ap):
    """The `--macros` option of a scorer: runs the binary with `--macros`, against the
    baseline of that mode."""
    ap.add_argument("--macros", action="store_true",
                    help="run with --macros and check against the macros-mode baseline")


def mode(args, baseline):
    """The binary's flags for the scorer's mode, and the baseline file of that mode:
    `x.json`, or `x-macros.json` with `--macros`."""
    if not args.macros:
        return [], baseline
    return ["--macros"], baseline.removesuffix(".json") + "-macros.json"


def run_json(binary, repo, args, store):
    """Runs `nanoanalyzer -C repo --format json args` with a private store and returns the
    parsed JSON object."""
    env = dict(os.environ, NANOANALYZER_STORE=store)
    p = run([binary, "-C", repo, "--format", "json", *args], env=env)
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


def _varint(b, i):
    r = s = 0
    while True:
        c = b[i]
        i += 1
        r |= (c & 0x7F) << s
        if c < 0x80:
            return r, i
        s += 7


def _fields(b):
    """Protobuf fields of a message as `(number, wire type, value)`."""
    i = 0
    while i < len(b):
        key, i = _varint(b, i)
        f, wt = key >> 3, key & 7
        if wt == 0:
            v, i = _varint(b, i)
        elif wt == 2:
            n, i = _varint(b, i)
            v, i = b[i:i + n], i + n
        elif wt == 1:
            v, i = b[i:i + 8], i + 8
        elif wt == 5:
            v, i = b[i:i + 4], i + 4
        else:
            raise ValueError(f"wire type {wt}")
        yield f, wt, v


def _packed(v):
    out, i = [], 0
    while i < len(v):
        x, i = _varint(v, i)
        out.append(x)
    return out


def read_scip(path):
    """Documents of a SCIP index as `(relative path, occurrences, kinds)`. An occurrence is
    `(symbol, (line, start column, end line, end column), roles)`, 0-based. `kinds` maps a
    symbol to its SymbolInformation kind."""
    with open(path, "rb") as f:
        data = f.read()
    docs = []
    for f, _, v in _fields(data):
        if f != 2:  # Index.documents
            continue
        rel, occs, kinds = "", [], {}
        for g, wt, w in _fields(v):
            if g == 1:  # Document.relative_path
                rel = w.decode()
            elif g == 2:  # Document.occurrences
                rng, sym, roles = [], "", 0
                for h, hwt, x in _fields(w):
                    if h == 1:
                        rng += _packed(x) if hwt == 2 else [x]
                    elif h == 2:
                        sym = x.decode()
                    elif h == 3:
                        roles = x
                if len(rng) == 3:
                    rng = [rng[0], rng[1], rng[0], rng[2]]
                occs.append((sym, tuple(rng), roles))
            elif g == 3:  # Document.symbols
                sym, kind = "", 0
                for h, _, x in _fields(w):
                    if h == 1:
                        sym = x.decode()
                    elif h == 5:
                        kind = x
                kinds[sym] = kind
        docs.append((rel, occs, kinds))
    return docs
