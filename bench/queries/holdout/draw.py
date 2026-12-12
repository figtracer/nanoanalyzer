#!/usr/bin/env python3
"""Draws holdout use sites for `defs NAME --from FILE`, with a fixed seed.

usage: draw.py REPO REV SEED COUNT EXCLUDE_SAMPLE.tsv

A use site is an identifier token in code (comments, strings, char literals and attributes
blanked) of a random `.rs` file, picked uniformly among the file's tokens. It is kept only if the name is not in the
existing sample, is not a keyword or primitive type, is not the name being defined on that
token (after `fn`, `struct`, `enum`, `trait`, `type`, `const`, `static`, `mod`, `union`,
`macro_rules!`, `let`), and some definition of the name exists in the repository by a plain
regex (item, field or variant). Prints TSV: name, file, line, column, line text. Locals,
parameters and external names still pass these filters; they are removed by hand when the
truth is written (see the truth files).

Python 3 standard library only.
"""
import random
import re
import subprocess
import sys

repo, rev, seed, count, sample = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4]), sys.argv[5]
rng = random.Random(seed)
excluded = {l.split("\t")[0] for l in open(sample) if l.strip() and not l.startswith("#")}
files = sorted(f for f in subprocess.run(["git", "-C", repo, "ls-tree", "-r", "--name-only", rev],
                                         capture_output=True, text=True, check=True).stdout.split("\n")
               if f.endswith(".rs"))
KW = set("""as break const continue crate else enum extern false fn for if impl in let loop match
mod move mut pub ref return self Self static struct super trait true type unsafe use where while
async await dyn abstract become box do final macro override priv typeof unsized virtual yield try
gen union macro_rules u8 u16 u32 u64 u128 usize i8 i16 i32 i64 i128 isize f32 f64 bool char str
_""".split())
DEFINERS = {"fn", "struct", "enum", "trait", "type", "const", "static", "mod", "union", "let",
            "macro_rules"}


RAW = re.compile(r'(?:b|c)?r(#*)"')
CHAR = re.compile(r"'(\\.[^']*|[^'\\])'")


def blank(src):
    """Replaces comments, strings and char literals with spaces, keeping offsets and newlines."""
    out = list(src)
    i, n = 0, len(src)

    def clear(a, b):
        for k in range(a, b):
            if out[k] != "\n":
                out[k] = " "

    while i < n:
        c = src[i]
        if src.startswith("//", i):
            j = src.find("\n", i)
            j = n if j < 0 else j
            clear(i, j)
            i = j
        elif src.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif src.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            clear(i, j)
            i = j
        elif (m := RAW.match(src, i)) and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")):
            end = src.find('"' + m.group(1), m.end())
            j = n if end < 0 else end + 1 + len(m.group(1))
            clear(i, j)
            i = j
        elif c == '"':
            j = i + 1
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            clear(i, j + 1)
            i = j + 1
        elif c == "'" and (m := CHAR.match(src, i)):
            clear(i, m.end())
            i = m.end()
        elif src.startswith("#[", i) or src.startswith("#![", i):
            # An attribute: blank it to its closing bracket.
            j, depth = src.index("[", i), 0
            while j < n:
                depth += {"[": 1, "]": -1}.get(src[j], 0)
                j += 1
                if depth == 0:
                    break
            clear(i, j)
            i = j
        else:
            i += 1
    return "".join(out)


def defined(name):
    pat = (rf"(\b(fn|struct|enum|trait|type|const|static|mod|union)\s+{name}\b|"
           rf"macro_rules!\s*{name}\b|^\s*(pub(\([^)]*\))?\s+)?{name}\s*:[^:]|"
           rf"^\s*{name}\s*[,({{=])")
    p = subprocess.run(["git", "-C", repo, "grep", "-q", "-P", pat, rev, "--", "*.rs"])
    return p.returncode == 0


out = 0
tried = set()
while out < count:
    f = rng.choice(files)
    src = subprocess.run(["git", "-C", repo, "show", f"{rev}:{f}"], capture_output=True,
                         text=True, errors="replace").stdout
    code = blank(src)
    toks = list(re.finditer(r"(?<![\w#'])(?:r#)?[A-Za-z_]\w*", code))
    if not toks:
        continue
    m = rng.choice(toks)
    name = m.group(0).removeprefix("r#")
    if name in KW or name in excluded or (name, f) in tried:
        continue
    tried.add((name, f))
    before = re.findall(r"[A-Za-z_]\w*|!", code[max(0, m.start() - 40):m.start()])
    if before and (before[-1] in DEFINERS or before[-1] == "!" and "macro_rules" in before[-2:]
                   or before[-2:] == ["let", "mut"]):
        continue
    if not defined(name):
        continue
    line = code.count("\n", 0, m.start()) + 1
    col = m.start() - (code.rfind("\n", 0, m.start()) + 1) + 1
    text = src.split("\n")[line - 1].strip()
    print(f"{name}\t{f}\t{line}\t{col}\t{text}")
    out += 1
