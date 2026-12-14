#!/usr/bin/env python3
"""Differential fuzzer of resolved edges against rustc.

Each seed gives a small crate: modules, imports, structs, traits, impls (inherent, for a
reference, for a box, blanket, for some arguments of a generic type, `Deref`, `Iterator`),
macros, `macro_rules!` that declare functions, impls and modules (directly, through another
macro, from a `#[macro_use]` module, or with `cfg` twins), and calls (methods, paths, in
closures, patterns, loops and macro arguments). Every function that a call can reach is
`#[deprecated(note = "Dn")]`, so rustc names the function that it picked at each call; a
macro is given the note and the name, so the function is at its name in the call. A
certain answer of `nanoanalyzer edges` (resolved, dispatch or external) that differs from it
is wrong.

    edges_fuzz.py --bin target/release/nanoanalyzer --seeds 0:200 --jobs 2 --out DIR

Statements, imports, derives and impls that rustc rejects are dropped, and the crate is
checked again. Prints totals and one line per wrong answer; writes each wrong case to
DIR/<seed>.rs. Exit code 1 if any answer is wrong.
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
import tempfile

METHODS = ["m", "go", "len", "into", "clone", "next", "count", "get"]
SELVES = ["self", "&self", "&mut self"]
FREE = ["f", "g", "h"]
# Names that only `macro_rules!` declare: functions, methods and modules.
MADE = ["p", "q", "r"]
MADE_METHODS = ["mx", "my"]
MADE_MODS = ["ma", "mb"]


class Crate:
    """A crate as lines, with the function of each deprecation note."""

    def __init__(self, rng):
        self.rng = rng
        self.lines = []
        self.ids = {}  # line of a deprecated fn -> its note
        self.impl_of = {}  # line of a trait impl's fn -> line of the trait's fn
        self.named = {}  # line of a macro call -> the name of the fn that it declares
        self.n = 0

    def emit(self, text):
        self.lines.append(text)
        return len(self.lines)

    def made(self, text, name):
        """A call of a macro that declares the deprecated fn `name`, given its note: `{}` in
        `text`. Other items that the call declares, as a module, are on the same line."""
        self.n += 1
        line = self.emit(text.format(f'"D{self.n}"'))
        self.ids[line] = f"D{self.n}"
        self.named[line] = name
        return line

    def dep(self, text):
        """A deprecated fn on its own line."""
        self.n += 1
        line = self.emit(f'#[deprecated(note = "D{self.n}")] {text}')
        self.ids[line] = f"D{self.n}"
        return line


def ctor(ty, structs):
    kind = structs[ty]
    return ty if kind == "unit" else f"{ty}({ctor(kind, structs)})"


def generate(seed):
    rng = random.Random(seed)
    c = Crate(rng)
    c.emit("#![allow(dead_code, unused, non_snake_case, non_camel_case_types, unused_must_use)]")
    c.emit("#![allow(clippy::all, unconditional_recursion, noop_method_call, suspicious_double_ref_op)]")
    # Structs: unit, or a tuple struct around an earlier one.
    structs, copy = {}, set()
    for i in range(rng.randint(2, 4)):
        name = f"S{i}"
        inner = rng.choice([s for s in structs if structs[s] == "unit"]) if structs and rng.random() < 0.4 else None
        structs[name] = inner or "unit"
        derive = rng.choice(["", "#[derive(Clone, Copy)] ", "#[derive(Clone, Copy, PartialEq)] "])
        if inner is not None and inner not in copy:
            derive = ""
        if derive:
            copy.add(name)
        body = ";" if inner is None else f"(pub {inner});"
        c.emit(f"{derive}pub struct {name}{body}")
    names = list(structs)
    # Traits, some with a supertrait or a standard one.
    traits = {}
    for i in range(rng.randint(1, 3)):
        t = f"T{i}"
        sup = rng.choice(["", "", f": T{i-1}" if i else ""])
        c.emit(f"pub trait {t}{sup} {{")
        fns = {}
        for name in rng.sample(METHODS, rng.randint(1, 3)):
            s = rng.choice(SELVES)
            where = " where Self: Sized" if s == "self" else ""
            fns[name] = (c.dep(f"fn {name}({s}) -> u8{where} {{ 0 }}"), s)
        c.emit("}")
        traits[t] = fns
    # Inherent impls.
    inherent = {}
    for s in names:
        if rng.random() < 0.8:
            c.emit(f"impl {s} {{")
            ret = rng.choice(names)
            c.dep(f"pub fn new() -> {s} {{ {ctor(s, structs)} }}")
            for name in rng.sample(METHODS, rng.randint(1, 3)):
                r = rng.choice(["u8", "u8", ret])
                body = "0" if r == "u8" else ctor(r, structs)
                c.dep(f"pub fn {name}({rng.choice(SELVES)}) -> {r} {{ {body} }}")
                inherent.setdefault(s, []).append(name)
            c.emit("}")
    # Trait impls: for a type, a reference, a box, or blanket for one trait.
    blanket = None
    for t, fns in traits.items():
        if blanket is None and rng.random() < 0.25:
            blanket = t
            bound = rng.choice(["", ": Clone", ": Copy"])
            c.emit(f"impl<X{bound}> {t} for X {{}}")
            continue
        for s in rng.sample(names, rng.randint(0, len(names))):
            target = rng.choice([s, s, s, f"&{s}", f"Box<{s}>"])
            c.emit(f"impl {t} for {target} {{")
            for name, (line, slf) in fns.items():
                if rng.random() < 0.5:
                    where = " where Self: Sized" if slf == "self" else ""
                    body = f"self.{rng.choice(METHODS)}(); 1" if rng.random() < 0.3 else "1"
                    c.impl_of[c.emit(f"    fn {name}({slf}) -> u8{where} {{ {body} }}")] = line
            c.emit("}")
    # A generic wrapper: an impl for every argument, and one for some.
    c.emit("pub struct W<Q>(pub Q);")
    c.emit("impl<Q> W<Q> {")
    for name in rng.sample(METHODS, rng.randint(1, 2)):
        c.dep(f"pub fn {name}({rng.choice(SELVES)}) -> u8 {{ 0 }}")
    c.emit("}")
    w_arg = rng.choice(names)
    c.emit(f"impl W<{w_arg}> {{")
    for name in rng.sample(METHODS, rng.randint(1, 2)):
        c.dep(f"pub fn {name}({rng.choice(SELVES)}) -> u8 {{ 0 }}")
    c.emit("}")
    # Deref of a tuple struct to what it holds, and an iterator.
    for s, inner in structs.items():
        if inner != "unit" and rng.random() < 0.5:
            c.emit(f"impl std::ops::Deref for {s} {{ type Target = {inner}; fn deref(&self) -> &{inner} {{ &self.0 }} }}")
    if rng.random() < 0.3:
        s = rng.choice(names)
        c.emit(f"impl Iterator for {s} {{ type Item = u8; fn next(&mut self) -> Option<u8> {{ None }} }}")
    # Free functions in modules, and the modules' callers.
    mods = ["a", "b"]
    c.free = {}
    for m in mods:
        c.emit(f"pub mod {m} {{")
        c.emit("    use super::*;")
        c.free[m] = rng.sample(FREE, rng.randint(1, 3))
        for f in c.free[m]:
            r = rng.choice(names)
            c.dep(f"pub fn {f}() -> {r} {{ {ctor(r, structs)} }}")
        c.emit("}")
    for f in rng.sample(FREE, rng.randint(0, 2)):
        r = rng.choice(names)
        c.dep(f"pub fn {f}() -> {r} {{ {ctor(r, structs)} }}")
    c.emit("macro_rules! same { ($e:expr) => { $e }; }")
    r = rng.choice(names)
    c.beside = rng.choice(FREE)
    c.emit(f"macro_rules! beside {{ ($e:expr) => {{ fn {c.beside}() -> {r} {{ {ctor(r, structs)} }} "
           "let _ = $e; }; }")
    rules(c, names, structs)
    for k in range(rng.randint(2, 4)):
        callers(c, k, names, traits, structs, mods)
    return c


def rules(c, names, structs):
    """`macro_rules!` that declare functions, impls and modules, and their calls."""
    rng = c.rng
    s = rng.choice(names)
    defs = [
        "macro_rules! mkfn { ($note:literal, $n:ident, $r:ident, $v:expr) => { "
        "#[deprecated(note = $note)] pub fn $n() -> $r { $v } }; }",
        "macro_rules! mkimpl { ($note:literal, $t:ty, $m:ident) => { impl $t { #[deprecated(note = $note)] "
        "pub fn $m(&self) -> u8 { 0 } } }; }",
        "macro_rules! mkmod { ($note:literal, $m:ident, $f:ident) => { pub mod $m { use super::*; "
        "#[deprecated(note = $note)] pub fn $f() -> u8 { 0 } } }; }",
        "macro_rules! fwd { ($($t:tt)*) => { mkfn! { $($t)* } }; }",
    ]
    where = rng.choice(["top", "top", "macro_use", "twins"])
    if where == "macro_use":
        c.emit("#[macro_use] mod defs {")
        for d in defs:
            c.emit("    " + d)
        c.emit("}")
    else:
        for d in defs:
            c.emit(d)
    if where == "twins":
        # Two `mkfn!` under two `cfg`s: rustc takes the one whose condition holds.
        c.emit("#[cfg(any())] macro_rules! mkfn { ($note:literal, $n:ident, $r:ident, $v:expr) => { "
               "pub fn other() {} }; }")
    c.made_fns, c.made_methods, c.made_mods = [], [], {}
    for f in rng.sample(MADE, rng.randint(1, len(MADE))):
        r = rng.choice(names)
        macro = rng.choice(["mkfn", "mkfn", "fwd"])
        c.made(f"{macro}!({{}}, {f}, {r}, {ctor(r, structs)});", f)
        c.made_fns.append(f)
    for m in rng.sample(MADE_METHODS, rng.randint(0, len(MADE_METHODS))):
        c.made(f"mkimpl!({{}}, {rng.choice(names)}, {m});", m)
        c.made_methods.append(m)
    for m in rng.sample(MADE_MODS, rng.randint(0, len(MADE_MODS))):
        f = rng.choice(FREE)
        c.made(f"mkmod!({{}}, {m}, {f});", f)
        c.made_mods[m] = f


def callers(c, k, names, traits, structs, mods):
    rng = c.rng
    inside = rng.choice([None, None] + mods)
    if inside:
        c.emit(f"pub mod c{k} {{ use super::*;")
    m = rng.choice(mods)
    imports = rng.choice(["", f"use {m}::*;", f"use {m}::{rng.choice(c.free[m])};",
                          f"use {m}::{rng.choice(c.free[m])} as {rng.choice(FREE)};",
                          f"use {mods[0]}::*; use {mods[1]}::*;"])
    if imports:
        c.emit(f"    {imports}")
    s = [rng.choice(names) for _ in range(5)]
    bound = " + ".join(rng.sample(list(traits), rng.randint(1, len(traits))))
    c.emit(f"pub fn c{k}<X: {bound}>(a: {s[0]}, b: &{s[1]}, mut c: &mut {s[2]}, d: Box<{s[3]}>, "
           f"o: Option<{s[4]}>, v: Vec<{s[0]}>, x: X) {{")
    made = [f"{f}()" for f in c.made_fns] + [f"{m}::{f}()" for m, f in c.made_mods.items()]
    recvs = made + ["a", "b", "c", "d", "x", "(&a)", "(&&a)", "*b", "*d", "o.unwrap()", "v[0]", "&v[0]",
             f"{rng.choice(names)}::new()", "Box::new(a)", f"{rng.choice(FREE)}()",
             f"{m}::{rng.choice(c.free[m])}()", "a.0", "b.0", "d.0", "(&mut a)", "W(a)", "W(&a)",
             f"W({rng.choice(names)}::new())"]
    tr = rng.choice(list(traits))
    paths = [f"{tr}::{rng.choice(METHODS)}(&a)", f"{rng.choice(names)}::{rng.choice(METHODS)}(&a)",
             f"<{s[0]} as {tr}>::{rng.choice(METHODS)}(a)", f"{rng.choice(names)}::{rng.choice(METHODS)}(a)",
             f"X::{rng.choice(METHODS)}(&x)"]
    # The names of local functions: each declared once, and not the one of `beside!`.
    local = [f for f in FREE if f != c.beside]
    rng.shuffle(local)
    besides = False
    for _ in range(rng.randint(8, 16)):
        r = rng.choice(recvs)
        call = f"{r}.{rng.choice(METHODS + c.made_methods)}()"
        if rng.random() < 0.3:
            call += f".{rng.choice(METHODS)}()"
        stmt = f"{call};"
        roll = rng.random()
        if rng.random() < 0.15:
            stmt = f"{rng.choice(paths)};"
        elif rng.random() < 0.05:
            stmt = f"use {m}::{rng.choice(c.free[m])};"
        elif rng.random() < 0.05 and local:
            r2 = rng.choice(names)
            stmt = f"fn {local.pop()}() -> {r2} {{ {ctor(r2, structs)} }} // stmt"
        m2 = rng.choice(METHODS)
        if roll < 0.08:
            stmt = f"match o {{ Some(z) => {{ z.{m2}(); }} None => {{}} }}"
        elif roll < 0.14:
            stmt = f"if let Some(z) = &o {{ z.{m2}(); }}"
        elif roll < 0.2:
            stmt = f"for z in {rng.choice(['&v', 'v.iter()', 'v.iter_mut()', 'v.clone()'])} {{ z.{m2}(); }}"
        elif roll < 0.25:
            stmt = f"let k = |z: {rng.choice(names)}| z.{m2}(); "
        elif roll < 0.32:
            stmt = f"same!({call});"
        elif roll < 0.36 and not besides:
            besides = True
            stmt = f"beside!({rng.choice(FREE)}().{m2}());"
        if rng.random() < 0.15:
            f = rng.choice(FREE)
            stmt = f"let {f} = || {ctor(rng.choice(names), structs)}; {f}().{rng.choice(METHODS)}();"
        elif rng.random() < 0.15:
            stmt = f"let y = {r}; y.{rng.choice(METHODS)}();"
        c.emit(f"    {stmt}")
    c.emit("}")
    if inside:
        c.emit("}")


def prune(lines, e):
    """Blanks the code that holds line `e`; false if it is not a statement, an import, a
    derive or an impl."""
    text = lines[e - 1]
    if not text:
        return True
    stmt = text.startswith("    ") and ("fn " not in text or text.endswith("// stmt"))
    if stmt or text.lstrip().startswith("use "):
        lines[e - 1] = ""
        return True
    if text.startswith("#[derive"):
        lines[e - 1] = text[text.index("]") + 2:]
        return True
    # The impl around the line: one line, or from `impl .. {` to `}`.
    start = e
    while not lines[start - 1].startswith("impl"):
        above = lines[start - 1]
        if start == 1 or above == "}" or start < e and above.startswith(("pub ", "#")):
            return False
        start -= 1
    end = start
    if lines[start - 1].endswith("{"):
        while lines[end - 1] != "}":
            end += 1
    for i in range(start, end + 1):
        lines[i - 1] = ""
    return True


def run(cmd, timeout, **kw):
    return subprocess.run(["timeout", "-s", "KILL", str(timeout)] + cmd, capture_output=True, text=True, **kw)


def rustc_truth(path, out, timeout):
    """The note at each (line, col) where rustc uses a deprecated fn, and the error lines."""
    p = run(["rustc", "--edition", "2021", "--crate-type", "lib", "--crate-name", "k", "--emit=metadata",
             "--error-format=short", "-o", out, path], timeout)
    truth, errors = {}, set()
    for line in p.stderr.splitlines():
        m = re.match(r".*lib\.rs:(\d+):(\d+): warning: use of deprecated [^`]*`[^`]*`: (D\d+)", line)
        if m:
            truth[(int(m[1]), int(m[2]))] = m[3]
            continue
        m = re.match(r".*lib\.rs:(\d+):\d+: error", line)
        if m:
            errors.add(int(m[1]))
        elif "error" in line and "aborting" not in line and "warning" not in line:
            errors.add(0)
    return truth, errors, p.returncode


def case(args, seed):
    c = generate(seed)
    d = tempfile.mkdtemp(prefix=f"fuzz{seed}-", dir=args.tmp)
    try:
        os.makedirs(f"{d}/r/src")
        open(f"{d}/r/Cargo.toml", "w").write('[package]\nname = "k"\nedition = "2021"\n')
        lines = list(c.lines)
        for _ in range(10):
            open(f"{d}/r/src/lib.rs", "w").write("\n".join(lines) + "\n")
            truth, errors, rc = rustc_truth(f"{d}/r/src/lib.rs", f"{d}/out.rmeta", args.timeout)
            if rc == 0:
                break
            # Drop what rustc rejects: a statement, an import, a derive or an impl. Lines stay
            # where they are.
            kept = [e for e in sorted(errors) if e == 0 or not prune(lines, e)]
            if kept or not errors:
                why = lines[kept[0] - 1].strip()[:30] if kept and kept[0] else "no line"
                return {"seed": seed, "valid": False, "why": why}
        else:
            return {"seed": seed, "valid": False, "why": "rounds"}
        g = ["git", "-C", f"{d}/r", "-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]
        subprocess.run(g + ["init", "-q", "-b", "main"], check=True)
        subprocess.run(g + ["add", "-A"], check=True)
        subprocess.run(g + ["commit", "-q", "-m", "c"], check=True)
        env = dict(os.environ, NANOANALYZER_STORE=f"{d}/store")
        na = run([args.bin, *(["--macros"] if args.macros else []), "-C", f"{d}/r", "edges", "HEAD"],
                 args.timeout, env=env)
        if na.returncode:
            return {"seed": seed, "valid": True, "error": na.stderr[-500:]}
        fn_lines = set(c.ids) | set(c.impl_of)
        res = {"seed": seed, "valid": True, "sites": 0, "certain": 0, "made": 0, "wrong": []}
        seen = set()
        for row in na.stdout.splitlines():
            at, kind, name, outcome, place = (row.split("\t") + [""] * 5)[:5]
            if kind not in ("call", "method"):
                continue
            _, ln, col = at.rsplit(":", 2)
            key = (int(ln), int(col))
            seen.add(key)
            res["sites"] += 1
            want = truth.get(key)
            if outcome in ("resolved", "dispatch"):
                line = int(place.rsplit(":", 2)[1]) if place.startswith("src/lib.rs:") else 0
                if line not in fn_lines or c.named.get(line, name) != name:
                    continue
                got = c.ids.get(c.impl_of.get(line, line))
                res["certain"] += 1
                res["made"] += line in c.named
                if got != want:
                    res["wrong"].append({"at": at, "name": name, "na": f"{outcome} {got}", "rustc": want})
            elif outcome == "external":
                res["certain"] += 1
                if want is not None:
                    res["wrong"].append({"at": at, "name": name, "na": "external", "rustc": want})
        res["missed"] = len(set(truth) - seen)
        if res["wrong"] and args.out:
            shutil.copy(f"{d}/r/src/lib.rs", f"{args.out}/{seed}.rs")
        return res
    finally:
        shutil.rmtree(d, ignore_errors=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--seeds", default="0:100", help="start:end")
    ap.add_argument("--jobs", type=int, default=2)
    ap.add_argument("--timeout", type=int, default=30)
    ap.add_argument("--out", default="")
    ap.add_argument("--tmp", default=None)
    ap.add_argument("--macros", action="store_true", help="run the binary with --macros")
    args = ap.parse_args()
    args.bin = os.path.abspath(args.bin)
    if args.out:
        os.makedirs(args.out, exist_ok=True)
    a, b = map(int, args.seeds.split(":"))
    # made: certain answers that name a function a macro declares.
    totals = {"cases": 0, "valid": 0, "sites": 0, "certain": 0, "made": 0, "wrong": 0, "na_errors": 0}
    why = {}
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        for r in pool.map(lambda s: case(args, s), range(a, b)):
            totals["cases"] += 1
            if not r["valid"]:
                why[r["why"]] = why.get(r["why"], 0) + 1
                continue
            totals["valid"] += 1
            if "error" in r:
                totals["na_errors"] += 1
                print("NA ERROR", r["seed"], r["error"], flush=True)
                continue
            totals["sites"] += r["sites"]
            totals["certain"] += r["certain"]
            totals["made"] += r["made"]
            totals["wrong"] += len(r["wrong"])
            for w in r["wrong"]:
                print("WRONG", r["seed"], json.dumps(w), flush=True)
    top = sorted(why.items(), key=lambda kv: -kv[1])[:8]
    print("invalid:", json.dumps(dict(top)), file=sys.stderr)
    print(json.dumps(totals))
    return 1 if totals["wrong"] or totals["na_errors"] else 0


if __name__ == "__main__":
    sys.exit(main())
