//! Expands calls of `macro_rules!` macros defined in the same file, just enough to list the
//! items a call defines.
//!
//! The matcher supports literal tokens, delimited groups, repetitions, and the fragments
//! `ident`, `lifetime`, `literal`, `tt`, `block`, `vis`, `ty`, `path`, `expr`, `pat`,
//! `pat_param` and `stmt`. The fragments that span several tokens end at the first token that
//! the follow-set rules of `macro_rules!` allow after them, outside groups, generic lists and
//! the parameters of a closure that starts an `expr`. Another fragment, a rule that does not
//! parse, a `|` in an `expr` that may start a closure, or a step budget that runs out stop the
//! expansion: the call then defines no known items. The expansion never falls back to a later
//! rule when it cannot tell where a fragment ends, since rustc may have taken the first one.

use std::{cell::Cell, collections::BTreeMap, rc::Rc};

use ra_ap_syntax::{NodeOrToken, SyntaxElement, SyntaxKind, SyntaxNode};

/// A token, or a delimited group of them. `space` says whether whitespace or a comment
/// follows it in the source, so that an expansion keeps the layout of the code it comes from.
#[derive(Clone, Debug)]
enum Tt {
    Leaf {
        text: String,
        kind: SyntaxKind,
        space: bool,
    },
    Group {
        open: char,
        inner: Vec<Tt>,
        space: bool,
    },
}

impl Tt {
    fn text(&self) -> Option<&str> {
        match self {
            Tt::Leaf { text, .. } => Some(text),
            Tt::Group { .. } => None,
        }
    }

    fn is(&self, s: &str) -> bool {
        self.text() == Some(s)
    }

    fn group(&self, delim: char) -> Option<&[Tt]> {
        match self {
            Tt::Group { open, inner, .. } if *open == delim => Some(inner),
            _ => None,
        }
    }

    fn space(&self) -> bool {
        match self {
            Tt::Leaf { space, .. } | Tt::Group { space, .. } => *space,
        }
    }

    fn set_space(&mut self) {
        match self {
            Tt::Leaf { space, .. } | Tt::Group { space, .. } => *space = true,
        }
    }

    fn write(&self, out: &mut String) {
        match self {
            Tt::Leaf { text, space, .. } => {
                emit(out, text);
                if text.starts_with("//") {
                    // A line doc comment ends at the end of its line.
                    out.push('\n');
                } else if *space {
                    out.push(' ');
                }
            }
            Tt::Group { open, inner, space } => {
                out.push(*open);
                for t in inner {
                    t.write(out);
                }
                out.push(close_of(*open));
                if *space {
                    out.push(' ');
                }
            }
        }
    }
}

/// Appends a token, with a space if it would otherwise join the previous one into one word.
fn emit(out: &mut String, text: &str) {
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '\'';
    if out.ends_with(word) && text.starts_with(word) {
        out.push(' ');
    }
    out.push_str(text);
}

fn close_of(open: char) -> char {
    match open {
        '(' => ')',
        '[' => ']',
        _ => '}',
    }
}

/// Punctuation that the lexer splits into single characters inside a token tree, glued back
/// when the characters touch.
const JOINED: &[&str] = &[
    "::", "=>", "->", "..", "...", "..=", "==", "!=", "<=", ">=", "&&", "||", "<<", ">>", "+=",
    "-=", "*=", "/=", "%=", "^=", "&=", "|=", "<<=", ">>=",
];

/// The tokens inside a `TOKEN_TREE` node, without its delimiters. Doc comments are kept, other
/// comments and whitespace are not.
fn token_trees(node: &SyntaxNode) -> Vec<Tt> {
    let mut out: Vec<Tt> = Vec::new();
    // Whitespace or a comment came after the last token.
    let mut gap = false;
    let children: Vec<_> = node.children_with_tokens().collect();
    let open = |el: &SyntaxElement| {
        matches!(
            el.kind(),
            SyntaxKind::L_PAREN | SyntaxKind::L_BRACK | SyntaxKind::L_CURLY
        )
    };
    let inner = match children.as_slice() {
        [first, rest @ .., last]
            if open(first)
                && matches!(
                    last.kind(),
                    SyntaxKind::R_PAREN | SyntaxKind::R_BRACK | SyntaxKind::R_CURLY
                ) =>
        {
            rest
        }
        [first, rest @ ..] if open(first) => rest,
        all => all,
    };
    for el in inner {
        // Doc comments are not trivia: they stay, as `#[doc]` attributes do in rustc.
        let kind = el.kind();
        if kind.is_trivia() {
            gap = true;
            continue;
        }
        if gap && let Some(last) = out.last_mut() {
            last.set_space();
        }
        let joint = !std::mem::take(&mut gap);
        match el {
            NodeOrToken::Node(n) if n.kind() == SyntaxKind::TOKEN_TREE => {
                let open = n
                    .first_token()
                    .and_then(|t| t.text().chars().next())
                    .unwrap_or('(');
                out.push(Tt::Group {
                    open,
                    inner: token_trees(n),
                    space: false,
                });
            }
            NodeOrToken::Node(n) => {
                // Not expected inside a token tree; keep its tokens flat.
                for t in n
                    .descendants_with_tokens()
                    .filter_map(NodeOrToken::into_token)
                    .filter(|t| !t.kind().is_trivia())
                {
                    out.push(Tt::Leaf {
                        text: t.text().to_string(),
                        kind: t.kind(),
                        space: true,
                    });
                }
            }
            NodeOrToken::Token(t) => {
                if joint
                    && kind.is_punct()
                    && let Some(Tt::Leaf { text, kind: k, .. }) = out.last_mut()
                    && k.is_punct()
                {
                    let joined = format!("{text}{}", t.text());
                    if JOINED.contains(&joined.as_str()) {
                        *text = joined;
                        continue;
                    }
                }
                out.push(Tt::Leaf {
                    text: t.text().to_string(),
                    kind,
                    space: false,
                });
            }
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Frag {
    Ident,
    Lifetime,
    Literal,
    Tt,
    Block,
    Vis,
    Ty,
    Expr,
    Stmt,
    Pat,
    PatParam,
    /// The pattern of a `let` in a `stmt`, which ends at its `:` or `=`.
    LetPat,
}

#[derive(Clone, Debug)]
enum Pat {
    Lit(String),
    Frag(String, Frag),
    Group(char, Vec<Pat>),
    Rep {
        inner: Vec<Pat>,
        sep: Option<String>,
        op: char,
    },
}

/// Parses a matcher. `None` for a fragment or a form this module does not support.
fn parse_matcher(tts: &[Tt]) -> Option<Vec<Pat>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < tts.len() {
        match &tts[i] {
            Tt::Leaf { text, .. } if text == "$" => match tts.get(i + 1) {
                Some(Tt::Leaf { text: name, .. }) if tts.get(i + 2).is_some_and(|t| t.is(":")) => {
                    let frag = match tts.get(i + 3)?.text()? {
                        "ident" => Frag::Ident,
                        "lifetime" => Frag::Lifetime,
                        "literal" => Frag::Literal,
                        "tt" => Frag::Tt,
                        "block" => Frag::Block,
                        "vis" => Frag::Vis,
                        "ty" | "path" => Frag::Ty,
                        "expr" | "expr_2021" => Frag::Expr,
                        "stmt" => Frag::Stmt,
                        "pat" => Frag::Pat,
                        "pat_param" => Frag::PatParam,
                        _ => return None,
                    };
                    out.push(Pat::Frag(name.clone(), frag));
                    i += 4;
                }
                Some(Tt::Group {
                    open: '(', inner, ..
                }) => {
                    let (sep, op, used) = repetition_tail(&tts[i + 2..])?;
                    out.push(Pat::Rep {
                        inner: parse_matcher(inner)?,
                        sep,
                        op,
                    });
                    i += 2 + used;
                }
                _ => return None,
            },
            Tt::Leaf { text, .. } => {
                out.push(Pat::Lit(text.clone()));
                i += 1;
            }
            Tt::Group { open, inner, .. } => {
                out.push(Pat::Group(*open, parse_matcher(inner)?));
                i += 1;
            }
        }
    }
    Some(out)
}

/// The separator and operator after a `$( ... )` group, and how many tokens they take.
fn repetition_tail(tts: &[Tt]) -> Option<(Option<String>, char, usize)> {
    let op = |t: &Tt| match t.text() {
        Some("*") => Some('*'),
        Some("+") => Some('+'),
        Some("?") => Some('?'),
        _ => None,
    };
    let first = tts.first()?;
    if let Some(o) = op(first)
        && tts.get(1).and_then(op).is_none()
    {
        return Some((None, o, 1));
    }
    let sep = first.text()?.to_string();
    let o = op(tts.get(1)?)?;
    Some((Some(sep), o, 2))
}

/// What a fragment of a matcher bound. Matching clones the bindings at each step, so each
/// clone must take constant time: texts are shared, and a repetition binds its iterations as
/// they are, to be made into lists once the whole call has matched (see [`materialize`]).
/// Building the lists at the end of each repetition took time quadratic in its length when a
/// rule failed after it, since the matcher then backs off one iteration at a time.
#[derive(Clone, Debug)]
enum Bind {
    One(Rc<str>),
    Many(Vec<Bind>),
    /// The iterations of a repetition, last first, whose bindings of this name form the list.
    Seq(Option<Rc<Iteration>>),
}

type Binds = BTreeMap<String, Bind>;

/// How many match steps one call may take before the expansion gives up.
const STEP_BUDGET: u32 = 20_000;

struct Matcher {
    steps: Cell<u32>,
    /// A fragment was met whose end this module cannot find as rustc would, such as a closure
    /// that does not start an `expr`. The expansion then gives up: trying a later rule could
    /// generate items that rustc never generates.
    unsure: Cell<bool>,
}

impl Matcher {
    fn tick(&self) -> Option<()> {
        let n = self.steps.get() + 1;
        self.steps.set(n);
        (n <= STEP_BUDGET).then_some(())
    }

    /// Matches `pats` against `toks[pos..]`, then calls `k` with the end position and the
    /// bindings. Returns the first result that `k` accepts.
    fn seq(
        &self,
        pats: &[Pat],
        toks: &[Tt],
        pos: usize,
        b: Binds,
        k: &mut dyn FnMut(usize, Binds) -> Option<Binds>,
    ) -> Option<Binds> {
        self.tick()?;
        let Some((first, rest)) = pats.split_first() else {
            return k(pos, b);
        };
        match first {
            Pat::Lit(s) => {
                if toks.get(pos)?.is(s) {
                    self.seq(rest, toks, pos + 1, b, k)
                } else {
                    None
                }
            }
            Pat::Group(open, inner) => {
                let inner_toks = toks.get(pos)?.group(*open)?;
                let n = inner_toks.len();
                let b = self.seq(inner, inner_toks, 0, b, &mut |p, b| (p == n).then_some(b))?;
                self.seq(rest, toks, pos + 1, b, k)
            }
            Pat::Frag(name, frag) => {
                let len = fragment_len(*frag, toks, pos, &self.unsure)?;
                let mut text = String::new();
                for t in &toks[pos..pos + len] {
                    t.write(&mut text);
                }
                // The text keeps the space after its last token, as between the tokens of a
                // `$($t:tt)*` repetition.
                let mut b = b;
                b.insert(name.clone(), Bind::One(text.into()));
                self.seq(rest, toks, pos + len, b, k)
            }
            Pat::Rep { inner, sep, op } => {
                self.rep(inner, sep.as_deref(), *op, rest, toks, pos, b, None, k)
            }
        }
    }

    /// One more iteration of a repetition if it matches, else the rest of the pattern.
    #[allow(clippy::too_many_arguments)]
    fn rep(
        &self,
        inner: &[Pat],
        sep: Option<&str>,
        op: char,
        rest: &[Pat],
        toks: &[Tt],
        pos: usize,
        b: Binds,
        iters: Option<Rc<Iteration>>,
        k: &mut dyn FnMut(usize, Binds) -> Option<Binds>,
    ) -> Option<Binds> {
        self.tick()?;
        if op != '?' || iters.is_none() {
            let start = match sep {
                Some(s) if iters.is_some() => toks.get(pos).filter(|t| t.is(s)).map(|_| pos + 1),
                _ => Some(pos),
            };
            if let Some(start) = start {
                let found = self.seq(inner, toks, start, Binds::new(), &mut |q, ib| {
                    if q == pos {
                        return None;
                    }
                    let iters = Some(Rc::new(Iteration {
                        binds: ib,
                        prev: iters.clone(),
                    }));
                    self.rep(inner, sep, op, rest, toks, q, b.clone(), iters, k)
                });
                if found.is_some() {
                    return found;
                }
            }
        }
        if op == '+' && iters.is_none() {
            return None;
        }
        let mut b = b;
        let mut names = Vec::new();
        pattern_names(inner, &mut names);
        for name in names {
            b.insert(name, Bind::Seq(iters.clone()));
        }
        self.seq(rest, toks, pos, b, k)
    }
}

/// The bindings of one iteration of a repetition, and of the ones before it. Each step adds
/// one in constant time; a list in a `Vec` was copied at every step.
#[derive(Debug)]
struct Iteration {
    binds: Binds,
    prev: Option<Rc<Iteration>>,
}

/// The bindings of a whole match, with each repetition's iterations made into lists: for each
/// name, the binding of that name in each iteration in order, or an empty list for an
/// iteration that does not bind it.
fn materialize(b: Binds) -> Binds {
    fn bind(name: &str, v: Bind) -> Bind {
        let Bind::Seq(iters) = v else { return v };
        let mut seq = Vec::new();
        let mut it = iters.as_deref();
        while let Some(i) = it {
            seq.push(
                i.binds
                    .get(name)
                    .map_or(Bind::Many(Vec::new()), |v| bind(name, v.clone())),
            );
            it = i.prev.as_deref();
        }
        seq.reverse();
        Bind::Many(seq)
    }
    b.into_iter()
        .map(|(name, v)| {
            let v = bind(&name, v);
            (name, v)
        })
        .collect()
}

fn pattern_names(pats: &[Pat], out: &mut Vec<String>) {
    for p in pats {
        match p {
            Pat::Frag(name, _) => out.push(name.clone()),
            Pat::Group(_, inner) | Pat::Rep { inner, .. } => pattern_names(inner, out),
            Pat::Lit(_) => {}
        }
    }
}

/// How many token trees a fragment takes at `pos`, or `None` if it does not match. Sets
/// `unsure` if the end cannot be found as rustc finds it.
fn fragment_len(frag: Frag, toks: &[Tt], pos: usize, unsure: &Cell<bool>) -> Option<usize> {
    let tok = toks.get(pos);
    let leaf_kind = |t: Option<&Tt>| match t {
        Some(Tt::Leaf { kind, .. }) => Some(*kind),
        _ => None,
    };
    match frag {
        Frag::Tt => tok.map(|_| 1),
        Frag::Block => tok?.group('{').map(|_| 1),
        Frag::Ident => tok?.text().filter(|s| is_ident(s)).map(|_| 1),
        Frag::Lifetime => (leaf_kind(tok)? == SyntaxKind::LIFETIME_IDENT).then_some(1),
        Frag::Literal => {
            let lit = |k: SyntaxKind| {
                k.is_literal() || matches!(k, SyntaxKind::TRUE_KW | SyntaxKind::FALSE_KW)
            };
            if lit(leaf_kind(tok)?) {
                Some(1)
            } else if tok?.is("-") && leaf_kind(toks.get(pos + 1)).is_some_and(lit) {
                Some(2)
            } else {
                None
            }
        }
        Frag::Vis => {
            if !tok.is_some_and(|t| t.is("pub")) {
                return Some(0);
            }
            let restricted = toks
                .get(pos + 1)
                .and_then(|t| t.group('('))
                .is_some_and(|g| {
                    g.first()
                        .is_some_and(|t| ["crate", "self", "super", "in"].iter().any(|s| t.is(s)))
                });
            Some(if restricted { 2 } else { 1 })
        }
        Frag::Stmt => stmt_len(toks, pos, unsure),
        Frag::Ty | Frag::Expr | Frag::Pat | Frag::PatParam | Frag::LetPat => {
            let stops: &[&str] = match frag {
                Frag::Ty => &[",", ";", "=>", "=", "|", ":", ">", "as", "where"],
                Frag::Expr => &[",", ";", "=>"],
                Frag::Pat => &[",", "=>", "=", "if", "in"],
                Frag::LetPat => &[",", ";", "=>", "=", ":", "else"],
                _ => &[",", "=>", "=", "|", "if", "in"],
            };
            let ty = frag == Frag::Ty;
            let mut end = pos;
            if frag == Frag::Expr {
                // A closure's parameters may hold commas: `|a, b| a`.
                let mut p = pos;
                while toks
                    .get(p)
                    .is_some_and(|t| t.is("move") || t.is("async") || t.is("static"))
                {
                    p += 1;
                }
                if toks.get(p).is_some_and(|t| t.is("|")) {
                    end = (p + 1..toks.len()).find(|&i| toks[i].is("|"))? + 1;
                }
            }
            // Depth in generic lists. In a type every `<` opens one. In an expression or a
            // pattern, the `<` of a turbofish or of a qualified path where an operand or a
            // subpattern starts does, and in an expression one in the type after `as`, and the
            // lists nested in them. Another `<` is a comparison.
            let mut depth = 0i32;
            // In an expression, inside the type after `as`: rustc parses a type there, so a
            // `<` opens generic arguments, as in `x as HashMap<K, V>`. `Some(true)` where the
            // type needs more tokens, as after `as`, `&` or `::`, and `Some(false)` after a
            // whole type, as after `u8`, `Vec<u8>` or `[u8; 4]`. See [`cast_step`].
            let mut cast: Option<bool> = None;
            // In an expression or a pattern, whether an operand or a subpattern starts here,
            // where a `<` can only open a qualified path, as in `a + <HashMap<K, V>>::new()`
            // or `A | <T as Tr<A, B>>::C`.
            let mut operand = true;
            while let Some(t) = toks.get(end) {
                if depth == 0 && end > pos {
                    let stop = t.text().is_some_and(|s| stops.contains(&s))
                        || (ty
                            && (t.group('{').is_some()
                                || (t.group('[').is_some() && ends_type(&toks[end - 1]))));
                    if stop {
                        break;
                    }
                    if frag == Frag::Expr && t.is("|") {
                        // A closure here, as in `f = |a, b| a`, cannot be told from `|` as
                        // an operator.
                        unsure.set(true);
                        return None;
                    }
                    if frag == Frag::Expr && cast.is_none() && t.is("->") {
                        // The return type of a closure, as in `|x| -> Pair<A, B> { x }`.
                        end = closure_body_end(toks, end + 1, unsure)?;
                        operand = false;
                        continue;
                    }
                }
                let prev = end.checked_sub(1).filter(|&p| p >= pos).map(|p| &toks[p]);
                if frag == Frag::Expr && depth == 0 {
                    cast = if t.is("as") {
                        Some(true)
                    } else {
                        cast.and_then(|more| cast_step(more, t, prev))
                    };
                }
                let generic = ty
                    || depth > 0
                    || operand
                    || prev.is_some_and(|p| p.is("::"))
                    || cast.is_some();
                let open = depth;
                match t.text() {
                    Some("<") if generic => depth += 1,
                    Some("<<") if generic => depth += 2,
                    Some(">" | ">=") if ty || depth > 0 => depth -= 1,
                    Some(">>" | ">>=") if ty || depth > 0 => depth -= 2,
                    _ => {}
                }
                if depth < 0 {
                    break;
                }
                if !ty && depth == 0 {
                    // A `>` that closes generic arguments ends an operand; an operator, or a
                    // keyword such as `return`, starts one. A `&`, `*` or `!` of the type after
                    // `as` is not an operator.
                    operand = open == 0
                        && cast.is_none()
                        && t.text().is_some_and(|s| match frag {
                            Frag::Expr => {
                                starts_operand(s)
                                    || (operand && continues_prefix(t, prev, toks.get(end + 1)))
                            }
                            _ => starts_subpattern(s),
                        });
                }
                end += 1;
            }
            (end > pos).then_some(end - pos)
        }
    }
}

/// How many token trees a `stmt` fragment takes at `pos`. rustc reads a `let`, with a pattern,
/// a type after `:` and an expression after `=`; an item, whose generics and final `;` belong
/// to it; or an expression. Outer attributes come first.
fn stmt_len(toks: &[Tt], pos: usize, unsure: &Cell<bool>) -> Option<usize> {
    let mut i = pos;
    while toks.get(i).is_some_and(|t| t.is("#"))
        && toks.get(i + 1).is_some_and(|t| t.group('[').is_some())
    {
        i += 2;
    }
    let is = |j: usize, s: &str| toks.get(j).is_some_and(|t| t.is(s));
    if is(i, "let") {
        let mut j = i + 1;
        j += fragment_len(Frag::LetPat, toks, j, unsure)?;
        if is(j, ":") {
            j += 1;
            j += fragment_len(Frag::Ty, toks, j, unsure)?;
        }
        if is(j, "=") {
            j += 1;
            j += fragment_len(Frag::Expr, toks, j, unsure)?;
        }
        return Some(j - pos);
    }
    if let Some(kw) = item_keyword(toks, i) {
        return item_end(toks, kw, unsure).map(|end| end - pos);
    }
    fragment_len(Frag::Expr, toks, i, unsure).map(|n| i + n - pos)
}

/// If an item starts at `i`, after its outer attributes, the position of its keyword, such as
/// `fn` or `struct`, past the visibility and qualifiers. `None` for an expression, such as an
/// `unsafe` or `const` block or a `static` closure.
fn item_keyword(toks: &[Tt], i: usize) -> Option<usize> {
    let is = |j: usize, s: &str| toks.get(j).is_some_and(|t| t.is(s));
    let ident =
        |j: usize| matches!(toks.get(j), Some(Tt::Leaf { kind, .. }) if *kind == SyntaxKind::IDENT);
    let mut j = i;
    if is(j, "pub") {
        j += 1;
        if toks.get(j).is_some_and(|t| t.group('(').is_some()) {
            j += 1;
        }
    }
    loop {
        let t = toks.get(j)?;
        match t.text()? {
            "default" | "unsafe" | "async" | "safe" | "auto"
                if toks.get(j + 1).is_some_and(|n| {
                    n.group('{').is_none() && !n.is("move") && !n.is("|") && !n.is("||")
                }) =>
            {
                j += 1
            }
            "const"
                if !is(j + 1, "_")
                    && !ident(j + 1)
                    && toks.get(j + 1).is_some_and(|n| {
                        n.group('{').is_none()
                            && !n.is("|")
                            && !n.is("||")
                            && !n.is("move")
                            && !n.is("async")
                    }) =>
            {
                j += 1
            }
            "extern" => {
                if matches!(toks.get(j + 1), Some(Tt::Leaf { kind, .. }) if kind.is_literal()) {
                    j += 1;
                }
                // An extern block, `extern crate` or `extern "abi" fn`.
                return Some(j);
            }
            "fn" | "struct" | "enum" | "trait" | "impl" | "type" | "mod" | "use" => {
                return Some(j);
            }
            "const" | "static" if is(j + 1, "_") || is(j + 1, "mut") || ident(j + 1) => {
                return Some(j);
            }
            "union" | "macro" if ident(j + 1) => return Some(j),
            "macro_rules" if is(j + 1, "!") => return Some(j),
            _ => return None,
        }
    }
}

/// The end of the item whose keyword is at `kw`: after the first `{` group outside generic
/// arguments for an item with a body, or after its `;`. The expression of a `const` or
/// `static` is read as an `expr`. `None`, with `unsure` set, if the item does not end there,
/// which rustc rejects.
fn item_end(toks: &[Tt], kw: usize, unsure: &Cell<bool>) -> Option<usize> {
    let word = toks[kw].text().unwrap_or_default();
    // `use a::{b, c};` and `extern crate a;` end at their `;`, not at a group.
    let braced = !matches!(word, "use" | "type" | "const" | "static")
        && !toks.get(kw + 1).is_some_and(|t| t.is("crate"));
    let mut depth = 0i32;
    let mut j = kw + 1;
    while let Some(t) = toks.get(j) {
        if depth == 0 {
            if braced && t.group('{').is_some() {
                return Some(j + 1);
            }
            match t.text() {
                Some(";") => return Some(j + 1),
                Some("=") if matches!(word, "const" | "static") => {
                    let e = j + 1 + fragment_len(Frag::Expr, toks, j + 1, unsure)?;
                    if toks.get(e).is_some_and(|t| t.is(";")) {
                        return Some(e + 1);
                    }
                    break;
                }
                Some("," | "=>") => break,
                _ => {}
            }
        }
        match t.text() {
            Some("<") => depth += 1,
            Some("<<") => depth += 2,
            Some(">" | ">=") => depth -= 1,
            Some(">>" | ">>=") => depth -= 2,
            _ => {}
        }
        if depth < 0 {
            break;
        }
        j += 1;
    }
    unsure.set(true);
    None
}

/// Where the block after the `->` of a closure ends. rustc reads a type there, so every `<`
/// opens generic arguments, and then a block, the first `{` group outside them. `None`, with
/// `unsure` set, if no block comes first, which rustc rejects.
fn closure_body_end(toks: &[Tt], from: usize, unsure: &Cell<bool>) -> Option<usize> {
    let mut depth = 0i32;
    for (i, t) in toks.iter().enumerate().skip(from) {
        if depth == 0 && i > from && t.group('{').is_some() {
            return Some(i + 1);
        }
        match t.text() {
            Some("<") => depth += 1,
            Some("<<") => depth += 2,
            Some(">" | ">=") => depth -= 1,
            Some(">>" | ">>=") => depth -= 2,
            Some("," | ";" | "=>") if depth == 0 => break,
            _ => {}
        }
        if depth < 0 {
            break;
        }
    }
    unsure.set(true);
    None
}

/// Whether a subpattern follows the token `s` in a pattern, as after `|`, `@` or `..=`.
fn starts_subpattern(s: &str) -> bool {
    matches!(
        s,
        "|" | "@" | "&" | "&&" | ".." | "..=" | "..." | "mut" | "ref" | "box"
    )
}

/// Whether an operand of an expression follows the token `s`: an operator or a keyword that
/// takes an expression.
fn starts_operand(s: &str) -> bool {
    matches!(
        s,
        "+" | "-"
            | "*"
            | "/"
            | "%"
            | "^"
            | "!"
            | "&"
            | "|"
            | "&&"
            | "||"
            | "=="
            | "!="
            | "<"
            | ">"
            | "<="
            | ">="
            | "<<"
            | ">>"
            | "="
            | "+="
            | "-="
            | "*="
            | "/="
            | "%="
            | "^="
            | "&="
            | "|="
            | "<<="
            | ">>="
            | ".."
            | "..="
            | "return"
            | "break"
            | "if"
            | "while"
            | "match"
            | "in"
            | "let"
            | "else"
            | "yield"
    )
}

/// Whether `t` continues a prefix after which an operand still starts: the `mut` of `&mut`,
/// the `raw` and `const` or `mut` of `&raw const` and `&raw mut`, and the label of
/// `break 'a`. A `<` after them opens a qualified path, as in `&mut <T as Tr<A, B>>::C`.
fn continues_prefix(t: &Tt, prev: Option<&Tt>, next: Option<&Tt>) -> bool {
    let after = |ss: &[&str]| prev.is_some_and(|p| ss.iter().any(|s| p.is(s)));
    match t {
        Tt::Leaf { text, kind, .. } => match text.as_str() {
            "mut" => after(&["&", "&&", "raw"]),
            "const" => after(&["raw"]),
            "raw" => after(&["&", "&&"]) && next.is_some_and(|n| n.is("const") || n.is("mut")),
            _ => *kind == SyntaxKind::LIFETIME_IDENT && after(&["break"]),
        },
        Tt::Group { .. } => false,
    }
}

/// The state of the type after `as` in an expression once it takes `t` (which follows
/// `prev`), or `None` if `t` ends it. `more` says whether the type needs more tokens, as after
/// `as`, `&`, `*const`, `dyn` or `::`; then a prefix, a path segment, a group, `!` or the `<`
/// of a qualified path can come. After a whole type, as after `u8`, `Vec<u8>` or `[u8; 4]`,
/// only `::`, the generic arguments or `(..)` of a path segment, and the `->` after `(..)`
/// continue it, as in `foo::Bar<A>::Out` or `fn(A) -> B`. So in `x as u8 & y < z` the `&` is
/// an operator and the `<` a comparison.
fn cast_step(more: bool, t: &Tt, prev: Option<&Tt>) -> Option<bool> {
    let segment = |p: Option<&Tt>| {
        matches!(p, Some(Tt::Leaf { kind, .. }) if *kind == SyntaxKind::IDENT)
            || p.is_some_and(|p| ["Self", "self", "super", "crate"].iter().any(|s| p.is(s)))
    };
    match t {
        Tt::Group { open, .. } => match open {
            '(' | '[' if more => Some(false),
            // `Fn(A) -> B`.
            '(' if segment(prev) => Some(false),
            _ => None,
        },
        Tt::Leaf { text, kind, .. } if more => match text.as_str() {
            "&" | "&&" | "*" | "mut" | "const" | "dyn" | "impl" | "unsafe" | "extern" | "fn"
            | "for" | "::" => Some(true),
            // `for<'a> fn(&'a u8)`: a type still follows the lifetimes.
            "<" | "<<" if prev.is_some_and(|p| p.is("for")) => Some(true),
            // A qualified path, `<T as Tr>::Out`.
            "<" | "<<" => Some(false),
            "!" | "_" | "Self" | "self" | "super" | "crate" => Some(false),
            _ => match kind {
                SyntaxKind::IDENT => Some(false),
                SyntaxKind::LIFETIME_IDENT | SyntaxKind::STRING => Some(true),
                _ => None,
            },
        },
        Tt::Leaf { text, .. } => match text.as_str() {
            "::" => Some(true),
            "<" | "<<" if segment(prev) => Some(false),
            "->" if prev.is_some_and(|p| p.group('(').is_some()) => Some(true),
            _ => None,
        },
    }
}

/// Whether a type can end with `t`, so that a `[` group after it is not part of the type, as
/// it is in `&[u8]` or `&'a mut [u8]`.
fn ends_type(t: &Tt) -> bool {
    match t {
        Tt::Group { open, .. } => matches!(open, '(' | '['),
        Tt::Leaf { text, kind, .. } => {
            matches!(
                kind,
                SyntaxKind::IDENT | SyntaxKind::SELF_TYPE_KW | SyntaxKind::UNDERSCORE
            ) || matches!(text.as_str(), ">" | ">>" | "!")
        }
    }
}

fn is_ident(s: &str) -> bool {
    let s = s.strip_prefix("r#").unwrap_or(s);
    let mut chars = s.chars();
    s != "_"
        && chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_')
}

/// Writes the transcriber with the bindings substituted.
fn transcribe(tts: &[Tt], b: &Binds, out: &mut String) -> Option<()> {
    let space = |out: &mut String, t: &Tt| {
        if t.space() {
            out.push(' ');
        }
    };
    let mut i = 0;
    while i < tts.len() {
        let t = &tts[i];
        if !t.is("$") {
            match t {
                Tt::Group { open, inner, .. } => {
                    out.push(*open);
                    transcribe(inner, b, out)?;
                    out.push(close_of(*open));
                    space(out, t);
                }
                leaf => leaf.write(out),
            }
            i += 1;
            continue;
        }
        match tts.get(i + 1) {
            Some(var @ Tt::Leaf { text: name, .. }) => {
                match (name.as_str(), b.get(name)) {
                    ("crate", _) => emit(out, "crate"),
                    (_, Some(Bind::One(text))) => emit(out, text),
                    (_, Some(Bind::Many(_) | Bind::Seq(_))) => return None,
                    (_, None) => {
                        out.push('$');
                        out.push_str(name);
                    }
                }
                space(out, var);
                i += 2;
            }
            Some(Tt::Group {
                open: '(', inner, ..
            }) => {
                let (sep, _, used) = repetition_tail(&tts[i + 2..])?;
                let mut names = Vec::new();
                transcriber_names(inner, &mut names);
                let seqs: Vec<(&String, &Vec<Bind>)> = names
                    .iter()
                    .filter_map(|n| match b.get(n) {
                        Some(Bind::Many(v)) => Some((n, v)),
                        _ => None,
                    })
                    .collect();
                let n = seqs.first()?.1.len();
                if seqs.iter().any(|(_, v)| v.len() != n) {
                    return None;
                }
                // The bindings without the repeated ones, which each iteration sets. Copying
                // all of them at each iteration took time quadratic in the repetition.
                let mut rest = b.clone();
                for (name, _) in &seqs {
                    rest.remove(*name);
                }
                for j in 0..n {
                    if j > 0
                        && let Some(s) = &sep
                    {
                        emit(out, s);
                        out.push(' ');
                    }
                    let mut bj = rest.clone();
                    for (name, v) in &seqs {
                        bj.insert((*name).clone(), v[j].clone());
                    }
                    transcribe(inner, &bj, out)?;
                }
                space(out, &tts[i + 1 + used]);
                i += 2 + used;
            }
            _ => {
                out.push('$');
                i += 1;
            }
        }
    }
    Some(())
}

fn transcriber_names(tts: &[Tt], out: &mut Vec<String>) {
    for (i, t) in tts.iter().enumerate() {
        match t {
            Tt::Leaf { text, .. } if i > 0 && tts[i - 1].is("$") => out.push(text.clone()),
            Tt::Group { inner, .. } => transcriber_names(inner, out),
            Tt::Leaf { .. } => {}
        }
    }
}

/// A `macro_rules!` definition: each rule's matcher, or `None` if it does not parse, and its
/// transcriber.
#[derive(Clone, Debug)]
pub struct MacroRules {
    rules: Vec<(Option<Vec<Pat>>, Vec<Tt>)>,
}

impl MacroRules {
    /// Reads the rules from the body token tree of a `macro_rules!`. `None` if the body is not
    /// a list of `(matcher) => {transcriber}` rules.
    pub fn parse(body: &SyntaxNode) -> Option<MacroRules> {
        let tts = token_trees(body);
        let mut rules = Vec::new();
        let mut i = 0;
        while i < tts.len() {
            let matcher = match &tts[i] {
                Tt::Group { inner, .. } => inner,
                _ => return None,
            };
            if !tts.get(i + 1)?.is("=>") {
                return None;
            }
            let transcriber = match tts.get(i + 2)? {
                Tt::Group { inner, .. } => inner.clone(),
                _ => return None,
            };
            rules.push((parse_matcher(matcher), transcriber));
            i += 3;
            if tts.get(i).is_some_and(|t| t.is(";")) {
                i += 1;
            }
        }
        Some(MacroRules { rules })
    }

    /// The source text that a call expands to, given the call's argument token tree. Rules are
    /// tried in order, as `macro_rules!` does. `None` if no rule matches, or if a rule that
    /// comes first cannot be checked, or if a fragment's end is uncertain.
    pub fn expand(&self, args: &SyntaxNode) -> Option<String> {
        // The matcher recurses at each step, so the whole step budget needs a large stack.
        // `outline::parse` runs on a thread whose stack holds it.
        let toks = token_trees(args);
        let toks = toks.as_slice();
        let n = toks.len();
        let m = Matcher {
            steps: Cell::new(0),
            unsure: Cell::new(false),
        };
        for (pats, transcriber) in &self.rules {
            let pats = pats.as_ref()?;
            let found = m.seq(pats, toks, 0, Binds::new(), &mut |p, b| {
                (p == n).then_some(b)
            });
            if m.unsure.get() {
                return None;
            }
            if let Some(b) = found {
                let mut out = String::new();
                transcribe(transcriber, &materialize(b), &mut out)?;
                return Some(out);
            }
            if m.steps.get() > STEP_BUDGET {
                return None;
            }
        }
        None
    }
}
