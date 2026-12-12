#!/usr/bin/env bash
# A repository with deep code: 5000 nested blocks in a fn, a macro whose expansion is 5000
# blocks deep, and 20000 small fns.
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
open(f"{d}/src/m.rs", "w").write("macro_rules! m { ($($t:tt)*) => { pub fn g() $($t)* }; }\nm!(" + "{ " * n + "} " * n + ");\n")
open(f"{d}/src/z.rs", "w").write("".join(f"pub fn z{i}() {{}}\n" for i in range(20000)))
PY
git -C "$d" add -A
git -C "$d" -c user.name=t -c user.email=t@t commit -qm c
