#!/usr/bin/env python3
"""Round 15 fuzzer: whole definitions and calls together.

Each case is a module with one random `macro_rules! m` (1 to 3 rules; random matchers with
nested repetitions, separators, groups, every fragment kind) and one call generated from one
of its matchers, so that it mostly matches, then sometimes mutated. A rule's transcriber
defines `One`, `Two` or `Three`, a struct for each bound `ident` and a `const _` for each other
binding, inside repetitions that mirror the matcher. So the items show the rule taken, the
bindings and the iteration counts.

rustc 1.98 decides per edition (2015, 2018, 2021, 2024): a module with a compile error in an
edition is invalid there (a recovered parse error is not valid); else the items come from
`-Zunpretty=expanded`. nanoanalyzer is WRONG if it expands a call to items that differ from
rustc's in an edition where the module compiles, and WRONGDEF if it expands a call of a macro
whose definition alone compiles in no edition.

usage: fuzz15.py <na>[,<na>...] <n> <seed> [--dump FILE]"""
import collections, json, os, random, re, subprocess, sys, tempfile

nas, n, seed = sys.argv[1].split(","), int(sys.argv[2]), int(sys.argv[3])
dump = sys.argv[sys.argv.index("--dump") + 1] if "--dump" in sys.argv else None
rnd = random.Random(seed)
# The adversarial pools of rounds 12 to 14.
TYPES2 = ["u8", "T<A, B>", "&dyn Tr<A, B>", "*const T<A, B>", "fn(A, B) -> C<D, E>",
          "<T as Tr<A, B>>::Out", "[u8; 4]", "(A, B)", "Vec<u8>", "&'a mut X<Y>", "Box<dyn Fn(A) -> B>",
          "!", "_", "Self", "fn() -> u8", "for<'a> fn(&'a u8) -> T<A, B>", "*mut T<A, B>", "&[u8]",
          "dyn Tr<A, B>", "unsafe extern \"C\" fn(A)", "<T as Tr>::Out", "a::B<C>::D",
          "impl Tr + Send", "dyn A + 'a", "Vec<Vec<u8>>", "Option<Box<dyn Fn(u8) -> u8 + Send>>",
          "HashMap<K, V>", "::std::vec::Vec<u8>", "Foo<'a, N, { N + 1 }>", "Iterator<Item = u8>",
          "&'static str", "[T]", "()", "(u8,)", "A::B", "crate::A", "self::A<B>", "dyn for<'a> Fn(&'a u8)",
          "Box<A + B>", "Foo<-1>", "Foo<\"s\">", "r#type", "r#match::A<r#fn>", "'a", "'static + Send", "?Sized", "struct", "1"]
ATOMS = ["|a| -> T<A, B> { a }", "move || -> R<A, B> { x }", "|a: X<A, B>| -> fn(A, B) -> C<D, E> { a }",
         "&mut <HashMap<K, V>>::new()", "&raw const <T as Tr<A, B>>::C", "&mut <T as Tr<A, B>>::C",
         "&&mut <V<A, B>>::f()", "x", "1", '"s"', "(a, b)", "[a, b]", "f(a, b)", "S { a: 1, b: 2 }",
         "Vec::<A, B>::new()", "<T as Tr<A, B>>::f()", "a.b::<C, D>()", "&x", "*x", "!x", "-x", "x?",
         "x.0", "a..b", "..b", "a..=b", "if a { b } else { c }", "match a { _ => b }", "{ a }",
         "unsafe { a }", "async { a }", "|a, b| a", "move |a| a", "[0; 4]", "m2!(a, b)", "x.y",
         "T::<A>::C", "<HashMap<K, V>>::new()", "<Vec<u8> as Tr<A, B>>::f()", "a.await", "x.0.1",
         "loop { a }", "if a < b { c } else if d { e }", "match a < b { _ => c }", "|x: u8| x",
         "|(a, b): (A, B)| a", "|&x| x", "|_| 1", "a::b::c", "::a::b", "self.a", "Self::A",
         "crate::f()", "b'a'", "'c'", "1.5", "true", "x.f()?", "f()()", "a[0][1]", "m3! { a }",
         "m4![a, b]", "a..", "..", "..=b", "-1", "!!x", "&&x", "**x", "&mut x", "return", "break",
         "const { 1 }", "_", "&raw mut x", "a.b.c", "S {}", "if let Some(x) = y { x } else { z }",
         "while a { b }", "for x in y { z }", "'a: loop { }", "#[attr] x", "static || x", "try { x }",
         "dyn", "async move { x }", "box x", "yield x", "<T>::f", "A::<B>::C::<D>", "a as u8 as u16",
         "r#type", "r#match::f()", "a::r#return", "r#async", "r#dyn::A", "'a", "'static", "self", "super::a", "r#x.r#y",
         "a + b * c", "a as T<A, B>", "x as u8 < y", "a == b && c", "a = b", "a += 1", "a << 2 >> 1"]
PATS = ["x", "(a, b)", "Foo::<A, B> { x, .. }", "_", "mut x", "Some(x)", "[a, b]", "<T as Tr<A, B>>::C",
        "ref x", "ref mut x", "&x", "&mut x", "&&x", "x @ Some(_)", "1", "-1", '"s"', "A::B", "A::B(c)",
        "A::B { c }", "1..=5", "1..", "..=5", "'a'..='z'", "A | B", "| A", "box x", "m!(x)", "Foo::<A>",
        "(x, ..)", "[a, .., b]", "true", "x @ 1..=2", "<A>::B", "const { 1 }", "!", "a::b::<C>::D",
        "r#type", "r#match(x)", "ref r#in", "mut r#fn", "struct", "'a", "'a'", "b'x'"]
NFC, NFD = "é", "é"
KINDS = ["ident"] * 4 + ["tt"] * 3 + ["expr"] * 3 + ["ty"] * 3 + ["lifetime", "literal", "block", "vis", "vis", "path", "path",
         "expr_2021", "stmt", "pat", "pat", "pat_param", "item", "meta"]
FOLLOW = {"expr": ["=>", ",", ";"], "expr_2021": ["=>", ",", ";"], "stmt": ["=>", ",", ";"],
          "pat": ["=>", ",", "=", "if", "in"], "pat_param": ["=>", ",", "=", "|", "if", "in"],
          "ty": [",", "=>", ":", "=", ">", ">>", ";", "|", "as", "where"], "path": [",", "=>", ":", "=", ">", ">>", ";", "|", "as", "where"],
          "vis": [",", "x", "struct", "&", "::", "r#priv", "'a", "_", "fn"]}
LITS = [",", ",", ";", ";", "=>", "=", "|", ":", ">", ">>", "as", "where", "if", "in", "x", "y", "struct", "fn", "+", "-", "*", "?",
        "'a", "1", '"s"', "#", "@", "!", "&", "&&", "::", "->", "..", "...", "..=", "<", "<<", "_", "self", "async", "r#if",
        "<-", ">=", "==", "||", "+=", "$crate", 'c"x"', "'r#a", "/// d\n", NFC, NFD, "priv", "true", "-1", "~", "."]
fresh = [0]
def ident():
    r = rnd.random()
    if r < 0.85:
        fresh[0] += 1
        return f"Q{fresh[0]}"
    return rnd.choice(["self", "r#a", "struct", "x", "_", "gen", "async", "r#Qr", "true", NFC + "t", "crate"])
SIMPLE = {
    "lifetime": ["'a", "'static", "'_"], "literal": ["1", "-1", '"s"', "true", "1.5", "'c'", "b\"x\"", "- 1"],
    "tt": ["x", "(a)", ",", "[a b]", "{}", "+", "'a", "1", "=>", "$", "::", ">>", ";", "/// d\n"], "block": ["{}", "{ a }", "{ a; b }"],
    "vis": ["pub", "", "", "pub(crate)", "pub(in a::b)", "pub(super)", "pub(self)"],
    "ty": ["u8", "Vec<u8>", "&a", "(A, B)", "[u8; 4]", "a::B<C>", "fn(A) -> B", "!", "_", "&'a mut T", "Vec<Vec<u8>>", "dyn Tr"],
    "path": ["a::b", "a", "::a::b", "a::<B>::c", "Vec<u8>", "self::a", "crate::a", "A<B, C>"],
    "expr": ["1", "a + b", "f(x)", "a.b", "&x", "-1", "x == y", "(a, b)", "[1, 2]", "a::b", "S { a: 1 }", "|a| a", "x as u8", "a = b", "a..b", "!x", "{ a }", "if a { b } else { c }", "_", "const { 1 }", "a < b"],
    "expr_2021": ["1", "x", "a + b", "_", "const { 1 }", "f(x)"],
    "stmt": ["let x = 1", "x", "a + b", "let y: u8 = 2", "struct S;", "f(x)"],
    "pat": ["x", "Some(_)", "1 | 2", "_", "(a, b)", "A::B", "&x", "1..=2", "ref a", "A { b, .. }", "| A"],
    "pat_param": ["x", "_", "Some(a)", "(a, b)", "1", "A::B"],
    "item": ["struct S;", "fn f() {}", "pub mod a {}", "const A: u8 = 1;", "use a::b;"],
    "meta": ["a", "a = 1", "a(b)", "a::b", "doc = \"x\""],
}
def sample(kind):
    if kind == "ident": return ident()
    if rnd.random() < 0.25:
        if kind in ("expr", "expr_2021"): return rnd.choice(ATOMS)
        if kind == "ty": return rnd.choice(TYPES2)
        if kind in ("pat", "pat_param"): return rnd.choice(PATS)
    return rnd.choice(SIMPLE[kind])

def gen(d, names, after=None):
    """A matcher as a list of nodes."""
    out = []
    for _ in range(rnd.randint(0 if d and rnd.random() < 0.02 else 1, 3 if d else 4)):
        r = rnd.random()
        prev = out[-1] if out else None
        restricted = prev[2] if prev and prev[0] == "frag" and prev[2] in FOLLOW else (after if not out else None)
        if restricted and rnd.random() < 0.96:
            if restricted in ("ty", "path") and rnd.random() < 0.2:
                out.append(rnd.choice([("group", "{", gen(d + 1, names) if d < 2 else []), ("group", "[", []), frag(names, "block")]))
            elif restricted == "vis" and rnd.random() < 0.5:
                out.append(frag(names, rnd.choice(["ident", "ty", "path"])))
            else:
                out.append(("lit", rnd.choice(FOLLOW[restricted])))
        elif r < 0.45:
            out.append(frag(names, None))
        elif r < 0.72:
            out.append(("lit", rnd.choice(LITS)))
        elif r < 0.8 and d < 3:
            out.append(("group", rnd.choice("([{"), gen(d + 1, names)))
        elif d < 3:
            sep = rnd.choice(["", "", "", ",", ",", ";", "=>", "|", "x", "+", "=", "::", "$", "'a", "1"])
            op = rnd.choice(["*", "*", "+", "?"])
            if op == "?" and rnd.random() < 0.9: sep = ""
            inner = gen(d + 1, names)
            if sep and rnd.random() < 0.15:   # an iteration that may be empty
                inner = [("rep", gen(d + 2, names) if d < 2 else [("frag", f"x{len(names)}z", "ident")], "", rnd.choice("*?"))] if rnd.random() < 0.8 else []
            if inner and inner[-1][0] == "frag" and inner[-1][2] in FOLLOW and rnd.random() < 0.96:
                inner.append(("lit", rnd.choice(FOLLOW[inner[-1][2]])))
            if inner and all(x[0] == "rep" and x[3] != "+" or x[0] == "frag" and x[2] == "vis" for x in inner) and not sep and rnd.random() < 0.9:
                inner.append(("lit", rnd.choice([",", ";", "x"])))
            out.append(("rep", inner, sep, op))
    return out
def frag(names, kind):
    kind = kind or (rnd.choice(KINDS) if rnd.random() < 0.98 else rnd.choice(["foo", "r#ident", "guard"]))
    r = rnd.random()
    nm = f"x{len(names)}"
    if r < 0.03 and names: nm = rnd.choice(names)
    elif r < 0.07: nm = rnd.choice(["r#" + nm, "r#" + nm, NFC, NFD, NFC + nm, "crate", "crate", "_", "self", "type"])
    names.append(nm)
    return ("frag", nm, kind)
def show(nodes):
    out = []
    for nd in nodes:
        if nd[0] == "lit": out.append(nd[1])
        elif nd[0] == "frag": out.append(f"${nd[1]}:{nd[2]}")
        elif nd[0] == "group": out.append(nd[1] + show(nd[2]) + {"(": ")", "[": "]", "{": "}"}[nd[1]])
        else: out.append(f"$({show(nd[1])}){nd[2]}{nd[3]}")
    return " ".join(out)
def uses(nodes):
    """The transcriber items that mirror a matcher."""
    out = []
    for nd in nodes:
        if nd[0] == "frag":
            nm = nd[1]
            r = rnd.random()
            if nm in ("_", "crate", "self"): pass   # `r#_` is a lexer error
            elif r < 0.02 or (nm.startswith("r#") and r < 0.5): nm = nm[2:] if nm.startswith("r#") else "r#" + nm
            elif r < 0.03 or (not nm.isascii() and r < 0.3): nm = nm.replace(NFC, NFD) if NFC in nm else nm.replace(NFD, NFC)
            out.append(f"pub struct ${nm};" if nd[2] == "ident" else f"const _: &str = stringify!(${nm});")
        elif nd[0] == "group": out.append(uses(nd[2]))
        elif nd[0] == "rep":
            inner = uses(nd[1])
            r = rnd.random()
            if r < 0.02: out.append(inner)                      # too shallow
            elif r < 0.04: out.append(f"$($({inner})*)*")       # too deep
            elif r < 0.05: out.append(f"$({inner})")            # no operator
            else: out.append(f"$({inner} const _: () = ();){rnd.choice(['*', '*', '+', ';*']) if rnd.random() < 0.3 else '*'}")
    return " ".join(out)
def call(nodes):
    """Tokens of a call that fits the matcher, as a list of strings."""
    out = []
    for nd in nodes:
        if nd[0] == "lit":
            l = nd[1]
            if l == 'c"x"' and rnd.random() < 0.5: l = 'c "x"'
            if l == "'r#a" and rnd.random() < 0.5: l = "'r # a"
            if l in (NFC, NFD) and rnd.random() < 0.3: l = NFD if l == NFC else NFC
            if l == "$crate" and rnd.random() < 0.5: l = "$ crate"
            if l.startswith("///") and rnd.random() < 0.7: l = ""
            out.append(l)
        elif nd[0] == "frag": out.append(sample(nd[2]) if nd[2] in SIMPLE or nd[2] == "ident" else "a")
        elif nd[0] == "group": out.append(nd[1] + " ".join(call(nd[2])) + {"(": ")", "[": "]", "{": "}"}[nd[1]])
        else:
            _, inner, sep, op = nd
            k = rnd.choice([0, 1, 1, 2, 3]) if op == "*" else rnd.choice([1, 1, 2, 3]) if op == "+" else rnd.choice([0, 1])
            if rnd.random() < 0.03: k += 1
            its = [" ".join(call(inner)) for _ in range(k)]
            if sep and rnd.random() < 0.08: its.append("")      # trailing separator
            if sep and rnd.random() < 0.08: its.insert(0, "")   # leading separator
            out.append((" " + sep + " ").join(its))
    return out
JUNK = [",", ";", "x", "+", "=>", "(a)", "1", "'a", "pub", "::", "|", "=", "{}", "$", "#", "&", "<", ">", "-", "_", "!", "?"]
def macro():
    rules = []; trees = []
    for i, nm in enumerate(["One", "Two", "Three"][: rnd.choice([1, 2, 2, 3])]):
        if i and rnd.random() < 0.35:
            t = [("rep", [("frag", "t", "tt")], "", "*")]
            rules.append(f"    ($($t:tt)*) => {{ pub struct {nm}; }}")
        else:
            t = gen(0, [])
            body = uses(t)
            if rnd.random() < 0.01: body += rnd.choice([" $$", " ${count(x)}", " $[a]", " $ +", " $(a),?", " $"])
            rules.append(f"    ({show(t)}) => {{ pub struct {nm}; {body} }}")
        trees.append(t)
    sep = ";\n" if rnd.random() < 0.99 else "\n"
    return "macro_rules! m {\n" + sep.join(rules) + (";" if rnd.random() < 0.7 else "") + "\n}\n", trees
cases = []
while len(cases) < n:
    d, trees = macro()
    for _ in range(rnd.randint(2, 6)):
        toks = [t for t in call(rnd.choice(trees)) if t != ""]
        r = rnd.random()
        if toks and r < 0.07: del toks[rnd.randrange(len(toks))]
        elif r < 0.14: toks.insert(rnd.randint(0, len(toks)), rnd.choice(JUNK))
        elif toks and r < 0.18: i = rnd.randrange(len(toks)); toks.insert(i, toks[i])
        elif len(toks) > 1 and r < 0.21: i = rnd.randrange(len(toks) - 1); toks[i], toks[i + 1] = toks[i + 1], toks[i]
        c = " ".join(toks)
        if rnd.random() < 0.1: c = c.replace(" ", "")
        if "///" in c: c = c.replace("/// d\n", "/// d\n ")
        dl = rnd.choice(["()", "()", "()", "[]", "{}"])
        cases.append((d, f"m!{dl[0]}{c}{dl[1]}" + ("" if dl == "{}" else ";")))
cases = cases[:n]
EDS = ["2015", "2018", "2021", "2024"]
w = tempfile.mkdtemp(dir=os.environ.get("TMPDIR"))
mods = [f"mod c{i} {{\n{d}{c}\n}}\n" for i, (d, c) in enumerate(cases)]
def rustc(args, text, name, env=None):
    p = os.path.join(w, name); open(p, "w").write(text)
    # rustc 1.98 itself can take 16 GB on a call (seed 1518, case 119), so every run has a deadline.
    return subprocess.run(["timeout", "-s", "KILL", "8", "rustc", *args, "--crate-type", "lib", p], capture_output=True, text=True, env=env)
def errors(ed, idx):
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
            return bad | errors(ed, cur[:h]) | errors(ed, cur[h:])
        bad |= new
def items(ed, idx):
    """The items rustc generates in each module of `idx`, which all compile."""
    r = rustc(["-Zunpretty=expanded", "--edition", ed], "".join(mods[i] for i in idx), f"x{ed}.rs", dict(os.environ, RUSTC_BOOTSTRAP="1"))
    if not r.stdout:
        if len(idx) == 1: return {idx[0]: None}
        h = len(idx) // 2
        return {**items(ed, idx[:h]), **items(ed, idx[h:])}
    got = {}; cur = None; indef = False
    for l in r.stdout.splitlines():
        m = re.match(r"mod c(\d+) \{", l)
        if m: cur = int(m.group(1)); got[cur] = []; indef = False; continue
        if cur is None: continue
        if l.startswith("    macro_rules! m"): indef = not l.rstrip().endswith("}"); continue
        if indef:
            if l == "    }": indef = False
            continue
        m = re.match(r"    (?:pub )?(struct|const) (\S+?)[;:]", l)
        if m: got[cur].append(m.group(2))
    return got
truth = {}
for ed in EDS:
    bad = errors(ed, list(range(n)))
    good = [i for i in range(n) if i not in bad]
    got = items(ed, good) if good else {}
    for i in range(n):
        truth[(i, ed)] = None if i in bad or got.get(i) is None else tuple(sorted(got[i]))
defok = {}
def def_compiles(i):
    d = cases[i][0]
    if d not in defok:
        defok[d] = any(rustc(["--edition", ed, "--emit=metadata", "-o", os.path.join(w, "d.rmeta"), "-Awarnings"],
                             f"mod c {{\n{d}}}\n", "def.rs").returncode == 0 for ed in EDS)
    return defok[d]
repo = os.path.join(w, "repo"); os.makedirs(repo + "/src")
gi = lambda *a: subprocess.run(["git", "-C", repo, "-c", "user.name=t", "-c", "user.email=t@t", *a], check=True, capture_output=True)
gi("init", "-q"); open(repo + "/src/lib.rs", "w").write(""); gi("add", "-A"); gi("commit", "-qm", "1")
open(repo + "/src/lib.rs", "w").write("".join(mods)); gi("commit", "-qam", "2")
if dump: open(dump, "w").write("".join(mods))
for na in nas:
    out = subprocess.run(["timeout", "300", na, "-C", repo, "--format", "json", "item-diff", "HEAD~1", "HEAD"], capture_output=True, text=True,
                         env=dict(os.environ, NANOANALYZER_STORE=os.path.join(w, "store-" + os.path.basename(na))))
    if out.returncode != 0: print(os.path.basename(na), "seed", seed, "FAILED", out.stderr[:300]); continue
    got = {}
    for f in json.loads(out.stdout)["files"]:
        for c in f["changes"]:
            if c.get("generated") and c["container"]:
                got.setdefault(int(c["container"][0][1:]), []).append(c["name"])
    res = collections.Counter(); bad = []
    for i, (d, c) in enumerate(cases):
        g = tuple(sorted(x[2:] if x.startswith("r#") else x for x in got.get(i, [])))
        ts = {e: truth[(i, e)] for e in EDS}
        valid = {e: t for e, t in ts.items() if t is not None}
        if not valid:
            if g and not def_compiles(i):
                res["WRONGDEF"] += 1; bad.append(f"WRONGDEF na={g}\n{d}{c}")
            else: res["rustc invalid"] += 1
            continue
        if not g: res["declined"] += 1; continue
        if all(t == g for t in valid.values()): res["agree"] += 1
        else:
            res["WRONG"] += 1
            bad.append(f"WRONG na={g} rustc={' '.join(e + ':' + ('-' if ts[e] is None else '+'.join(ts[e])) for e in EDS)}\n{d}{c}")
    print(os.path.basename(na), "seed", seed, dict(sorted(res.items())))
    for b in bad: print("  ", b.replace("\n", "\n     "))
import shutil; shutil.rmtree(w, ignore_errors=True)
