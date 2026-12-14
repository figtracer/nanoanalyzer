//! Expands calls of `macro_rules!` macros defined in the same file, just enough to list the
//! items a call defines.
//!
//! The matcher supports literal tokens, delimited groups, repetitions, and the fragments
//! `ident`, `lifetime`, `literal`, `tt`, `block`, `vis`, `ty`, `path`, `expr`, `pat`,
//! `pat_param` and `stmt`. A fragment that spans several tokens is read by [`Reader`], which
//! knows only the part of Rust's grammar where every token tells for certain whether rustc
//! goes on with the fragment or ends it. Where it cannot tell, the whole call is not expanded
//! and defines no known items: a guessed end may make a later rule match, and that rule may
//! generate items rustc never defines. So the expansion never falls back to a later rule
//! unless rustc does too. Another fragment, a rule that does not parse, or a step budget that
//! runs out also stop the expansion.

use std::{cell::Cell, collections::BTreeMap, rc::Rc};

use ra_ap_syntax::{NodeOrToken, SyntaxElement, SyntaxKind, SyntaxNode};

/// A token, or a delimited group of them. `space` says whether whitespace or a comment
/// follows it in the source, so that an expansion keeps the layout of the code it comes from.
/// `shown`, if set, is written in place of the token: a doc comment in a call matches as the
/// tokens of its `#[doc]` attribute (see [`desugar_docs`]), and is written as the comment.
/// `at` is the offset of the token (of the open delimiter of a group) in its syntax tree.
#[derive(Clone, Debug)]
enum Tt {
    Leaf {
        text: String,
        kind: SyntaxKind,
        space: bool,
        shown: Option<Rc<str>>,
        at: u32,
    },
    Group {
        open: char,
        inner: Vec<Tt>,
        space: bool,
        shown: Option<Rc<str>>,
        at: u32,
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
        self.write_at(out, &mut None);
    }

    /// Writes the token as [`Tt::write`] does. With `origins`, pushes for each token written
    /// its offset in `out`, its own [`Tt`] offset and its length.
    fn write_at(&self, out: &mut String, origins: &mut Option<&mut Vec<(u32, u32, u32)>>) {
        let mut put = |out: &mut String, text: &str, at: u32| {
            emit(out, text);
            if let Some(o) = origins.as_deref_mut() {
                o.push(((out.len() - text.len()) as u32, at, text.len() as u32));
            }
        };
        if let Tt::Leaf {
            shown: Some(text),
            at,
            ..
        }
        | Tt::Group {
            shown: Some(text),
            at,
            ..
        } = self
        {
            if !text.is_empty() {
                put(out, text, *at);
                out.push(if text.starts_with("//") { '\n' } else { ' ' });
            }
            return;
        }
        match self {
            Tt::Leaf {
                text, space, at, ..
            } => {
                put(out, text, *at);
                if text.starts_with("//") {
                    // A line doc comment ends at the end of its line.
                    out.push('\n');
                } else if *space {
                    out.push(' ');
                }
            }
            Tt::Group {
                open, inner, space, ..
            } => {
                out.push(*open);
                for t in inner {
                    t.write_at(out, origins);
                }
                out.push(close_of(*open));
                if *space {
                    out.push(' ');
                }
            }
        }
    }
}

/// Appends a token, with a space if the lexer would otherwise read it and the text before it
/// in another way. In an expansion, two tokens from different places can touch (a binding, a
/// token of the transcriber, a separator, two iterations), and rustc never joins them. Two
/// words would be one name or one literal with a prefix or a suffix (`r` and a string are a
/// raw string, which ends at another quote), `/` before `/` or `*` would start a comment, and
/// a number and a `.` would be another number (`1` `.` `5` is not `1.5`, `1.` `x` is not
/// `1.x`). Operators need no space: the parser gets them one character at a time.
fn emit(out: &mut String, text: &str) {
    // A name can hold characters that are not alphanumeric, such as `℘`; all of them are
    // outside ASCII. A quote starts or ends a literal or a lifetime, and `#` a raw one.
    let word = |c: char| c.is_alphanumeric() || !c.is_ascii() || "_'\"#".contains(c);
    let dot = text.starts_with('.');
    // The first rule puts a space before every other `.` after a number, so a `.` that is
    // still at the end of a number is a part of it: `1.`.
    let after_float = out.strip_suffix('.').is_some_and(ends_with_number);
    if out.ends_with(word) && text.starts_with(word)
        || out.ends_with('/') && text.starts_with(['/', '*'])
        || dot && ends_with_number(out)
        || after_float && (dot || text.starts_with(word))
    {
        out.push(' ');
    }
    out.push_str(text);
}

/// True if the text ends with a number: `1`, `0x1f`, `2.5`, `1u8`, but not the name `a1`.
fn ends_with_number(text: &str) -> bool {
    let name = |c: char| c.is_alphanumeric() || c == '_' || !c.is_ascii();
    let before = text.trim_end_matches(name);
    text[before.len()..].starts_with(|c: char| c.is_ascii_digit())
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
    "::", "=>", "->", "<-", "..", "...", "..=", "==", "!=", "<=", ">=", "&&", "||", "<<", ">>",
    "+=", "-=", "*=", "/=", "%=", "^=", "&=", "|=", "<<=", ">>=",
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
                    shown: None,
                    at: n.text_range().start().into(),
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
                        shown: None,
                        at: t.text_range().start().into(),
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
                    shown: None,
                    at: t.text_range().start().into(),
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
    Path,
    Expr,
    Stmt,
    Pat,
    PatParam,
    Meta,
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
                // `$crate` is one token, also before a `:`. No token of a call is equal to it.
                Some(name) if name.is("crate") => {
                    out.push(Pat::Lit("$crate".to_string()));
                    i += 2;
                }
                Some(Tt::Leaf { text: name, .. }) if tts.get(i + 2).is_some_and(|t| t.is(":")) => {
                    let frag = match tts.get(i + 3)?.text()? {
                        "ident" => Frag::Ident,
                        "lifetime" => Frag::Lifetime,
                        "literal" => Frag::Literal,
                        "tt" => Frag::Tt,
                        "block" => Frag::Block,
                        "vis" => Frag::Vis,
                        "ty" => Frag::Ty,
                        "path" => Frag::Path,
                        "expr" | "expr_2021" => Frag::Expr,
                        "stmt" => Frag::Stmt,
                        "pat" => Frag::Pat,
                        "pat_param" => Frag::PatParam,
                        "meta" => Frag::Meta,
                        _ => return None,
                    };
                    out.push(Pat::Frag(bare(name).to_string(), frag));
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
            // rustc skips a doc comment in a matcher.
            Tt::Leaf { kind, .. } if doc_comment(*kind) => i += 1,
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

/// The separator and operator after a `$( ... )` group, and how many tokens they take. As in
/// rustc, a first `*`, `+` or `?` is the operator, never a separator: `$(a)+?` is `$(a)+` and
/// then the token `?`. `None` where rustc rejects the definition: "expected one of: `*`, `+`,
/// or `?`", or "the `?` macro repetition operator does not take a separator".
fn repetition_tail(tts: &[Tt]) -> Option<(Option<String>, char, usize)> {
    let op = |t: &Tt| match t.text() {
        Some("*") => Some('*'),
        Some("+") => Some('+'),
        Some("?") => Some('?'),
        _ => None,
    };
    let first = tts.first()?;
    if let Some(o) = op(first) {
        return Some((None, o, 1));
    }
    let sep = first.text()?.to_string();
    let o = op(tts.get(1)?).filter(|o| *o != '?')?;
    Some((Some(sep), o, 2))
}

/// What a fragment of a matcher bound. Matching clones the bindings at each step, so each
/// clone must take constant time: texts are shared, and a repetition binds its iterations as
/// they are, to be made into lists once the whole call has matched (see [`materialize`]).
/// Building the lists at the end of each repetition took time quadratic in its length when a
/// rule failed after it, since the matcher then backs off one iteration at a time.
#[derive(Clone, Debug)]
enum Bind {
    One(Rc<Bound>),
    Many(Vec<Bind>),
    /// The iterations of a repetition, last first, whose bindings of this name form the list.
    Seq(Option<Rc<Iteration>>),
}

type Binds = BTreeMap<String, Bind>;

/// The tokens that a fragment matched, as text with the space after the last token kept
/// (see [`Expansion`]). For code ([`MacroRules::expand_code`]), the offset of each token in
/// the text with its offset in the call, and whether rustc reads the fragment as one operand
/// where the transcriber puts it, so that its text needs parentheses.
#[derive(Debug)]
struct Bound {
    text: String,
    origins: Vec<(u32, u32, u32)>,
    wrap: bool,
}

/// Whether the text of a fragment needs parentheses to stay one operand where it is written,
/// as rustc keeps a fragment whole: `$e * 2` for `1 + 1` is `(1 + 1) * 2`.
fn wraps(frag: Frag, toks: &[Tt]) -> bool {
    match frag {
        Frag::Expr => toks.len() > 1,
        Frag::Literal => toks.len() > 1,
        Frag::Ty => toks.iter().any(|t| t.is("+")),
        Frag::Pat | Frag::PatParam => toks.iter().any(|t| t.is("|")),
        _ => false,
    }
}

/// How many match steps one call may take before the expansion gives up.
const STEP_BUDGET: u32 = 20_000;

struct Matcher {
    /// The bindings keep the offsets of their tokens, for [`MacroRules::expand_code`].
    code: bool,
    steps: Cell<u32>,
    /// A fragment was met whose end this module cannot find for certain as rustc would. The
    /// expansion then gives up: trying a later rule could generate items that rustc never
    /// generates.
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
                let tok = toks.get(pos)?;
                if tok.is(s) {
                    self.seq(rest, toks, pos + 1, b, k)
                } else {
                    // rustc compares names, and the names of lifetimes, in Unicode normal form
                    // C, which this module does not compute: two names that are not ASCII may
                    // still be the same.
                    let name = |x: &str| {
                        let x = x.strip_prefix('\'').unwrap_or(x);
                        x.chars().next().is_some_and(|c| !c.is_ascii_punctuation())
                    };
                    if (word(tok) || lifetime(tok))
                        && name(s)
                        && !(s.is_ascii() && tok.text().is_some_and(str::is_ascii))
                    {
                        self.unsure.set(true);
                    }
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
                let taken = &toks[pos..pos + len];
                let mut text = String::new();
                let mut origins = Vec::new();
                let mut record = self.code.then_some(&mut origins);
                for t in taken {
                    t.write_at(&mut text, &mut record);
                }
                // The text keeps the space after its last token: see [`Expansion`].
                let bound = Bound {
                    text,
                    origins,
                    wrap: self.code && wraps(*frag, taken),
                };
                let mut b = b;
                b.insert(name.clone(), Bind::One(Rc::new(bound)));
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
                    // Without a separator, rustc rejects a repetition that can match no
                    // tokens. With one, an iteration may be empty: the separator gives the
                    // progress.
                    if q == pos && sep.is_none() {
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
/// `unsure` if the fragment may start at `pos` but its end cannot be found as rustc finds it.
fn fragment_len(frag: Frag, toks: &[Tt], pos: usize, unsure: &Cell<bool>) -> Option<usize> {
    let tok = toks.get(pos);
    let leaf_kind = |t: Option<&Tt>| match t {
        Some(Tt::Leaf { kind, .. }) => Some(*kind),
        _ => None,
    };
    match frag {
        Frag::Tt => tok.map(|_| 1),
        Frag::Block => tok?.group('{').map(|_| 1),
        Frag::Ident => word(tok?).then_some(1),
        Frag::Lifetime => (leaf_kind(tok)? == SyntaxKind::LIFETIME_IDENT).then_some(1),
        Frag::Literal => {
            if literal(tok?) {
                Some(1)
            } else if tok?.is("-") && toks.get(pos + 1).is_some_and(literal) {
                Some(2)
            } else {
                None
            }
        }
        Frag::Vis => {
            // rustc tries a fragment only where the next token may start it, so an empty
            // `vis` does not match at the end of the call or of a group. Any other token that
            // may follow a `vis` in a matcher also may start one.
            tok?;
            if !tok.is_some_and(|t| t.is("pub")) {
                return Some(0);
            }
            // `pub(crate)`, `pub(self)`, `pub(super)` and `pub(in path)`. rustc reads any other
            // group, such as the `(crate::A)` of a tuple struct field, as not part of it.
            let restricted =
                toks.get(pos + 1)
                    .and_then(|t| t.group('('))
                    .is_some_and(|g| match g {
                        [t] => ["crate", "self", "super"].iter().any(|s| t.is(s)),
                        [t, _, ..] => t.is("in"),
                        [] => false,
                    });
            Some(if restricted { 2 } else { 1 })
        }
        Frag::Meta => meta_len(toks, pos, unsure),
        Frag::Ty | Frag::Path | Frag::Expr | Frag::Stmt | Frag::Pat | Frag::PatParam => {
            if cannot_begin(frag, tok?) {
                return None;
            }
            let mut r = Reader {
                toks,
                i: pos,
                split: false,
                depth: 0,
            };
            let read = match frag {
                Frag::Ty => r.ty(true),
                Frag::Path => r.path(Style::Type),
                Frag::Expr => r.expr(false),
                Frag::Stmt => r.stmt(),
                Frag::Pat => r.pat(false),
                _ => r.pat(true),
            };
            if read.is_some() && r.i > pos && r.ends(frag) {
                Some(r.i - pos)
            } else {
                unsure.set(true);
                None
            }
        }
    }
}

/// How many token trees a `meta` fragment takes at `pos`, as rustc reads an attribute: a
/// path of names joined by `::`, then a delimited group, or `=` and an expression, or
/// nothing. `None` if it does not start there; sets `unsure` where the end is not certain:
/// at `unsafe(..)`, or an expression that the reader cannot end.
fn meta_len(toks: &[Tt], pos: usize, unsure: &Cell<bool>) -> Option<usize> {
    let mut i = pos;
    // rustc starts a `meta` at `::` or a word.
    let first = toks.get(i)?;
    if !(word(first) || first.is("::")) {
        return None;
    }
    if first.is("unsafe") {
        unsure.set(true);
        return None;
    }
    if first.is("::") {
        i += 1;
    }
    loop {
        // A segment that is no word does not parse, which fails the call in rustc.
        if !toks.get(i).is_some_and(word) {
            unsure.set(true);
            return None;
        }
        i += 1;
        if !toks.get(i).is_some_and(|t| t.is("::")) {
            break;
        }
        i += 1;
    }
    match toks.get(i) {
        Some(Tt::Group { .. }) => Some(i + 1 - pos),
        Some(t) if t.is("=") => match fragment_len(Frag::Expr, toks, i + 1, unsure) {
            Some(len) => Some(i + 1 + len - pos),
            None => {
                unsure.set(true);
                None
            }
        },
        _ => Some(i - pos),
    }
}

/// Whether rustc never starts the fragment at `t`, so that the rule does not match there. It
/// checks this before it parses a fragment; a fragment that starts and then fails to parse is
/// an error, not a reason to try the next rule. A token missing here is not proof that the
/// fragment can start with it: the reader then decides, or gives up.
fn cannot_begin(frag: Frag, t: &Tt) -> bool {
    let Tt::Leaf { text, .. } = t else {
        // Any group starts an expression or a statement; `(` and `[` start a type or a
        // pattern too, and `{` neither.
        return t.group('{').is_some() && !matches!(frag, Frag::Expr | Frag::Stmt);
    };
    if literal(t) {
        return matches!(frag, Frag::Ty | Frag::Path);
    }
    let s = text.as_str();
    // Punctuation that starts no fragment. `<-` is one token, which rustc splits only where
    // generic arguments open, as in `Foo<-1>`.
    const PUNCT: &[&str] = &[
        ",", ";", "=>", "=", "+", "/", "%", "^", "==", "!=", "<=", ">", ">=", ">>", ".", "@", ":",
        "+=", "-=", "*=", "/=", "%=", "^=", "&=", "|=", "<<=", ">>=", "->", "<-",
    ];
    // Reserved words that start no expression and no type, in every edition.
    const WORDS: &[&str] = &[
        "as", "struct", "enum", "trait", "type", "mod", "use", "pub", "where", "in", "else",
        "abstract", "final", "override", "priv", "unsized", "virtual", "macro",
    ];
    let word = word(t);
    match frag {
        Frag::Expr => {
            PUNCT.contains(&s)
                || WORDS.contains(&s)
                || ["?", "extern", "fn", "impl", "ref", "mut", "let"].contains(&s)
        }
        Frag::Ty => {
            PUNCT.contains(&s)
                || WORDS.contains(&s)
                || [
                    "-", "|", "||", "..", "..=", "...", "#", "let", "ref", "mut", "move", "return",
                    "break", "continue", "if", "match", "loop", "while", "const", "static",
                ]
                .contains(&s)
        }
        // A path starts with `::` or a word; a keyword other than `self`, `super`, `crate`
        // and `Self` starts one and then fails.
        Frag::Path => !word && s != "::",
        // Every word starts a pattern.
        Frag::Pat | Frag::PatParam => {
            !word
                && !["_", "&", "&&", "-", "..", "...", "::", "<", "<<"].contains(&s)
                && !(frag == Frag::Pat && s == "|")
        }
        // A statement starts with anything but the end of its group.
        _ => false,
    }
}

fn doc_comment(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::OUTER_DOC_COMMENT | SyntaxKind::INNER_DOC_COMMENT
    )
}

/// The tokens of a call with each doc comment made into the attribute that rustc matches it
/// as: `/// x` is `#[doc = r" x"]`, two token trees, and `//! x` is `#![doc = r" x"]`, three.
/// They are written as the comment, so that an item passed through keeps its hashes.
fn desugar_docs(toks: Vec<Tt>) -> Vec<Tt> {
    let mut out = Vec::with_capacity(toks.len());
    for t in toks {
        match t {
            Tt::Leaf {
                text,
                kind,
                space,
                at,
                ..
            } if doc_comment(kind) => {
                let body = if let Some(line) = text.strip_prefix("//") {
                    &line[1..]
                } else {
                    text.get(3..text.len().saturating_sub(2)).unwrap_or("")
                };
                // A raw string, with more `#` than any that follow a `"` in the text.
                let mut hashes = 0;
                for (i, _) in body.match_indices('"') {
                    let run = body[i + 1..].chars().take_while(|&c| c == '#').count();
                    hashes = hashes.max(run + 1);
                }
                let hashes = "#".repeat(hashes);
                let hidden = || Some(Rc::from(""));
                let leaf = |text: &str, kind, shown| Tt::Leaf {
                    text: text.to_string(),
                    kind,
                    space: false,
                    shown,
                    at,
                };
                out.push(leaf("#", SyntaxKind::POUND, Some(Rc::from(text.as_str()))));
                if kind == SyntaxKind::INNER_DOC_COMMENT {
                    out.push(leaf("!", SyntaxKind::BANG, hidden()));
                }
                out.push(Tt::Group {
                    open: '[',
                    inner: vec![
                        leaf("doc", SyntaxKind::IDENT, None),
                        leaf("=", SyntaxKind::EQ, None),
                        leaf(
                            &format!("r{hashes}\"{body}\"{hashes}"),
                            SyntaxKind::STRING,
                            None,
                        ),
                    ],
                    space,
                    shown: hidden(),
                    at,
                });
            }
            Tt::Group {
                open,
                inner,
                space,
                shown,
                at,
            } => out.push(Tt::Group {
                open,
                inner: desugar_docs(inner),
                space,
                shown,
                at,
            }),
            leaf => out.push(leaf),
        }
    }
    out
}

/// Whether a token is lexed one way before edition 2021 and another from it: a C string
/// `c"s"` is the name `c` and a string before, a raw lifetime `'r#a` is `'r`, `#` and `a`,
/// and `k#fn` is `k`, `#` and `fn`.
fn edition_lexed(toks: &[Tt]) -> bool {
    toks.iter().any(|t| match t {
        Tt::Leaf { kind, text, .. } => {
            *kind == SyntaxKind::C_STRING || text.starts_with("'r#") || text.starts_with("k#")
        }
        Tt::Group { inner, .. } => edition_lexed(inner),
    })
}

fn literal(t: &Tt) -> bool {
    matches!(t, Tt::Leaf { kind, .. }
        if kind.is_literal() || matches!(kind, SyntaxKind::TRUE_KW | SyntaxKind::FALSE_KW))
}

/// A name in every edition. A word that only some editions reserve, such as `async`, `dyn`,
/// `try` or `gen`, is not one, since this module does not know the edition.
fn name(t: &Tt) -> bool {
    matches!(t, Tt::Leaf { kind: SyntaxKind::IDENT, text, .. } if text != "gen")
}

/// A segment of a path: a name, `self`, `Self`, `super` or `crate`.
fn segment(t: &Tt) -> bool {
    name(t) || ["self", "Self", "super", "crate"].iter().any(|s| t.is(s))
}

fn lifetime(t: &Tt) -> bool {
    matches!(
        t,
        Tt::Leaf {
            kind: SyntaxKind::LIFETIME_IDENT,
            ..
        }
    )
}

/// The binary operators, after which an operand follows.
fn binary(t: &Tt) -> bool {
    t.text().is_some_and(|s| {
        matches!(
            s,
            "+" | "-"
                | "*"
                | "/"
                | "%"
                | "^"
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
        )
    })
}

/// The assignment operators, which bind more loosely than a range.
fn assignment(t: &Tt) -> bool {
    t.text().is_some_and(|s| {
        matches!(
            s,
            "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "^=" | "&=" | "|=" | "<<=" | ">>="
        )
    })
}

/// How the generic arguments of a path segment are written: right after the name in a type,
/// after `::` in an expression or a pattern.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Type,
    Expr,
}

/// How deep the reader may nest types, expressions and patterns within one fragment before it
/// gives up, so that its recursion stays well within the stack of the matcher.
const MAX_READ_DEPTH: u32 = 256;

/// Reads a `ty`, `path`, `expr`, `stmt`, `pat` or `pat_param` fragment as rustc parses it, over
/// the part of the grammar where each token tells for certain whether the fragment goes on.
/// Delimited groups are taken whole: what they hold does not move the end of a fragment. Each
/// method returns `None` where the reader cannot tell, such as at a keyword that starts a
/// construct it does not read, or at a `|` after a pattern, which ends it in edition 2018 and
/// not in 2021. The caller then gives up the whole expansion: a guessed end can select a rule
/// that rustc does not select, and that generates items that do not exist.
///
/// The reader only takes a token that rustc also takes, and stops only before a token at
/// which rustc stops too (see [`Reader::ends`]). Code that rustc rejects is not considered:
/// once rustc starts to parse a fragment, a parse error fails the whole call, so in code that
/// compiles every fragment rustc starts parses.
struct Reader<'a> {
    toks: &'a [Tt],
    i: usize,
    /// The second `>` of a `>>` that closed two lists of generic arguments comes next.
    split: bool,
    depth: u32,
}

impl<'a> Reader<'a> {
    fn peek(&self, k: usize) -> Option<&'a Tt> {
        if self.split {
            None
        } else {
            self.toks.get(self.i + k)
        }
    }

    fn is(&self, s: &str) -> bool {
        if self.split {
            s == ">"
        } else {
            self.peek(0).is_some_and(|t| t.is(s))
        }
    }

    fn is_at(&self, k: usize, s: &str) -> bool {
        self.peek(k).is_some_and(|t| t.is(s))
    }

    fn group(&self, k: usize, open: char) -> bool {
        self.peek(k).is_some_and(|t| t.group(open).is_some())
    }

    fn eat(&mut self, s: &str) -> bool {
        let found = !self.split && self.is(s);
        if found {
            self.i += 1;
        }
        found
    }

    /// Takes one more token if `ok` holds for it.
    fn eat_if(&mut self, ok: impl Fn(&Tt) -> bool) -> bool {
        let found = self.peek(0).is_some_and(ok);
        if found {
            self.i += 1;
        }
        found
    }

    fn deeper(&mut self, f: impl FnOnce(&mut Self) -> Option<()>) -> Option<()> {
        if self.depth >= MAX_READ_DEPTH {
            return None;
        }
        self.depth += 1;
        let out = f(self);
        self.depth -= 1;
        out
    }

    /// Whether the fragment ends here for certain: rustc cannot go on with the next token. A
    /// name or a literal cannot follow a complete fragment of any kind, as in `m!(a b)`.
    fn ends(&self, frag: Frag) -> bool {
        if self.split {
            return false;
        }
        let Some(t) = self.toks.get(self.i) else {
            return true;
        };
        if name(t) || literal(t) {
            return true;
        }
        let any = |ss: &[&str]| ss.iter().any(|s| t.is(s));
        match frag {
            // An operator cannot go on with a type, nor `+` with a path. A `<` that could open
            // generic arguments was taken by the type, as rustc takes it.
            Frag::Ty | Frag::Path => {
                t.group('{').is_some()
                    || t.group('[').is_some()
                    || any(&[
                        ",", ";", "=>", "=", "|", ":", ">", ">>", "as", "where", "-", "*", "/",
                        "%", "^", "&", "&&", "||", "==", "!=", "<", "<<", ".", "..", "..=", "@",
                        "#",
                    ])
                    || (frag == Frag::Path && t.is("+"))
            }
            Frag::Pat => any(&[",", "=>", "=", "if", "in", ":"]),
            Frag::PatParam => any(&[",", "=>", "=", "if", "in", ":", "|"]),
            _ => any(&[",", ";", "=>"]),
        }
    }

    /// Closes a list of generic arguments, with a `>` or with the first half of a `>>`.
    fn close(&mut self) -> Option<()> {
        if self.split {
            self.split = false;
        } else if self.eat(">") {
        } else if self.eat(">>") {
            self.split = true;
        } else {
            return None;
        }
        Some(())
    }

    fn path(&mut self, style: Style) -> Option<()> {
        self.eat("::");
        self.segments(style)
    }

    /// The segments of a path, from its first name.
    fn segments(&mut self, style: Style) -> Option<()> {
        loop {
            if !self.eat_if(segment) {
                return None;
            }
            if style == Style::Type {
                if self.is("<<") {
                    // Generic arguments that start with a qualified path.
                    return None;
                } else if self.is("<") || self.is("<-") {
                    self.generic_args()?;
                } else if self.group(0, '(') {
                    // `Fn(A, B) -> C`.
                    self.i += 1;
                    if self.eat("->") {
                        self.ty(false)?;
                    }
                }
            }
            if self.is("::") && (self.is_at(1, "<") || self.is_at(1, "<-")) {
                self.i += 1;
                self.generic_args()?;
            }
            if !(self.is("::") && self.peek(1).is_some_and(segment)) {
                return Some(());
            }
            self.i += 1;
        }
    }

    fn generic_args(&mut self) -> Option<()> {
        self.deeper(|r| {
            // rustc splits a `<-` that opens generic arguments, as in `Foo<-1>`.
            if r.eat("<-") {
                if !r.eat_if(literal) {
                    return None;
                }
                if !r.eat(",") {
                    return r.close();
                }
            } else if !r.eat("<") {
                return None;
            }
            loop {
                if r.is(">") || r.is(">>") {
                    return r.close();
                }
                r.generic_arg()?;
                if !r.eat(",") {
                    return r.close();
                }
            }
        })
    }

    fn generic_arg(&mut self) -> Option<()> {
        let t = self.peek(0)?;
        if lifetime(t) || literal(t) || t.group('{').is_some() {
            self.i += 1;
            return Some(());
        }
        if t.is("-") && self.peek(1).is_some_and(literal) {
            self.i += 2;
            return Some(());
        }
        if name(t) && self.is_at(1, "=") {
            self.i += 2;
            return self.ty(true);
        }
        if name(t) && self.is_at(1, ":") {
            self.i += 2;
            return self.bounds(true);
        }
        self.ty(true)
    }

    /// A type. With `plus`, a path type takes `+` and more bounds, as a bare trait object.
    fn ty(&mut self, plus: bool) -> Option<()> {
        self.deeper(|r| {
            let t = r.peek(0)?;
            match t {
                Tt::Group {
                    open: '(' | '[', ..
                } => r.i += 1,
                Tt::Group { .. } => return None,
                _ if t.is("_") || t.is("!") => r.i += 1,
                _ if t.is("&") || t.is("&&") => {
                    r.i += 1;
                    r.eat_if(lifetime);
                    r.eat("mut");
                    return r.ty(false);
                }
                _ if t.is("*") => {
                    r.i += 1;
                    if !(r.eat("const") || r.eat("mut")) {
                        return None;
                    }
                    return r.ty(false);
                }
                _ if t.is("<") => r.qualified(Style::Type)?,
                _ if t.is("dyn") || t.is("impl") => {
                    r.i += 1;
                    return r.bounds(plus);
                }
                _ if t.is("for") => {
                    // `for<'a> fn(&'a u8)` or `for<'a> Fn(&'a u8)`.
                    r.i += 1;
                    r.generic_args()?;
                    return if r.is("fn") || r.is("unsafe") || r.is("extern") {
                        r.ty(plus)
                    } else {
                        r.bounds(plus)
                    };
                }
                _ if t.is("fn") || t.is("unsafe") || t.is("extern") => {
                    r.eat("unsafe");
                    if r.eat("extern") {
                        r.eat_if(|t| {
                            matches!(
                                t,
                                Tt::Leaf {
                                    kind: SyntaxKind::STRING,
                                    ..
                                }
                            )
                        });
                    }
                    if !(r.eat("fn") && r.group(0, '(')) {
                        return None;
                    }
                    r.i += 1;
                    if r.eat("->") {
                        return r.ty(false);
                    }
                }
                _ if segment(t) || t.is("::") => {
                    r.path(Style::Type)?;
                    if r.is("!") && r.peek(1).is_some_and(|g| matches!(g, Tt::Group { .. })) {
                        r.i += 2;
                    } else if plus && r.eat("+") {
                        return r.bounds(true);
                    }
                }
                _ => return None,
            }
            Some(())
        })
    }

    /// A qualified path, `<T as Tr>::Out` or `<T>::f`.
    fn qualified(&mut self, style: Style) -> Option<()> {
        if !self.eat("<") {
            return None;
        }
        self.ty(true)?;
        if self.eat("as") {
            self.path(Style::Type)?;
        }
        self.close()?;
        if !self.eat("::") {
            return None;
        }
        self.segments(style)
    }

    /// Bounds after `dyn` or `impl`, or after `:` in generic arguments.
    fn bounds(&mut self, plus: bool) -> Option<()> {
        loop {
            if !self.eat_if(lifetime) {
                self.eat("?");
                if self.eat("for") {
                    self.generic_args()?;
                }
                self.path(Style::Type)?;
            }
            if !self.is("+") {
                return Some(());
            }
            if !plus {
                // rustc rejects `&dyn A + B`.
                return None;
            }
            self.i += 1;
        }
    }

    /// An expression. With `no_struct`, as in the condition of an `if` or the scrutinee of a
    /// `match`, a path followed by `{` ends before the `{`.
    fn expr(&mut self, no_struct: bool) -> Option<()> {
        self.deeper(|r| {
            // A range was read. rustc ends the operator loop of the level it parses a range
            // on, so whether an assignment or another range after it goes on depends on the
            // nesting of operators, which the reader does not follow.
            let mut ranged = false;
            loop {
                if r.is("..") || r.is("..=") {
                    r.i += 1;
                    ranged = true;
                    if r.at_stop() {
                        return Some(());
                    }
                }
                r.operand(no_struct)?;
                // A `<` after the type is an operator, as in `x as Vec<u8> < y`: a `<` that
                // can open generic arguments of the type's last segment, as in
                // `x as u8 < y`, was taken by the type, as rustc takes it.
                while r.eat("as") {
                    r.ty(false)?;
                }
                let Some(t) = r.peek(0) else {
                    return Some(());
                };
                let range = t.is("..") || t.is("..=");
                if ranged && (range || assignment(t)) {
                    return None;
                }
                if binary(t) {
                    r.i += 1;
                } else if !range {
                    // An infix range is read at the top of the loop, as a prefix one.
                    return Some(());
                }
            }
        })
    }

    /// At the end of the tokens, or at a `,`, `;` or `=>`, which no operand starts with.
    fn at_stop(&self) -> bool {
        !self.split
            && self
                .peek(0)
                .is_none_or(|t| [",", ";", "=>"].iter().any(|s| t.is(s)))
    }

    /// An operand: prefix operators, a primary expression and its postfix operators. A
    /// closure without a return type is a prefix here: its body is the rest of the expression,
    /// so it ends where the expression ends.
    fn operand(&mut self, no_struct: bool) -> Option<()> {
        loop {
            let t = self.peek(0)?;
            if t.is("-") || t.is("!") || t.is("*") {
                self.i += 1;
            } else if t.is("&") || t.is("&&") {
                self.i += 1;
                // `&raw const x` and `&raw mut x`, where `raw` is a keyword only before
                // `const` or `mut`.
                if self.is("raw") && (self.is_at(1, "const") || self.is_at(1, "mut")) {
                    self.i += 2;
                } else {
                    self.eat("mut");
                }
            } else if t.is("move") && (self.is_at(1, "|") || self.is_at(1, "||")) {
                self.i += 1;
            } else if t.is("|") || t.is("||") {
                self.i += 1;
                if t.is("|") {
                    self.closure_params()?;
                }
                if self.eat("->") {
                    // With a return type, the body is a block.
                    self.ty(true)?;
                    if !self.group(0, '{') {
                        return None;
                    }
                    self.i += 1;
                    return Some(());
                }
            } else {
                break;
            }
        }
        let t = self.peek(0)?;
        match t {
            Tt::Group { .. } => self.i += 1,
            _ if literal(t) => self.i += 1,
            _ if segment(t) || t.is("::") => {
                self.path(Style::Expr)?;
                if self.is("!") && self.peek(1).is_some_and(|g| matches!(g, Tt::Group { .. })) {
                    self.i += 2;
                } else if !no_struct && self.group(0, '{') {
                    self.i += 1;
                }
            }
            _ if t.is("<") => self.qualified(Style::Expr)?,
            _ if (t.is("unsafe") || t.is("loop")) && self.group(1, '{') => self.i += 2,
            _ if t.is("if") => self.if_expr()?,
            _ if t.is("match") => {
                self.i += 1;
                self.expr(true)?;
                if !self.group(0, '{') {
                    return None;
                }
                self.i += 1;
            }
            _ => return None,
        }
        loop {
            let Some(t) = self.peek(0) else {
                return Some(());
            };
            if t.group('(').is_some() || t.group('[').is_some() || t.is("?") {
                self.i += 1;
            } else if t.is(".") {
                let field = self.peek(1)?;
                if name(field) {
                    self.i += 2;
                    if self.is("::") && (self.is_at(1, "<") || self.is_at(1, "<-")) {
                        self.i += 1;
                        self.generic_args()?;
                    }
                } else if field.is("await")
                    || matches!(
                        field,
                        Tt::Leaf {
                            kind: SyntaxKind::INT_NUMBER | SyntaxKind::FLOAT_NUMBER,
                            ..
                        }
                    )
                {
                    self.i += 2;
                } else {
                    return None;
                }
            } else {
                return Some(());
            }
        }
    }

    /// `if cond { .. }`, with `else if` and `else` parts.
    fn if_expr(&mut self) -> Option<()> {
        loop {
            self.i += 1;
            if self.is("let") {
                return None;
            }
            self.expr(true)?;
            if !self.group(0, '{') {
                return None;
            }
            self.i += 1;
            if !self.eat("else") {
                return Some(());
            }
            if !self.is("if") {
                if !self.group(0, '{') {
                    return None;
                }
                self.i += 1;
                return Some(());
            }
        }
    }

    /// The parameters of a closure, after its first `|` and through its last.
    fn closure_params(&mut self) -> Option<()> {
        loop {
            if self.eat("|") {
                return Some(());
            }
            self.pat_single()?;
            if self.eat(":") {
                self.ty(true)?;
            }
            if self.eat("|") {
                return Some(());
            }
            if !self.eat(",") {
                return None;
            }
        }
    }

    /// A `pat`, or with `param` a `pat_param`, which ends at a `|`.
    fn pat(&mut self, param: bool) -> Option<()> {
        self.pat_single()?;
        // In edition 2021 a `pat` takes `A | B`, in 2018 it ends at the `|`.
        if !param && self.is("|") {
            return None;
        }
        Some(())
    }

    /// A pattern without alternatives at its top.
    fn pat_single(&mut self) -> Option<()> {
        self.deeper(|r| {
            let t = r.peek(0)?;
            match t {
                Tt::Group {
                    open: '(' | '[', ..
                } => r.i += 1,
                Tt::Group { .. } => return None,
                _ if t.is("_") => r.i += 1,
                _ if t.is("&") || t.is("&&") => {
                    r.i += 1;
                    r.eat("mut");
                    return r.pat_single();
                }
                _ if t.is("ref") || t.is("mut") => {
                    r.i += 1;
                    if t.is("ref") {
                        r.eat("mut");
                    }
                    if !r.eat_if(name) {
                        return None;
                    }
                    if r.eat("@") {
                        return r.pat_single();
                    }
                }
                _ if literal(t) => r.i += 1,
                _ if t.is("-") && r.peek(1).is_some_and(literal) => r.i += 2,
                _ if segment(t) || t.is("::") || t.is("<") => {
                    let start = r.i;
                    if t.is("<") {
                        r.qualified(Style::Expr)?;
                    } else {
                        r.path(Style::Expr)?;
                    }
                    if r.group(0, '(') || r.group(0, '{') {
                        r.i += 1;
                    } else if r.is("!") && r.peek(1).is_some_and(|g| matches!(g, Tt::Group { .. }))
                    {
                        r.i += 2;
                    } else if r.i == start + 1 && name(t) && r.eat("@") {
                        return r.pat_single();
                    }
                }
                _ => return None,
            }
            // A range pattern, which this module does not read.
            if r.is("..") || r.is("..=") || r.is("...") {
                return None;
            }
            Some(())
        })
    }

    /// A statement: a `let`, or an expression that starts with a name, a literal, a prefix
    /// operator, `(` or `[`. A statement that starts with a block, a keyword, an item, an
    /// attribute, a struct literal or a braced macro call ends where rustc ends statements,
    /// which this module does not follow.
    fn stmt(&mut self) -> Option<()> {
        let t = self.peek(0)?;
        if t.is("let") {
            self.i += 1;
            self.pat_single()?;
            if self.eat(":") {
                self.ty(true)?;
            }
            if self.eat("=") {
                self.expr(false)?;
                if self.eat("else") {
                    if !self.group(0, '{') {
                        return None;
                    }
                    self.i += 1;
                }
            }
            return Some(());
        }
        match t {
            Tt::Group {
                open: '(' | '[', ..
            } => {}
            Tt::Group { .. } => return None,
            _ if literal(t) || ["-", "!", "*", "&", "&&"].iter().any(|s| t.is(s)) => {}
            _ if segment(t) || t.is("::") => {
                let mut r = Reader {
                    toks: self.toks,
                    i: self.i,
                    split: false,
                    depth: self.depth,
                };
                r.path(Style::Expr)?;
                if r.group(0, '{') || (r.is("!") && r.group(1, '{')) {
                    return None;
                }
            }
            _ => return None,
        }
        self.expr(false)
    }
}

/// A name, raw (`r#type`) or not, or a keyword, as the lexer reads it. rustc reads names by
/// the Unicode classes XID_Start and XID_Continue, so a name such as `℘` or `a·b` is not
/// alphanumeric.
fn word(t: &Tt) -> bool {
    matches!(t, Tt::Leaf { kind, .. }
        if *kind == SyntaxKind::IDENT || kind.is_keyword(crate::outline::EDITION))
}

/// A name as rustc compares it: `r#x` is the name `x`.
pub(crate) fn bare(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

/// The text of an expansion while [`transcribe`] writes it.
struct Expansion {
    text: String,
    after_last: Gap,
    /// The offset in `text` of each token of a binding, with its offset in the call and its
    /// length.
    origins: Vec<(u32, u32, u32)>,
}

/// What comes in the call after the last token of the text.
enum Gap {
    /// The token is not the last one of a binding, or no space comes after it.
    Tight,
    /// The token is the last one of a binding and a space comes after it. The space is
    /// written only before another binding, so that the tokens of a `$($t)*` keep the layout
    /// of the call. Before a token of the transcriber it would put the layout of the call
    /// into the signature of an item: `fn $n()` would be `fn a ()` for `m!(a => 1)`.
    Space,
}

impl Expansion {
    /// The text, to append a token of the transcriber to it.
    fn own(&mut self) -> &mut String {
        self.after_last = Gap::Tight;
        &mut self.text
    }

    /// Appends the text of a binding.
    fn bound(&mut self, b: &Bound) {
        if matches!(self.after_last, Gap::Space) {
            self.text.push(' ');
        }
        let (tokens, after_last) = match b.text.strip_suffix(' ') {
            Some(tokens) => (tokens, Gap::Space),
            None => (b.text.as_str(), Gap::Tight),
        };
        if b.wrap {
            emit(&mut self.text, "(");
        }
        emit(&mut self.text, tokens);
        let start = (self.text.len() - tokens.len()) as u32;
        self.origins.extend(
            b.origins
                .iter()
                .map(|&(off, at, len)| (start + off, at, len)),
        );
        if b.wrap {
            self.text.push(')');
        }
        self.after_last = after_last;
    }
}

/// Writes the transcriber with the bindings substituted.
fn transcribe(tts: &[Tt], b: &Binds, out: &mut Expansion) -> Option<()> {
    let space = |out: &mut Expansion, t: &Tt| {
        if t.space() {
            out.own().push(' ');
        }
    };
    let mut i = 0;
    while i < tts.len() {
        let t = &tts[i];
        if !t.is("$") {
            match t {
                Tt::Group { open, inner, .. } => {
                    out.own().push(*open);
                    transcribe(inner, b, out)?;
                    out.own().push(close_of(*open));
                    space(out, t);
                }
                leaf => leaf.write(out.own()),
            }
            i += 1;
            continue;
        }
        match tts.get(i + 1) {
            Some(var @ Tt::Leaf { text: name, .. }) => {
                match (name.as_str(), b.get(bare(name))) {
                    ("crate", _) => emit(out.own(), "crate"),
                    (_, Some(Bind::One(bound))) => out.bound(bound),
                    (_, Some(Bind::Many(_) | Bind::Seq(_))) => return None,
                    (_, None) => {
                        let out = out.own();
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
                        let out = out.own();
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
                out.own().push('$');
                i += 1;
            }
        }
    }
    Some(())
}

fn transcriber_names(tts: &[Tt], out: &mut Vec<String>) {
    for (i, t) in tts.iter().enumerate() {
        match t {
            Tt::Leaf { text, .. } if i > 0 && tts[i - 1].is("$") => {
                out.push(bare(text).to_string());
            }
            Tt::Group { inner, .. } => transcriber_names(inner, out),
            Tt::Leaf { .. } => {}
        }
    }
}

/// A matcher as rustc checks it when it reads a definition: every fragment specifier, as
/// opposed to [`Pat`], which holds only those the expander matches.
enum Shape {
    Tok(Tt),
    Var(String),
    Seq {
        inner: Vec<Shape>,
        sep: Option<Tt>,
        op: char,
    },
    Delim(char, Vec<Shape>),
}

/// One element of the FIRST and LAST sets of rustc's follow-set check: a token, an opening
/// or closing delimiter, or a fragment of the given kind.
#[derive(Clone)]
enum Elem {
    Tok(Tt),
    Open(char),
    Close,
    Var(String),
}

/// A set of [`Elem`], and whether the sequence it belongs to may be empty.
#[derive(Clone)]
struct ElemSet {
    elems: Vec<Elem>,
    maybe_empty: bool,
}

impl ElemSet {
    fn empty() -> ElemSet {
        ElemSet {
            elems: Vec::new(),
            maybe_empty: true,
        }
    }

    fn add_all(&mut self, other: &ElemSet) {
        self.elems.extend(other.elems.iter().cloned());
        if !other.maybe_empty {
            self.maybe_empty = false;
        }
    }
}

const FRAGMENTS: &[&str] = &[
    "ident",
    "lifetime",
    "literal",
    "tt",
    "block",
    "vis",
    "ty",
    "path",
    "expr",
    "expr_2021",
    "stmt",
    "pat",
    "pat_param",
    "item",
    "meta",
];

/// Reads a matcher as rustc does when it checks a definition. `None` if rustc rejects it.
fn shape(tts: &[Tt], names: &mut Vec<String>) -> Option<Vec<Shape>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < tts.len() {
        let t = &tts[i];
        i += 1;
        match t {
            // A doc comment is a token here, which no restricted fragment allows after it.
            Tt::Leaf { text, .. } if text == "$" => match tts.get(i) {
                Some(Tt::Group {
                    open: '(', inner, ..
                }) => {
                    let inner = shape(inner, names)?;
                    let (sep, op, used) = repetition_tail(&tts[i + 1..])?;
                    let sep = sep.map(|_| tts[i + 1].clone());
                    i += 1 + used;
                    // "repetition matches empty token tree"; rustc does not count a doc
                    // comment there.
                    if sep.is_none()
                        && inner.iter().all(|s| match s {
                            Shape::Var(k) => k == "vis",
                            Shape::Seq { op, .. } => *op != '+',
                            Shape::Tok(Tt::Leaf { kind, .. }) => doc_comment(*kind),
                            _ => false,
                        })
                    {
                        return None;
                    }
                    out.push(Shape::Seq { inner, sep, op });
                }
                Some(Tt::Group { .. }) => return None,
                // `$crate` is a token, even before a `:`.
                Some(n) if n.is("crate") => {
                    out.push(Shape::Tok(Tt::Leaf {
                        text: "$crate".to_string(),
                        kind: SyntaxKind::IDENT,
                        space: false,
                        shown: None,
                        at: 0,
                    }));
                    i += 1;
                }
                Some(n @ Tt::Leaf { text: name, .. }) if word(n) || n.is("_") => {
                    // "missing fragment specifier"
                    if !tts.get(i + 1).is_some_and(|t| t.is(":")) {
                        return None;
                    }
                    let kind = tts.get(i + 2).and_then(Tt::text)?;
                    // `$x:r#ident` is read as `ident`.
                    let kind = bare(kind);
                    // "invalid fragment specifier"
                    if !FRAGMENTS.contains(&kind) {
                        return None;
                    }
                    // "duplicate matcher binding"
                    let name = bare(name).to_string();
                    if names.contains(&name) {
                        return None;
                    }
                    names.push(name);
                    out.push(Shape::Var(kind.to_string()));
                    i += 3;
                }
                // A `$` at the end of its group is a token.
                None => out.push(Shape::Tok(t.clone())),
                // "unexpected token: $", "expected identifier"
                Some(_) => return None,
            },
            Tt::Leaf { .. } => out.push(Shape::Tok(t.clone())),
            Tt::Group { open, inner, .. } => out.push(Shape::Delim(*open, shape(inner, names)?)),
        }
    }
    Some(out)
}

/// The FIRST set of a matcher sequence, as rustc computes it.
fn first(shapes: &[Shape]) -> ElemSet {
    let mut set = ElemSet::empty();
    for s in shapes {
        match s {
            Shape::Tok(t) => {
                set.elems.push(Elem::Tok(t.clone()));
                set.maybe_empty = false;
                return set;
            }
            Shape::Var(k) => {
                set.elems.push(Elem::Var(k.clone()));
                set.maybe_empty = false;
                return set;
            }
            Shape::Delim(open, _) => {
                set.elems.push(Elem::Open(*open));
                set.maybe_empty = false;
                return set;
            }
            Shape::Seq { inner, sep, op } => {
                let sub = first(inner);
                if let Some(sep) = sep
                    && sub.maybe_empty
                {
                    set.elems.push(Elem::Tok(sep.clone()));
                }
                if sub.maybe_empty || *op != '+' {
                    set.elems.extend(sub.elems);
                } else {
                    set.add_all(&sub);
                    return set;
                }
            }
        }
    }
    set
}

/// Whether rustc allows `next` after a fragment of kind `kind` (`is_in_follow`). `pat` takes
/// the follow set of editions 2021 and 2024, which do not allow `|`: the edition is unknown.
fn in_follow(next: &Elem, kind: &str) -> bool {
    let tok = match next {
        Elem::Close => return true,
        Elem::Tok(t) => Some(t),
        _ => None,
    };
    let is = |ss: &[&str]| tok.is_some_and(|t| ss.iter().any(|s| t.is(s)));
    match kind {
        "item" | "block" | "ident" | "literal" | "meta" | "lifetime" | "tt" => true,
        "stmt" | "expr" | "expr_2021" => is(&["=>", ",", ";"]),
        "pat_param" => is(&["=>", ",", "=", "|", "if", "in"]),
        "pat" => is(&["=>", ",", "=", "if", "in"]),
        "path" | "ty" => {
            matches!(next, Elem::Open('{' | '['))
                || matches!(next, Elem::Var(k) if k == "block")
                || is(&[",", "=>", ":", "=", ">", ">>", ";", "|", "as", "where"])
        }
        "vis" => match next {
            Elem::Var(k) => ["ident", "ty", "path"].contains(&k.as_str()),
            Elem::Open(c) => *c != '{',
            Elem::Close => true,
            Elem::Tok(t) => {
                // A name other than `priv`, or a token that can start a type.
                ((word(t) || t.is("_")) && !t.is("priv"))
                    || t.is("$crate")
                    || lifetime(t)
                    || ["!", "*", "&", "&&", "?", "<", "<<", "::", ","]
                        .iter()
                        .any(|s| t.is(s))
            }
        },
        _ => true,
    }
}

/// rustc's follow-set check (`check_matcher_core`): whether every fragment in `shapes` is
/// followed only by tokens that rustc allows after it, given that `follow` comes after them.
/// Returns the LAST set, or `None` if rustc rejects the matcher.
fn check_follow(shapes: &[Shape], follow: &ElemSet) -> Option<ElemSet> {
    let mut last = ElemSet::empty();
    for (i, s) in shapes.iter().enumerate() {
        let suffix_first = || {
            let mut f = first(&shapes[i + 1..]);
            if f.maybe_empty {
                f.add_all(follow);
            }
            f
        };
        let next = match s {
            Shape::Tok(_) => {
                last = ElemSet {
                    elems: Vec::new(),
                    maybe_empty: false,
                };
                continue;
            }
            Shape::Var(k) => {
                if [
                    "item", "block", "ident", "literal", "meta", "lifetime", "tt",
                ]
                .contains(&k.as_str())
                {
                    last = ElemSet {
                        elems: Vec::new(),
                        maybe_empty: false,
                    };
                    continue;
                }
                last = ElemSet {
                    elems: vec![Elem::Var(k.clone())],
                    maybe_empty: false,
                };
                suffix_first()
            }
            Shape::Delim(_, inner) => {
                let close = ElemSet {
                    elems: vec![Elem::Close],
                    maybe_empty: false,
                };
                check_follow(inner, &close)?;
                last = ElemSet {
                    elems: Vec::new(),
                    maybe_empty: false,
                };
                continue;
            }
            Shape::Seq { inner, sep, .. } => {
                let mut my = suffix_first();
                if let Some(sep) = sep {
                    my.elems.push(Elem::Tok(sep.clone()));
                }
                let next = check_follow(inner, &my)?;
                if next.maybe_empty {
                    last.add_all(&next);
                } else {
                    last = next;
                }
                continue;
            }
        };
        for l in &last.elems {
            if let Elem::Var(k) = l
                && !next.elems.iter().all(|n| in_follow(n, k))
            {
                return None;
            }
        }
    }
    Some(last)
}

/// Whether rustc rejects a matcher when it reads the definition: an unknown or missing
/// fragment specifier, a binding named twice, a repetition without an operator, `?` with a
/// separator, a repetition that matches no tokens, or a fragment followed by a token outside
/// its follow set. Such a macro has no rules: no call of it expands. `names` gets the names
/// that the matcher binds.
fn rejected(matcher: &[Tt], names: &mut Vec<String>) -> bool {
    shape(matcher, names)
        .and_then(|shapes| check_follow(&shapes, &ElemSet::empty()))
        .is_none()
}

/// Whether rustc rejects a transcriber when it reads the definition: a repetition without an
/// operator, `?` with a separator, or a `$` before a token that is not a name or a `(`. That
/// includes `$$` and `${..}`, which are unstable in rustc 1.98 and which [`transcribe`] does
/// not know. A `$` at the end of its group is a token.
fn transcriber_rejected(tts: &[Tt]) -> bool {
    let mut i = 0;
    while i < tts.len() {
        let t = &tts[i];
        i += 1;
        match t {
            Tt::Group { inner, .. } => {
                if transcriber_rejected(inner) {
                    return true;
                }
            }
            Tt::Leaf { .. } if t.is("$") => match tts.get(i) {
                None => {}
                Some(Tt::Group {
                    open: '(', inner, ..
                }) => match repetition_tail(&tts[i + 1..]) {
                    Some((_, _, used)) if !transcriber_rejected(inner) => i += 1 + used,
                    _ => return true,
                },
                Some(n) if word(n) || n.is("_") => i += 1,
                Some(_) => return true,
            },
            Tt::Leaf { .. } => {}
        }
    }
    false
}

/// An expansion to read as code: its text, and for each token that comes from the call, its
/// offset in the text, its offset in the syntax tree of the call, and its length, in order.
#[derive(Clone, Debug, Default)]
pub struct Code {
    pub text: String,
    pub origins: Vec<(u32, u32, u32)>,
}

/// A `macro_rules!` definition: each rule's matcher, or `None` if it does not parse or holds a
/// token that the editions lex apart, and its transcriber.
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
            let mut names = Vec::new();
            if rejected(matcher, &mut names) || transcriber_rejected(&transcriber) {
                return None;
            }
            // rustc compares the names of metavariables in Unicode normal form C, which this
            // module does not compute: two names that differ may be one name if either is not
            // ASCII. The matcher then may bind a name twice, which rustc rejects, or the
            // transcriber may use a binding under its other form.
            transcriber_names(&transcriber, &mut names);
            if names.iter().any(|n| !n.is_ascii()) && names.iter().any(|n| *n != names[0]) {
                return None;
            }
            // The edition is unknown, so a matcher with a token that the editions lex apart
            // matches nothing for certain.
            let pats = if edition_lexed(matcher) {
                None
            } else {
                parse_matcher(matcher)
            };
            rules.push((pats, transcriber));
            i += 3;
            // rustc needs a `;` between rules, and allows one after the last.
            if tts.get(i).is_some_and(|t| t.is(";")) {
                i += 1;
            } else if i < tts.len() {
                return None;
            }
        }
        Some(MacroRules { rules })
    }

    /// The source text that a call expands to, given the call's argument token tree. Rules are
    /// tried in order, as `macro_rules!` does. `None` if no rule matches, or if a rule that
    /// comes first cannot be checked, or if a fragment's end is uncertain.
    pub fn expand(&self, args: &SyntaxNode) -> Option<String> {
        self.run(args, false).map(|e| e.text)
    }

    /// As [`MacroRules::expand`], as code to read in place of the call: each fragment that
    /// rustc keeps as one operand is in parentheses, and the tokens that come from the call
    /// keep their offsets in its tree.
    pub fn expand_code(&self, args: &SyntaxNode) -> Option<Code> {
        let e = self.run(args, true)?;
        Some(Code {
            text: e.text,
            origins: e.origins,
        })
    }

    fn run(&self, args: &SyntaxNode, code: bool) -> Option<Expansion> {
        // The matcher recurses at each step, so the whole step budget needs a large stack.
        // `outline::parse` runs on a thread whose stack holds it.
        let toks = desugar_docs(token_trees(args));
        let toks = toks.as_slice();
        // The edition is unknown.
        if edition_lexed(toks) {
            return None;
        }
        let n = toks.len();
        let m = Matcher {
            code,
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
                let mut out = Expansion {
                    text: String::new(),
                    after_last: Gap::Tight,
                    origins: Vec::new(),
                };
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
