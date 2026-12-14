#!/usr/bin/env python3
"""Builds one git repository per crate of `releases.tsv`: one commit per published version, in
release order, tagged v<version>, from the .crate files of crates.io. Each file is checked
against the SHA-256 of the crates.io index. With --dirs, each version is also left unpacked
under <out>/src/<crate>/<version>, for cargo-semver-checks.

usage: fetch.py --out DIR [--crate NAME] [--dirs]
"""

import argparse
import hashlib
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import benchlib  # noqa: E402

AGENT = {"User-Agent": "nanoanalyzer-bench"}


def chains(only=None):
    out = []
    for name, versions in benchlib.read_tsv(os.path.join(HERE, "releases.tsv")):
        if only in (None, name):
            out.append((name, versions.split()))
    return out


def get(url):
    with urllib.request.urlopen(urllib.request.Request(url, headers=AGENT), timeout=120) as r:
        return r.read()


def index_path(name):
    n = name.lower()
    if len(n) <= 2:
        return f"{len(n)}/{n}"
    if len(n) == 3:
        return f"3/{n[0]}/{n}"
    return f"{n[:2]}/{n[2:4]}/{n}"


def checksums(name):
    rows = [json.loads(l) for l in get(f"https://index.crates.io/{index_path(name)}").splitlines()]
    return {r["vers"]: r["cksum"] for r in rows}


def crate_file(cache, name, version, sums):
    path = os.path.join(cache, f"{name}-{version}.crate")
    if not os.path.exists(path):
        data = get(f"https://static.crates.io/crates/{name}/{name}-{version}.crate")
        with open(path + ".tmp", "wb") as f:
            f.write(data)
        os.replace(path + ".tmp", path)
    with open(path, "rb") as f:
        data = f.read()
    if hashlib.sha256(data).hexdigest() != sums[version]:
        sys.exit(f"{name} {version}: checksum differs from the crates.io index")
    return data


def unpack(data, dest):
    """Unpacks a .crate into `dest`, without its top directory."""
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as t:
        for m in t.getmembers():
            parts = m.name.split("/", 1)
            if len(parts) < 2 or not parts[1] or ".." in parts[1].split("/"):
                continue
            if not (m.isfile() or m.isdir()):
                continue
            target = os.path.join(dest, parts[1])
            if m.isdir():
                os.makedirs(target, exist_ok=True)
                continue
            os.makedirs(os.path.dirname(target), exist_ok=True)
            with t.extractfile(m) as src, open(target, "wb") as out:
                shutil.copyfileobj(src, out)


def git(repo, *args, env=None):
    p = subprocess.run(["git", "-C", repo, *args], capture_output=True, env=env)
    if p.returncode != 0:
        sys.exit(f"git {' '.join(args)}: {p.stderr.decode(errors='replace')}")
    return p.stdout.decode()


def build(out, name, versions, dirs):
    cache = os.path.join(out, "cache")
    os.makedirs(cache, exist_ok=True)
    sums = checksums(name)
    repo = os.path.join(out, name)
    if os.path.exists(os.path.join(repo, ".git")):
        tags = git(repo, "tag").split()
        if tags == sorted(f"v{v}" for v in versions) or set(tags) == {f"v{v}" for v in versions}:
            print(f"{name}: {len(versions)} versions, already built")
            return
        shutil.rmtree(repo)
    os.makedirs(repo)
    git(repo, "init", "-q", "-b", "main")
    for k, version in enumerate(versions):
        data = crate_file(cache, name, version, sums)
        for entry in os.listdir(repo):
            if entry != ".git":
                p = os.path.join(repo, entry)
                shutil.rmtree(p) if os.path.isdir(p) and not os.path.islink(p) else os.remove(p)
        unpack(data, repo)
        if dirs:
            d = os.path.join(out, "src", name, version)
            if not os.path.exists(d):
                os.makedirs(d)
                unpack(data, d)
        date = f"{1700000000 + k * 86400} +0000"
        env = dict(os.environ, GIT_AUTHOR_NAME="crates.io", GIT_AUTHOR_EMAIL="crates@invalid",
                   GIT_COMMITTER_NAME="crates.io", GIT_COMMITTER_EMAIL="crates@invalid",
                   GIT_AUTHOR_DATE=date, GIT_COMMITTER_DATE=date)
        git(repo, "add", "-A", "-f")
        git(repo, "commit", "-q", "--allow-empty", "-m", f"{name} {version}", env=env)
        git(repo, "tag", f"v{version}")
    print(f"{name}: {len(versions)} versions")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--crate")
    ap.add_argument("--dirs", action="store_true")
    args = ap.parse_args()
    for name, versions in chains(args.crate):
        build(args.out, name, versions, args.dirs)


if __name__ == "__main__":
    main()
