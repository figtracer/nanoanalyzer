#!/usr/bin/env bash
# A repository whose only deep code is a fn of 5000 nested blocks.
set -eu
d=$1
mkdir -p "$d/src"
git -C "$d" init -q
python3 - "$d" <<'PY'
import sys
d = sys.argv[1]
n = 5000
open(f"{d}/src/a.rs", "w").write("pub fn a() {}\n")
open(f"{d}/src/f.rs", "w").write("pub fn f() " + "{ " * n + "} " * n + "\n")
PY
git -C "$d" add -A
git -C "$d" -c user.name=t -c user.email=t@t commit -qm c
