#!/usr/bin/env bash
# A repository whose only deep code is a path of 40000 segments.
set -eu
d=$1
mkdir -p "$d/src"
git -C "$d" init -q
python3 - "$d" <<'PY'
import sys
d = sys.argv[1]
open(f"{d}/src/a.rs", "w").write("pub fn a() {}\n")
open(f"{d}/src/p.rs", "w").write("pub fn p() { a" + "::a" * 40000 + "; }\n")
PY
git -C "$d" add -A
git -C "$d" -c user.name=t -c user.email=t@t commit -qm c
