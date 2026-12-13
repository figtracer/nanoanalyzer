#!/usr/bin/env python3
"""Round 16 fuzzer: transcribers, and where the generated items land.

Each case is a module `c<i>` with `pub struct S`, two traits, one `macro_rules! m` and one
call of it. The matcher comes from a short list of shapes that the earlier rounds cover, and
the call always fits it. The transcriber is random:
- tokens that touch across places (`$a$b`, `/$a`, `r$a`, `$a#`, a separator after a binding,
  the end of an iteration before the next one), mostly inside `stringify!`, with marker items
  between them, so that a comment or a string that the text opens hides or adds items;
- repetitions used at the right depth, too shallow, too deep, two lists in lockstep, a
  binding of depth 0 inside a repetition, separators in transcribers;
- `$crate` in paths and in `pub(in ..)`, a nested `macro_rules!`, doc comments, attributes;
- items of every kind, named by a binding or by the transcriber, with `mod` containers.
The call sits at module level, in an inner module, in an `impl`, in a trait, in an extern
block or in a function body, sometimes under attributes. Decoy definitions of `m` sit where
they are not in scope, or where they shadow the first definition.

Oracle: rustc 1.98 per edition (2015, 2018, 2021, 2024). A module with a compile error is
invalid in that edition. Else `-Zunpretty=expanded` gives the module with every call
expanded, and nanoanalyzer lists the written items of that text. Those must be the written
and generated items that it lists for the original module: kind and qualified name
(WRONG if they differ and the call expanded; NAME if only the white space in a name differs)
and signature (SIG if only that differs).

With --diff, each module also has a second version with one small edit (an argument, the
definition, the position of the call). `item-diff` between the versions must report the
same changes as `item-diff` between their expanded texts of edition 2021 (DIFF if not),
apart from the items that hold the call. An edit of the layout of a call must report none.

usage: fuzz16.py <na>[,<na>...] <n> <seed> [--diff] [--dump FILE]"""
import collections, json, os, random, re, shutil, subprocess, sys, tempfile

nas, n, seed = sys.argv[1].split(","), int(sys.argv[2]), int(sys.argv[3])
dump = sys.argv[sys.argv.index("--dump") + 1] if "--dump" in sys.argv else None
DIFF = "--diff" in sys.argv
rnd = random.Random(seed)
EVIL = '"\\"); pub struct Evil; const _: &str = stringify!(\\""'
POOL = {
    "tt": ["/", "*", "/", "*", "*", "*", "r", "b", "br", "c", "x", "1", '"s"', EVIL, "#", "+", "=", "&", "<", ">", "-", ".",
           ":", "'a", "(a)", "[1]", "{}", "!", "?", "@", "~", "|", "℘", "é", "1.", "0", "e5", "_", "self",
           "'c'", "b'x'", "1u8", "r#x", "..", "::", "->", "=>", "==", "&&", "/// d\n ", "/** d */", "$", "a·"],
    "literal": ["1", '"s"', EVIL, "'c'", "1.5", "-1", "true", 'b"x"', 'r"x"', "1.", '"\\\\"', "0x1f", "1e3"],
    "lifetime": ["'a", "'static", "'_"],
    "ty": ["u8", "Vec<u8>", "&'static u8", "[u8; 2]", "(u8, i8)", "fn() -> u8", "Vec<Vec<u8>>", "*const u8",
           "Option<&'static str>", "&&'static u8", "[(); 0]", "<u8 as Tr>::A"],
    "expr": ["1", "1 + 2", "{ 1 }", "2 * 3", "!0", "1 << 2", "7 / 2", "b'x'", "(1, 2).0", "[1, 2][0]", "*&1", "-1i8 as u8", "&1 == &1 as u8 as bool as u8"],
    "path": ["a::b", "A", "::a::B", "A<u8>", "crate::A", "self::a"],
    "block": ["{ 1 }", "{ 2 + 3 }", "{ let a = 1; a }"],
    "vis": ["pub", "", "pub(crate)", "pub(self)", "pub(in super)"],
}
# The last expr above is not valid Rust for a `u8`; it makes an invalid case now and then.
POOL["expr"][-1] = "1 / 1"
fresh = [0]
def name(lower=False):
    fresh[0] += 1
    return ("q" if lower else "Q") + str(fresh[0])
def sample(kind):
    if kind == "ident":
        return name() if rnd.random() < 0.9 else rnd.choice(["r", "b", "℘x", "r#type", "a·"])
    return rnd.choice(POOL[kind])
KINDS = ["tt"] * 6 + ["ident"] * 3 + ["literal"] * 2 + ["ty"] * 2 + ["expr"] * 2 + ["lifetime", "path", "block"]

def shape():
    """A matcher, its bindings {name: (depth, kind)} and a function that makes a call that fits it."""
    k = lambda: rnd.choice(KINDS)
    r = rnd.randrange(10)
    lst = lambda kind, lo=0: [sample(kind) for _ in range(rnd.choice([lo, 1, 1, 2, 2, 3]))]
    a, b = k(), k()
    if r == 0:
        return f"$p:{a}, $q:{b}", {"p": (0, a), "q": (0, b)}, lambda: f"{sample(a)}, {sample(b)}"
    if r == 1:
        return f"$($p:{a}),*", {"p": (1, a)}, lambda: ", ".join(lst(a))
    if r == 2:
        def args():
            xs = lst(a); ys = [sample(b) for _ in xs] if rnd.random() < 0.8 else lst(b)
            return ", ".join(xs) + " ; " + ", ".join(ys)
        return f"$($p:{a}),* ; $($q:{b}),*", {"p": (1, a), "q": (1, b)}, args
    if r == 3:
        return f"$n:ident : $($p:{a}),*", {"n": (0, "ident"), "p": (1, a)}, lambda: f"{sample('ident')} : " + ", ".join(lst(a))
    if r == 4:
        return (f"$($n:ident [$($p:{a}),*])*", {"n": (1, "ident"), "p": (2, a)},
                lambda: " ".join(f"{sample('ident')} [{', '.join(lst(a))}]" for _ in range(rnd.choice([0, 1, 2, 2, 3]))))
    if r == 5:
        a = rnd.choice(["tt", "ident", "literal", "lifetime"])
        return f"$($($p:{a})*);*", {"p": (2, a)}, lambda: " ; ".join(" ".join(lst(a)) for _ in range(rnd.choice([1, 2, 3])))
    if r == 6:
        return f"$n:ident $(= $p:{a})?", {"n": (0, "ident"), "p": (1, a)}, lambda: sample("ident") + (f" = {sample(a)}" if rnd.random() < 0.6 else "")
    if r == 7:
        return "$v:vis $n:ident", {"v": (0, "vis"), "n": (0, "ident")}, lambda: f"{sample('vis')} {sample('ident')}"
    if r == 8:
        return ("$($v:vis $n:ident),*", {"v": (1, "vis"), "n": (1, "ident")},
                lambda: ", ".join(f"{sample('vis')} {sample('ident')}" for _ in range(rnd.choice([0, 1, 2, 3]))))
    return "$($p:tt)*", {"p": (1, "tt")}, lambda: " ".join(x for x in lst("tt", 1) if x != "$")

GLUE = ["/", "*", "r", "b", "#", ".", "1", "x", '"s"', "=", "&", "-", "<", ">", ":", "'a", "!", "br", "$crate", "::", "℘"]
def soup(vs):
    """Tokens for `stringify!`: bindings and transcriber tokens, mostly touching."""
    parts = []
    for _ in range(rnd.randint(1, 4)):
        parts.append("$" + rnd.choice(vs) if vs and rnd.random() < 0.6 else rnd.choice(GLUE))
    out = parts[0]
    for prev, p in zip(parts, parts[1:]):
        # Two transcriber tokens that touch are one text for rustc too, and a word right after
        # a binding would be part of its name.
        touch = p.startswith("$") or prev.startswith("$") and not (p[0].isalnum() or p[0] in "_\u2118")
        out += ("" if touch and rnd.random() < 0.75 else " ") + p
    return out

def templates(vs, binds, mode, depth, case):
    """Items for a transcriber at `depth`, from the bindings `vs` usable there."""
    out = []
    idents = [v for v in vs if binds[v][1] == "ident"]
    others = [v for v in vs if binds[v][1] != "ident"]
    viss = [v for v in vs if binds[v][1] == "vis"]
    pub = "" if mode == "trait" else "pub "
    for v in idents:
        vis = f"${viss[0]} " if viss and mode != "trait" and rnd.random() < 0.8 else pub
        if mode == "mod":
            ty = rnd.choice([f"struct ${v};", f"enum ${v} {{ A }}", f"union ${v} {{ a: u8 }}", f"trait ${v} {{}}",
                             f"type ${v} = u8;", f"mod ${v} {{ pub struct In; }}", f"struct ${v}(pub u8);", f"struct${v};",
                             f"mod ${v} {{ pub mod deep {{ pub fn f() {{}} }} }}"])
            val = rnd.choice([f"fn ${v}() {{}}", f"const ${v}: u8 = 1;", f"static ${v}: u8 = 1;", f"fn ${v}<T: Tr>(_: T) -> u8 {{ 1 }}", ""])
            out.append(vis + ty)
            if val and rnd.random() < 0.4: out.append(vis + val)
            if rnd.random() < 0.15: out.append(f"impl S {{ pub fn ${v}(&self) {{}} }}")
            if rnd.random() < 0.1: out.append(f"impl Tr2<${v}> for S {{}}" if ty.startswith(("struct", "enum", "union")) else "")
        elif mode == "impl":
            out.append(vis + rnd.choice([f"fn ${v}(&self) {{}}", f"const ${v}: u8 = 1;", f"fn ${v}() -> u8 {{ 1 }}", f"fn${v}(self) {{}}"]))
        elif mode == "trait":
            out.append(rnd.choice([f"fn ${v}(&self) {{}}", f"fn ${v}(&self);", f"const ${v}: u8;", f"type ${v};", f"const ${v}: u8 = 2;"]))
        else:
            out.append(rnd.choice([f"pub fn ${v}();", f"pub static ${v}: u8;"]))
    for v in others:
        kind = binds[v][1]
        r = rnd.random()
        if mode == "mod" and depth == 0 and kind in ("tt", "literal") and r < 0.3:
            # A comment that opens in one `stringify!` and closes in the next one hides the
            # marker between them, and a raw string ends at another quote than a string.
            out.append(f"const _: &str = stringify!(/${v}); pub struct {name()}; const _: &str = stringify!(${v}/);" if r < 0.2
                       else f"const _: &str = stringify!(r${v});")
            continue
        if mode != "mod" or r < 0.5 or kind in ("tt", "literal", "lifetime", "path", "vis"):
            s = f"stringify!({soup(vs)})"
            if mode == "mod": out.append(f"const _: &str = {s};")
            elif mode == "impl" and depth == 0: out.append(f"pub fn {name(True)}() -> &'static str {{ {s} }}")
            elif mode == "trait" and depth == 0: out.append(f"fn {name(True)}() -> &'static str {{ {s} }}")
        elif kind == "ty":
            out.append(rnd.choice([f"const _: Option<${v}> = None;", f"const _: Option<Vec<${v}>> = None;", f"const _: Option<&${v}> = None;"]))
            if depth == 0:
                out.append(rnd.choice([f"pub type {name()} = ${v};", f"pub fn {name(True)}(_: ${v}) -> Option<${v}> {{ None }}",
                                       f"pub struct {name()}(pub ${v}, pub Vec<${v}>);", f"impl Tr2<${v}> for S {{}}",
                                       f"impl Tr2<Vec<${v}>> for S {{ }}", f"pub static {name().upper()}: Option<${v}> = None;", ""]))
        elif kind == "expr":
            out.append(rnd.choice([f"const _: u8 = ${v};", f"const _: u8 = 1 +${v};", f"const _: u8 = 6 /${v};", f"const _: u8 = ${v}/ 1;",
                                   f"const _: u8 = ${v}*${v};", f"const _: [u8; ${v}] = [0; ${v}];"]))
        elif kind == "block":
            out.append(f"const _: u8 = ${v};" if depth else f"pub fn {name(True)}() -> u8 ${v}")
    if mode == "mod" and depth == 0:
        for _ in range(rnd.randint(0, 2)):
            r = rnd.randrange(8)
            c = f"c{case}"
            out.append([f"pub type {name()} = $crate::{c}::S;", f"pub(in $crate::{c}) struct {name()};", f"pub fn {name(True)}() -> $crate::{c}::S {{ S }}",
                        f"macro_rules! {name(True)} {{ ($x:ident) => {{ struct $x; }}; }}", f"/// doc\n pub struct {name()};",
                        f"#[cfg(all())] #[doc = \"x\"] pub struct {name()};", f"pub mod {name(True)} {{ pub struct In; pub mod deep {{ pub struct In; }} }}",
                        f"pub const {name().upper()}: &str = stringify!($crate $crate::x);"][r])
    return [o for o in out if o]

def transcriber(binds, mode, case):
    by = lambda d: [v for v in binds if binds[v][0] == d]
    out = templates(by(0), binds, mode, 0, case)
    marker = lambda: (f"pub struct {name()};" if mode == "mod" else f"fn {name(True)}() {{}}" if mode == "trait" else f"pub fn {name(True)}() {{}}" if mode == "impl" else f"pub fn {name(True)}();")
    def rep(d, vs_outer):
        vs = by(d)
        if not vs: return ""
        inner = templates(vs + ([v for v in vs_outer if binds[v][1] != 'ident'] if rnd.random() < 0.3 else []), binds, mode, d, case)
        deeper = rep(d + 1, vs) if by(d + 1) else ""
        if deeper and mode == "mod" and any(binds[v][1] == "ident" for v in vs) and rnd.random() < 0.5:
            v = [v for v in vs if binds[v][1] == "ident"][0]
            inner = [f"pub mod ${v} {{ {deeper} }}"] + [i for i in inner if not re.search(r"(struct|enum|union|trait|type|mod) ?\$" + v + r"\b", i)]
        elif deeper:
            inner.append(deeper)
        body = " ".join(inner)
        if not body: body = f"const _: &str = stringify!(${vs[0]});" if mode == "mod" else ""
        if not body: return ""
        r = rnd.random()
        if r < 0.02: return body                          # too shallow
        if r < 0.04: return f"$($({body})*)*"              # too deep
        return f"$({body})*" if rnd.random() < 0.9 else f"$({body})+"
    r1 = rep(1, by(0))
    if r1: out.append(r1)
    elif by(2):
        r2 = rep(2, [])
        out.append(f"$({r2})*" if rnd.random() < 0.95 else r2)
    # Separators and iteration ends, in a `stringify!`.
    if mode == "mod":
        for v in by(1):
            if rnd.random() < 0.5:
                sep = rnd.choice(["/", ",", ";", "=", ".", "x", "r", "#", "'a", "1", "::", "$", "℘", ""])
                inner = rnd.choice([f"${v}", f"${v}", f"* ${v} /", f"${v} /", f"r${v}", f"${v}#", f"/${v}"])
                after = rnd.choice(["", "", "* 1", "/", " x"])
                # `/*` would be a comment in the definition itself.
                out.append(f"const _: &str = stringify!($({inner}){sep}{' ' if sep == '/' else ''}*{after});")
        for v in by(2):
            if rnd.random() < 0.5:
                s1, s2 = rnd.choice(["", "/", ",", ";"]), rnd.choice(["", "/", ",", "x"])
                out.append(f"const _: &str = stringify!($($(${v}){s1}{' ' if s1 == '/' else ''}*){s2}{' ' if s2 == '/' else ''}*);")
    rnd.shuffle(out)
    body = []
    for o in out:
        body.append(o)
        if rnd.random() < 0.6: body.append(marker())
    if not body or rnd.random() < 0.5: body.append(marker())
    return " ".join(body)

DECOY = "macro_rules! m { ($($t:tt)*) => { pub struct Decoy; }; }"
def case(i):
    """The parts of module `c<i>`: a list of lines, with the index of the definition and of the call."""
    mode = rnd.choice(["mod"] * 12 + ["inner"] * 2 + ["impl"] * 3 + ["trait"] * 2 + ["extern", "body"])
    matcher, binds, args = shape()
    tmode = "mod" if mode in ("inner", "body") else mode
    d = f"macro_rules! m {{ ({matcher}) => {{ {transcriber(binds, tmode, i)} }}; }}"
    def call():
        dl = rnd.choice(["()", "()", "()", "[]", "{}"])
        a = args()
        if rnd.random() < 0.15: a = a.replace(", ", " , ")
        c = f"m!{dl[0]}{a}{dl[1]}" + ("" if dl == "{}" else ";")
        r = rnd.random()
        if r < 0.06: c = "#[cfg(all())] " + c
        elif r < 0.1: c = "#[allow(unused)] " + c
        elif r < 0.14: c = "/// on the call\n" + c
        return c
    c = call()
    pre = ["pub struct S;", "pub trait Tr { type A; }", "impl Tr for u8 { type A = u8; }", "pub trait Tr2<T> {}"]
    wrap = {"mod": "{}", "inner": "pub mod inner {{ use super::*; {} }}", "impl": "impl S {{ {} }}", "trait": "pub trait Host {{ {} }}",
            "extern": "extern \"C\" {{ {} }}", "body": "pub fn body() {{ {} }}"}[mode]
    lines = pre + [d, wrap.format(c)]
    # A second call, in a module of its own: the transcriber's own names would be defined twice.
    if mode == "mod" and rnd.random() < 0.2: lines.append(f"pub mod second {{ use super::*; {call()} }}")
    r = rnd.random()
    if r < 0.04: lines.insert(4, DECOY)                                              # shadowed by the definition
    elif r < 0.08: lines.insert(5, f"pub fn decoy() {{ {DECOY} }}")                  # in a body: not in scope
    elif r < 0.12: lines.insert(5, f"pub mod decoy {{ {DECOY} }}")                   # in a module: not in scope
    elif r < 0.16: lines.insert(5, f"#[macro_use] pub mod decoy {{ {DECOY} }}")      # shadows the definition
    elif r < 0.19: lines.append(DECOY)                                               # after the call
    elif r < 0.22: lines.insert(5, f"pub const DECOY: u8 = {{ {DECOY} 1 }};")        # in a body
    elif r < 0.24: lines[4] = f"#[macro_use] pub mod defs {{ {d} }}"                 # stays in scope
    return lines

def mutate(lines):
    """One small edit of a module: its new lines, and whether only the layout of a call changed."""
    new = list(lines)
    ci = rnd.choice([i for i, l in enumerate(new) if "m!" in l and not l.startswith(("macro_rules", "#[macro_use] pub mod defs")) and "Decoy" not in l])
    di = next(i for i, l in enumerate(new) if "macro_rules! m" in l and "Decoy" not in l)
    r = rnd.random()
    l = new[ci]
    qs = re.findall(r"\bQ\d+\b", l)
    if r < 0.2 and qs:                                   # rename an argument
        q = rnd.choice(qs); new[ci] = re.sub(rf"\b{q}\b", q + "n", l)
    elif r < 0.35 and len(qs) > 1:                       # swap two arguments
        a, b = rnd.sample(qs, 2); new[ci] = re.sub(rf"\b({a}|{b})\b", lambda m: b if m.group(1) == a else a, l)
    elif r < 0.5:                                        # another literal in the call
        new[ci] = re.sub(r"\b1\b", "9", l, count=1) if re.search(r"\b1\b", l) else l.replace("u8", "i8", 1)
    elif r < 0.7:                                        # the definition: a marker or a value
        d = new[di]
        ms = re.findall(r"\b[Qq]\d+\b", d)
        if ms and rnd.random() < 0.5:
            q = rnd.choice(ms); new[di] = re.sub(rf"\b{q}\b", q + "n", d)
        else:
            new[di] = d.replace("{}", "{ let _ = 0; }", 1) if "{}" in d else d.replace("= 1;", "= 3;", 1)
    elif r < 0.8 and "inner" not in l and l.startswith(("m!", "#[", "///")):   # the call moves into a module
        new[ci] = "pub mod moved { use super::*; " + l + " }"
    elif r < 0.9:                                        # a written item moves around the call
        new.insert(ci, f"pub struct Added{rnd.randrange(3)};")
    else:                                                # layout only
        # Space before each comma, or none around a `:`, `;` or `=` between two words.
        new[ci] = l.replace(", ", " ,\n  ") if rnd.random() < 0.5 or '"' in l else re.sub(r"(\w) ([:;=]) (?=\w)", r"\1\2", l)
        return new, True
    return new, False

EDS = ["2015", "2018", "2021", "2024"]
w = tempfile.mkdtemp(dir=os.environ.get("TMPDIR"))
olds = [case(i) for i in range(n)]
news, layout = zip(*[mutate(c) for c in olds]) if DIFF else (None, None)
text = lambda cs: [f"mod c{i} {{\n" + "\n".join(c) + "\n}\n" for i, c in enumerate(cs)]
def rustc(args, src, name, env=None):
    p = os.path.join(w, name); open(p, "w").write(src)
    # rustc 1.98 itself can take 16 GB on a call (round 15), so every run has a deadline.
    return subprocess.run(["timeout", "-s", "KILL", "8", "rustc", *args, "--crate-type", "lib", p], capture_output=True, text=True, env=env)
def errors(mods, ed, idx):
    """The modules of `idx` that do not compile in `ed`, found by error lines; repeats until the rest compiles."""
    bad = set()
    while True:
        cur = [i for i in idx if i not in bad]
        if not cur: return bad
        starts = []; line = 1
        for i in cur: starts.append(line); line += mods[i].count("\n")
        r = rustc(["--edition", ed, "--emit=metadata", "-o", os.path.join(w, "o.rmeta"), "--error-format=short", "-Awarnings"],
                  "".join(mods[i] for i in cur), f"all{ed}.rs")
        if r.returncode == 0: return bad
        new = set()
        for l in r.stderr.splitlines():
            m = re.match(r".*all\d+\.rs:(\d+):\d+: error", l)
            if m:
                ln = int(m.group(1)); new.add(cur[max(k for k, s in enumerate(starts) if s <= ln)])
        if not new:
            if len(cur) == 1: return bad | set(cur)
            h = len(cur) // 2
            return bad | errors(mods, ed, cur[:h]) | errors(mods, ed, cur[h:])
        bad |= new
def expanded(mods, ed, idx):
    """The expanded text of each module of `idx`, which all compile: {index: text or None}."""
    r = rustc(["-Zunpretty=expanded", "--edition", ed], "".join(mods[i] for i in idx), f"x{ed}.rs", dict(os.environ, RUSTC_BOOTSTRAP="1"))
    if not r.stdout or r.returncode != 0:
        if len(idx) == 1: return {idx[0]: None}
        h = len(idx) // 2
        return {**expanded(mods, ed, idx[:h]), **expanded(mods, ed, idx[h:])}
    got = {}; cur = None
    for l in r.stdout.splitlines(keepends=True):
        m = re.match(r"mod c(\d+) \{", l)
        if m: cur = int(m.group(1)); got[cur] = ""
        if cur is not None: got[cur] += l
    return got
def truth(mods):
    """{(index, edition): expanded text, or None where the module is invalid}."""
    t = {}
    for ed in EDS:
        bad = errors(mods, ed, list(range(n)))
        good = [i for i in range(n) if i not in bad]
        got = expanded(mods, ed, good) if good else {}
        for i in range(n): t[(i, ed)] = None if i in bad else got.get(i)
    return t
def repo(name, versions):
    """A repository with one commit per version. A version is the text of each module, one file each,
    so that a module whose text does not lex cannot hide the next one."""
    r = os.path.join(w, name); os.makedirs(r + "/src")
    gi = lambda *a: subprocess.run(["git", "-C", r, "-c", "user.name=t", "-c", "user.email=t@t", *a], check=True, capture_output=True)
    gi("init", "-q")
    for k, v in enumerate(versions):
        for i, m in enumerate(v): open(f"{r}/src/c{i}.rs", "w").write(m)
        gi("add", "-A"); gi("commit", "-qm", str(k), "--allow-empty")
    return r
def diff(na, r, tag):
    """The changes of HEAD~1..HEAD by module index: [(op, kind, qualified name, signature, changed, generated)]."""
    out = subprocess.run(["timeout", "300", na, "-C", r, "--format", "json", "item-diff", "HEAD~1", "HEAD"], capture_output=True, text=True,
                         env=dict(os.environ, NANOANALYZER_STORE=os.path.join(w, f"store-{tag}-{os.path.basename(na)}")))
    if out.returncode != 0: return None, out.stderr[:300]
    got = collections.defaultdict(list)
    for f in json.loads(out.stdout)["files"]:
        for c in f["changes"]:
            if c["kind"] in ("toplevel", "use") or not c.get("container"): continue
            # The call in `second` is a case of its own, at index n + i.
            i = int(c["container"][0][1:]) + (n if c["container"][1:2] == ["second"] else 0)
            got[i].append((c["op"], c["kind"], c["qualified_name"], c.get("signature", ""), tuple(c.get("changed", ())), bool(c.get("generated"))))
    return got, None

old_mods = text(olds)
old_truth = truth(old_mods)
if dump: open(dump, "w").write("".join(old_mods))
empty = [""] * n
exp_mods = lambda t, ed, idx: [t[(i, ed)] if i in idx and t[(i, ed)] else f"mod c{i} {{\n}}\n" for i in range(n)]
r_old = repo("old", [empty, old_mods])
r_exp = {ed: repo("exp" + ed, [empty, exp_mods(old_truth, ed, range(n))]) for ed in EDS}
if DIFF:
    new_mods = text(news)
    new_truth = truth(new_mods)
    r_pair = repo("pair", [old_mods, new_mods])
    both = [i for i in range(n) if old_truth[(i, "2021")] and new_truth[(i, "2021")]]
    r_pexp = repo("pexp", [exp_mods(old_truth, "2021", both), exp_mods(new_truth, "2021", both)])
key = lambda cs: sorted((k, q) for _, k, q, _, _, _ in cs)
sig = lambda cs: sorted((k, q, s) for _, k, q, s, _, _ in cs)
for na in nas:
    base = os.path.basename(na)
    got, err = diff(na, r_old, "old")
    if got is None: print(base, "seed", seed, "FAILED", err); continue
    exp = {}
    for ed in EDS:
        exp[ed], err = diff(na, r_exp[ed], "exp" + ed)
        if exp[ed] is None: break
    if err: print(base, "seed", seed, "FAILED", err); continue
    res = collections.Counter(); bad = []
    for i in [i for i in range(2 * n) if i < n or "pub mod second" in old_mods[i - n]]:
        valid = [ed for ed in EDS if old_truth[(i % n, ed)]]
        if not valid: res["rustc invalid"] += 1; continue
        mine = got.get(i, [])
        if not any(c[5] for c in mine):
            # Not expanded. The written items alone must not be all of rustc's items, unless the call defines none.
            declined = any(key(exp[ed].get(i, [])) != key(mine) for ed in valid)
            # A call in an extern block is not expanded, by design.
            res[("declined (extern block)" if 'extern "C" {' in old_mods[i % n] else "declined") if declined else "agree (no items)"] += 1
            if declined and "--declined" in sys.argv: bad.append(f"declined c{i}\n{old_mods[i % n]}")
            continue
        wrong = [ed for ed in valid if key(exp[ed].get(i, [])) != key(mine)]
        sigs = [ed for ed in valid if sig(exp[ed].get(i, [])) != sig(mine)]
        if wrong:
            # NAME: the same items, with other white space in a name (an impl is named by its text).
            flat = lambda cs: sorted((k, re.sub(r"\s", "", q)) for k, q in key(cs))
            res["WRONG" if any(flat(exp[ed].get(i, [])) != flat(mine) for ed in wrong) else "NAME"] += 1
            ed = wrong[0]; a, b = collections.Counter(key(mine)), collections.Counter(key(exp[ed].get(i, [])))
            bad.append(f"WRONG c{i} editions {wrong} of {valid}: na only {sorted((a - b).elements())} rustc only {sorted((b - a).elements())}\n{old_mods[i % n]}")
        elif sigs:
            res["SIG"] += 1
            ed = sigs[0]; a, b = collections.Counter(sig(mine)), collections.Counter(sig(exp[ed].get(i, [])))
            bad.append(f"SIG c{i} editions {sigs} of {valid}: na only {sorted((a - b).elements())} rustc only {sorted((b - a).elements())}\n{old_mods[i % n]}")
        else: res["agree"] += 1
    if DIFF:
        a, err = diff(na, r_pair, "pair"); b, err2 = diff(na, r_pexp, "pexp")
        if a is None or b is None: print(base, "seed", seed, "FAILED", err or err2); continue
        expanded_old = {i for i in range(n) if any(c[5] for c in got.get(i, []))}
        # The items that hold the call change with its tokens, the expanded ones with its items.
        norm = lambda cs: sorted((op, k, q, ch) for op, k, q, _, ch, _ in cs if not (op == "~" and k in ("mod", "impl", "trait") and ch == ("body",)))
        for i in both:
            # Both calls of the module must expand in both versions: a call that does not expand has no items to compare.
            if not all(j in expanded_old for j in ([i, i + n] if "pub mod second" in old_mods[i] else [i])): res["diff: not expanded"] += 1; continue
            x, y = norm(a.get(i, []) + a.get(i + n, [])), norm(b.get(i, []) + b.get(i + n, []))
            # A layout edit changes nothing. rustc's text may differ: `stringify!` shows the spaces of a call.
            if layout[i]: y = []
            if x == y: res["diff: same"] += 1
            else:
                res["DIFF"] += 1
                cx, cy = collections.Counter(x), collections.Counter(y)
                bad.append(f"DIFF c{i}: calls only {sorted((cx - cy).elements())} expanded only {sorted((cy - cx).elements())}\n--- old\n{old_mods[i]}--- new\n{new_mods[i]}")
    print(base, "seed", seed, dict(sorted(res.items())))
    for b in bad: print("  ", b.replace("\n", "\n     "))
shutil.rmtree(w, ignore_errors=True)
