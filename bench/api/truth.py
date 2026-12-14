#!/usr/bin/env python3
"""Runs cargo-semver-checks on every adjacent release pair of `releases.tsv` and keeps its
output, the ground truth for `api`. It builds rustdoc JSON for each version, so it runs on
GitHub Actions only (proof-na-api.yml), never on a laptop.

Each pair runs as a patch release (`--release-type patch`), so every major and minor finding
is reported. The output goes to <out>/<crate>/<old>..<new>.txt with the exit status and the
wall time in <out>/<crate>/times.tsv.

usage: truth.py --rel DIR --out DIR [--crate NAME] [--bin cargo-semver-checks]
"""

import argparse
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import fetch  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rel", required=True, help="fetch.py --dirs output")
    ap.add_argument("--out", required=True)
    ap.add_argument("--crate")
    ap.add_argument("--bin", default="cargo-semver-checks")
    args = ap.parse_args()
    for name, versions in fetch.chains(args.crate):
        out = os.path.join(args.out, name)
        os.makedirs(out, exist_ok=True)
        times = []
        for old, new in zip(versions, versions[1:]):
            src = os.path.join(args.rel, "src", name)
            cmd = ["timeout", "-s", "KILL", "1800", args.bin, "semver-checks", "check-release",
                   "--manifest-path", os.path.join(src, new, "Cargo.toml"),
                   "--baseline-root", os.path.join(src, old),
                   "--release-type", "patch", "--color", "never"]
            start = time.monotonic()
            p = subprocess.run(cmd, capture_output=True)
            secs = time.monotonic() - start
            with open(os.path.join(out, f"{old}..{new}.txt"), "wb") as f:
                f.write(p.stdout + b"\n--- stderr ---\n" + p.stderr)
            times.append(f"{old}\t{new}\t{p.returncode}\t{secs:.2f}\n")
            print(f"{name} {old}..{new}: status {p.returncode}, {secs:.1f} s", flush=True)
        with open(os.path.join(out, "times.tsv"), "w") as f:
            f.writelines(times)


if __name__ == "__main__":
    main()
