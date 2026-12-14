//! Per-file outline: a pure function of a `.rs` file's bytes.

use std::{
    io,
    sync::atomic::{AtomicU64, Ordering},
};

use ra_ap_syntax::{
    AstNode, Edition, NodeOrToken, SourceFile, SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken,
    TextSize, WalkEvent,
    ast::{self, HasAttrs, HasModuleItem, HasName},
};

use crate::{
    codec::{Reader, Writer},
    expand::{MacroRules, bare},
    nesting::{MAX_NESTING, nesting, nesting_of},
};

const MAGIC: &[u8; 4] = b"NAOL";
const FORMAT: u8 = 5;

/// Every file is parsed with one fixed edition, because the edition is a crate-level fact that
/// the bytes of a blob do not carry. Edition 2021, since the parser reads stable code of 2024
/// the same: the two differ only in `gen`, a keyword from 2024 on (for blocks that are not
/// stable) and a name before, and in `#"`, which 2024 reserves. Parsed as 2024, an item that
/// 2021 code names `gen`, such as `mod gen` or `fn gen`, is lost.
pub const EDITION: Edition = Edition::Edition2021;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Fn,
    Struct,
    Enum,
    Union,
    Trait,
    Impl,
    Type,
    Const,
    Static,
    Mod,
    MacroRules,
    Macro,
    Use,
    /// A named field of a struct, union or enum variant. Only in [`Outline::defs`].
    Field,
    /// An enum variant. Only in [`Outline::defs`].
    Variant,
}

pub(crate) const KINDS: [Kind; 15] = [
    Kind::Fn,
    Kind::Struct,
    Kind::Enum,
    Kind::Union,
    Kind::Trait,
    Kind::Impl,
    Kind::Type,
    Kind::Const,
    Kind::Static,
    Kind::Mod,
    Kind::MacroRules,
    Kind::Macro,
    Kind::Use,
    Kind::Field,
    Kind::Variant,
];

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Fn => "fn",
            Kind::Struct => "struct",
            Kind::Enum => "enum",
            Kind::Union => "union",
            Kind::Trait => "trait",
            Kind::Impl => "impl",
            Kind::Type => "type",
            Kind::Const => "const",
            Kind::Static => "static",
            Kind::Mod => "mod",
            Kind::MacroRules => "macro_rules",
            Kind::Macro => "macro",
            Kind::Use => "use",
            Kind::Field => "field",
            Kind::Variant => "variant",
        }
    }

    pub(crate) fn from_u8(v: u8) -> io::Result<Kind> {
        KINDS
            .get(usize::from(v))
            .copied()
            .ok_or_else(|| crate::codec::invalid("unknown item kind"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub kind: Kind,
    pub name: String,
    /// Module-relative container path: inline modules, `Type` for an inherent impl,
    /// `<Type as Trait>` for a trait impl, and the trait name for trait items.
    pub container: Vec<String>,
    /// Byte span of the whole item, including its doc comments and attributes.
    pub start: u32,
    pub end: u32,
    /// 1-based line of the first token after the doc comments and attributes.
    pub line: u32,
    /// Item header without its body, whitespace-normalized.
    pub signature: String,
    /// First non-empty line of the outer doc comments.
    pub doc: String,
    /// Hash of the non-trivia tokens of the body: everything after the header. For `mod`,
    /// `impl` and `trait`, the tokens of the indexed child items are left out.
    pub body_hash: [u8; 16],
    /// Hash of the doc comments and attributes.
    pub attr_hash: [u8; 16],
    /// Defined by a call of a `macro_rules!` of the same file. The span and line are the
    /// call's. Not encoded: [`Outline::generated`] holds these items.
    pub generated: bool,
}

impl Item {
    /// `container::name`, with `::` between segments.
    pub fn qualified_name(&self) -> String {
        let mut s = self.container.join("::");
        if !s.is_empty() {
            s.push_str("::");
        }
        s.push_str(&self.name);
        s
    }
}

/// A definition that is not an outline item: a named field, an enum variant, or an item inside
/// a function body or another expression. `defs` finds these; `item-diff` does not list them,
/// because the hashes of the enclosing item already cover them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Def {
    pub kind: Kind,
    pub name: String,
    /// As for [`Item::container`]: the struct, enum or variant of a field or variant, and the
    /// enclosing function, const or static of an item inside its body.
    pub container: Vec<String>,
    /// 1-based line of the first token after the doc comments and attributes.
    pub line: u32,
    /// Header without a body, normalized like [`Item::signature`].
    pub signature: String,
}

impl Def {
    /// The definition as an item, with an empty span, doc line and hashes.
    pub fn to_item(&self) -> Item {
        Item {
            kind: self.kind,
            name: self.name.clone(),
            container: self.container.clone(),
            start: 0,
            end: 0,
            line: self.line,
            signature: self.signature.clone(),
            doc: String::new(),
            body_hash: [0; 16],
            attr_hash: [0; 16],
            generated: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModDecl {
    pub container: Vec<String>,
    pub name: String,
    /// `mod foo { ... }` rather than `mod foo;`.
    pub inline: bool,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UseEdge {
    pub container: Vec<String>,
    /// Full path of one leaf of the use tree, such as `std::collections::BTreeMap`.
    pub path: String,
    pub alias: Option<String>,
    pub glob: bool,
    pub line: u32,
    /// The normalized visibility of the `use` item, such as `pub` or `pub(crate)`, or empty.
    pub vis: String,
    /// Hash of the attributes and doc comments of the `use` item, as [`Item::attr_hash`].
    pub attr_hash: [u8; 16],
}

/// File-level code outside every outlined item: an inner attribute, an `extern crate`, a
/// macro call, an extern block, the inner doc comments, or other tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopLevel {
    /// The normalized text of an inner attribute or `extern crate`, `name!` for a macro call,
    /// the header of an extern block, `inner doc comments`, or `other tokens`.
    pub label: String,
    pub line: u32,
    /// Hash of the non-trivia tokens. Items inside an extern block are left out.
    pub hash: [u8; 16],
}

impl TopLevel {
    pub fn is_macro_call(&self) -> bool {
        self.label.ends_with('!')
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outline {
    pub items: Vec<Item>,
    pub mods: Vec<ModDecl>,
    pub uses: Vec<UseEdge>,
    /// File-level code that no item covers, in file order.
    pub toplevel: Vec<TopLevel>,
    /// Items that calls of the file's own `macro_rules!` define, in call order. See
    /// [`crate::expand`] for the macros it can expand.
    pub generated: Vec<Item>,
    /// Fields, variants and items inside bodies, in file order.
    pub defs: Vec<Def>,
    /// Sorted, deduplicated identifiers the file mentions, raw prefixes removed.
    pub idents: Vec<String>,
}

impl Outline {
    pub fn mentions(&self, ident: &str) -> bool {
        self.idents
            .binary_search_by(|s| s.as_str().cmp(ident))
            .is_ok()
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.fixed(MAGIC);
        w.u8(FORMAT);
        encode_items(&mut w, &self.items);
        w.varint(self.mods.len() as u64);
        for m in &self.mods {
            w.strs(&m.container);
            w.str(&m.name);
            w.u8(m.inline.into());
            w.varint(m.line.into());
        }
        w.varint(self.uses.len() as u64);
        for u in &self.uses {
            w.strs(&u.container);
            w.str(&u.path);
            match &u.alias {
                Some(a) => {
                    w.u8(1);
                    w.str(a);
                }
                None => w.u8(0),
            }
            w.u8(u.glob.into());
            w.varint(u.line.into());
            w.str(&u.vis);
            w.fixed(&u.attr_hash);
        }
        w.varint(self.toplevel.len() as u64);
        for t in &self.toplevel {
            w.str(&t.label);
            w.varint(t.line.into());
            w.fixed(&t.hash);
        }
        encode_items(&mut w, &self.generated);
        w.varint(self.defs.len() as u64);
        for d in &self.defs {
            w.u8(d.kind as u8);
            w.str(&d.name);
            w.strs(&d.container);
            w.varint(d.line.into());
            w.str(&d.signature);
        }
        w.strs(&self.idents);
        w.buf
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Outline> {
        let mut r = Reader::new(bytes);
        r.header(MAGIC, FORMAT)?;
        let items = decode_items(&mut r, false)?;
        let n = r.count()?;
        let mut mods = Vec::with_capacity(n);
        for _ in 0..n {
            mods.push(ModDecl {
                container: r.strs()?,
                name: r.str()?,
                inline: r.u8()? != 0,
                line: r.u32()?,
            });
        }
        let n = r.count()?;
        let mut uses = Vec::with_capacity(n);
        for _ in 0..n {
            uses.push(UseEdge {
                container: r.strs()?,
                path: r.str()?,
                alias: if r.u8()? != 0 { Some(r.str()?) } else { None },
                glob: r.u8()? != 0,
                line: r.u32()?,
                vis: r.str()?,
                attr_hash: r.array()?,
            });
        }
        let n = r.count()?;
        let mut toplevel = Vec::with_capacity(n);
        for _ in 0..n {
            toplevel.push(TopLevel {
                label: r.str()?,
                line: r.u32()?,
                hash: r.array()?,
            });
        }
        let generated = decode_items(&mut r, true)?;
        let n = r.count()?;
        let mut defs = Vec::with_capacity(n);
        for _ in 0..n {
            defs.push(Def {
                kind: Kind::from_u8(r.u8()?)?,
                name: r.str()?,
                container: r.strs()?,
                line: r.u32()?,
                signature: r.str()?,
            });
        }
        let idents = r.strs()?;
        r.finish()?;
        Ok(Outline {
            items,
            mods,
            uses,
            toplevel,
            generated,
            defs,
            idents,
        })
    }
}

fn encode_items(w: &mut Writer, items: &[Item]) {
    w.varint(items.len() as u64);
    for it in items {
        w.u8(it.kind as u8);
        w.str(&it.name);
        w.strs(&it.container);
        w.varint(it.start.into());
        w.varint(it.end.into());
        w.varint(it.line.into());
        w.str(&it.signature);
        w.str(&it.doc);
        w.fixed(&it.body_hash);
        w.fixed(&it.attr_hash);
    }
}

fn decode_items(r: &mut Reader, generated: bool) -> io::Result<Vec<Item>> {
    let n = r.count()?;
    let mut items = Vec::with_capacity(n);
    for _ in 0..n {
        items.push(Item {
            kind: Kind::from_u8(r.u8()?)?,
            name: r.str()?,
            container: r.strs()?,
            start: r.u32()?,
            end: r.u32()?,
            line: r.u32()?,
            signature: r.str()?,
            doc: r.str()?,
            body_hash: r.array()?,
            attr_hash: r.array()?,
            generated,
        });
    }
    Ok(items)
}

/// Stack of the thread that parses a file and builds its outline. Parsing and freeing the tree
/// recurse with the nesting of the code, which [`MAX_NESTING`] bounds, and the macro matcher
/// recurses at each step, which its step budget bounds. A call that takes 18000 of the 20000
/// steps took 25 MB of stack in a test build and 11 MB in a release build; parsing at the
/// limit takes up to 1.2 KB a level, 5 MB. Only the pages that a file touches are used, but
/// under `ulimit -v` the whole stack counts against the limit.
pub const PARSE_STACK: usize = 32 << 20;

/// A file that [`parse`] refuses, with its path once derivation adds it.
#[derive(Debug)]
pub struct Refused {
    pub path: String,
    /// The 1-based line where the code nests deepest, if that is the reason.
    pub line: Option<u32>,
    pub reason: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.path.as_str(), self.line) {
            ("", Some(line)) => write!(f, "line {line}: {}", self.reason),
            ("", None) => write!(f, "{}", self.reason),
            (path, Some(line)) => write!(f, "{path}:{line}: {}", self.reason),
            (path, None) => write!(f, "{path}: {}", self.reason),
        }
    }
}

impl std::error::Error for Refused {}

/// Parses a file and builds its outline. Invalid UTF-8 is replaced lossily, and the parser
/// recovers from syntax errors. It fails, before parsing, for code whose
/// [nesting bound](crate::nesting) is over [`MAX_NESTING`] and for text over 4 GiB, and when the
/// thread that parses cannot start.
///
/// It parses in the calling process, so a stack overflow that the nesting bound did not foresee
/// aborts it. The CLI parses through [`worker::Worker`](crate::worker::Worker) instead.
pub fn parse(bytes: &[u8]) -> io::Result<Outline> {
    parse_text(&text_of(bytes)?)
}

/// The text of a file, or an error for text over 4 GiB. Invalid UTF-8 is replaced lossily.
pub fn text_of(bytes: &[u8]) -> io::Result<std::borrow::Cow<'_, str>> {
    let text = String::from_utf8_lossy(bytes);
    if u32::try_from(text.len()).is_err() {
        return Err(refused(None, "file over 4 GiB".into()));
    }
    Ok(text)
}

/// The text of a file that [`parse`] accepts: [`text_of`] and [`check_nesting`].
pub fn checked_text(bytes: &[u8]) -> io::Result<std::borrow::Cow<'_, str>> {
    let text = text_of(bytes)?;
    check_nesting(&text)?;
    Ok(text)
}

/// Refuses text whose [nesting bound](crate::nesting) is over [`MAX_NESTING`].
pub fn check_nesting(text: &str) -> io::Result<()> {
    match nesting(text) {
        (depth, at) if depth > MAX_NESTING => Err(too_deep(text, depth, at)),
        _ => Ok(()),
    }
}

fn refused(line: Option<u32>, reason: String) -> io::Error {
    let path = String::new();
    io::Error::new(io::ErrorKind::InvalidData, Refused { path, line, reason })
}

fn too_deep(text: &str, depth: u32, at: usize) -> io::Error {
    let line = line_of(&line_starts(text), at as u32);
    let reason = format!("code nests too deeply to parse (nesting {depth}, limit {MAX_NESTING})");
    refused(Some(line), reason)
}

/// Parses text that [`text_of`] gave and builds its outline, on a thread with a
/// [`PARSE_STACK`] stack. Refuses it as [`check_nesting`] does, from the tokens it parses.
pub fn parse_text(text: &str) -> io::Result<Outline> {
    on_parse_stack(|| match parse_checked(text) {
        Ok(parsed) => Ok(build(text, &parsed.file())),
        Err((depth, at)) => Err(too_deep(text, depth, at)),
    })?
}

/// A tree parsed from the tokens that its nesting bound was read from.
struct Parsed {
    parse: ra_ap_syntax::Parse<SyntaxNode>,
    lex_errors: bool,
}

impl Parsed {
    fn file(&self) -> SourceFile {
        SourceFile::cast(self.parse.syntax_node()).expect("the parser gives a source file")
    }

    /// Whether the lexer, the parser or the validation of the tree found an error, as
    /// `SourceFile::parse(..).errors()` tells. It walks the tree.
    fn has_errors(&self) -> bool {
        self.lex_errors || !self.parse.errors().is_empty()
    }
}

/// Lexes `text` once, and parses it from those tokens unless its nesting bound, the
/// `(bound, offset)` of the error, is over [`MAX_NESTING`]. The tree is the one of
/// `SourceFile::parse`, which would lex the text again.
fn parse_checked(text: &str) -> Result<Parsed, (u32, usize)> {
    use ra_ap_parser::StrStep;
    let lexed = lex(text);
    let (depth, at) = nesting_of(&lexed);
    if depth > MAX_NESTING {
        return Err((depth, at));
    }
    let output = ra_ap_parser::TopEntryPoint::SourceFile.parse(&lexed.to_input(EDITION));
    let mut builder = ra_ap_syntax::SyntaxTreeBuilder::default();
    lexed.intersperse_trivia(&output, &mut |step| match step {
        StrStep::Token { kind, text } => builder.token(kind, text),
        StrStep::Enter { kind } => builder.start_node(kind),
        StrStep::Exit => builder.finish_node(),
        StrStep::Error { msg, pos } => builder.error(msg.to_owned(), TextSize::new(pos as u32)),
    });
    let lex_errors = lexed.errors().next().is_some();
    Ok(Parsed {
        parse: builder.finish(),
        lex_errors,
    })
}

/// Lexes that the outline path made in this process. A counter for tests.
static LEXES: AtomicU64 = AtomicU64::new(0);

/// The lexes counted so far, see [`LEXES`].
pub fn lexes() -> u64 {
    LEXES.load(Ordering::Relaxed)
}

/// Lexes `text` with [`EDITION`], counted in [`lexes`].
pub fn lex(text: &str) -> ra_ap_parser::LexedStr<'_> {
    LEXES.fetch_add(1, Ordering::Relaxed);
    ra_ap_parser::LexedStr::new(EDITION, text)
}

/// Runs `f` on a thread with a [`PARSE_STACK`] stack.
pub fn on_parse_stack<T: Send>(f: impl FnOnce() -> T + Send) -> io::Result<T> {
    // A stack of its own, so that parsing needs nothing of the caller's thread.
    std::thread::scope(|s| Ok(join(parse_thread(s, f)?)))
}

/// `f` of each item, in order, on up to 8 threads with [`PARSE_STACK`] stacks; thread `t` of
/// `n` takes items `t`, `t + n`, .., so that large items next to each other spread.
pub fn on_parse_stacks<I: Sync, R: Send>(
    items: &[I],
    f: impl Fn(&I) -> R + Sync,
) -> io::Result<Vec<R>> {
    let n = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    // glibc malloc has one arena here (see `main`): threads that parse at once wait on its
    // lock. On a 4-core Linux runner, cold `callers` on syn took 1.49 s with 4 threads and
    // 1.06 s with one.
    let n = if cfg!(all(target_os = "linux", target_env = "gnu")) {
        1
    } else {
        n
    };
    let n = n.min(items.len()).max(1);
    let f = &f;
    std::thread::scope(|s| {
        let mut threads = Vec::with_capacity(n);
        for t in 0..n {
            threads.push(parse_thread(s, move || {
                items.iter().skip(t).step_by(n).map(f).collect::<Vec<R>>()
            })?);
        }
        let mut runs: Vec<std::vec::IntoIter<R>> =
            threads.into_iter().map(|t| join(t).into_iter()).collect();
        Ok((0..items.len())
            .filter_map(|i| runs[i % n].next())
            .collect())
    })
}

/// A scoped thread with a [`PARSE_STACK`] stack that runs `f`.
pub fn parse_thread<'s, 'e, T: Send + 's>(
    s: &'s std::thread::Scope<'s, 'e>,
    f: impl FnOnce() -> T + Send + 's,
) -> io::Result<std::thread::ScopedJoinHandle<'s, T>> {
    std::thread::Builder::new()
        .stack_size(PARSE_STACK)
        .spawn_scoped(s, f)
        .map_err(|e| io::Error::new(e.kind(), format!("cannot start a thread to parse: {e}")))
}

/// The result of a scoped thread; its panic goes on in the caller.
pub fn join<T>(t: std::thread::ScopedJoinHandle<'_, T>) -> T {
    t.join().unwrap_or_else(|p| std::panic::resume_unwind(p))
}

fn build(text: &str, file: &SourceFile) -> Outline {
    let mut b = Builder {
        line_starts: line_starts(text),
        out: Outline::default(),
        local: false,
        macros: Vec::new(),
        in_expansion: false,
        scopes: Vec::new(),
        next_scope: 0,
    };
    b.items(file.items(), &mut Vec::new());
    b.toplevel(file.syntax());

    let mut idents: Vec<String> = file
        .syntax()
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .filter(|t| t.kind() == SyntaxKind::IDENT)
        .map(|t| t.text().trim_start_matches("r#").to_string())
        .collect();
    idents.sort_unstable();
    idents.dedup();
    b.out.idents = idents;
    b.out
}

/// 1-based line numbers of each IDENT token equal to `ident`, for reference lookups.
pub fn ident_lines(bytes: &[u8], ident: &str) -> Vec<u32> {
    let text = String::from_utf8_lossy(bytes);
    let starts = line_starts(&text);
    let mut lines = Vec::new();
    for (offset, name) in ident_tokens(&text) {
        if name == ident {
            let line = line_of(&starts, offset);
            if lines.last() != Some(&line) {
                lines.push(line);
            }
        }
    }
    lines
}

/// Each IDENT token of `text`, as `(byte offset, name without r#)`, in order.
pub fn ident_tokens(text: &str) -> Vec<(u32, &str)> {
    let lexed = lex(text);
    (0..lexed.len())
        .filter(|&i| lexed.kind(i) == SyntaxKind::IDENT)
        .map(|i| {
            let name = &text[lexed.text_range(i)];
            (lexed.text_start(i) as u32, name.trim_start_matches("r#"))
        })
        .collect()
}

/// How an identifier token is used, judged by the tokens before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdentUse {
    /// After `::`, with the segment before it, without `r#`: `Foo` in `Foo::x`,
    /// `Foo::<T>::x` and `Foo<T>::x`, `Self` in `Self::x`, and the first identifier after
    /// `<` in `<Foo as Tr>::x`. Empty when there is no such segment, as in `::x`.
    Path(String),
    /// After `.`: a method call or a field access.
    Member,
    /// After `fn`: the name of a function being defined.
    FnName,
    /// Anything else.
    Bare,
}

/// Each IDENT token equal to `ident` (without `r#`), as `(line, byte offset, use)`.
pub fn ident_uses(bytes: &[u8], ident: &str) -> Vec<(u32, u32, IdentUse)> {
    use SyntaxKind::*;
    let text = String::from_utf8_lossy(bytes);
    let starts = line_starts(&text);
    let lexed = lex(&text);
    let toks: Vec<usize> = (0..lexed.len())
        .filter(|&i| !lexed.kind(i).is_trivia())
        .collect();
    let kind = |j: usize| lexed.kind(toks[j]);
    let start = |j: usize| lexed.text_start(toks[j]);
    let name = |j: usize| match kind(j) {
        IDENT => lexed.text(toks[j]).trim_start_matches("r#").to_string(),
        SELF_TYPE_KW => "Self".to_string(),
        _ => String::new(),
    };
    // `::` ending just before token `j`: two adjacent colons.
    let colon2 = |j: usize| {
        j >= 2 && kind(j - 1) == COLON && kind(j - 2) == COLON && start(j - 2) + 1 == start(j - 1)
    };
    // The `<` that each `>` closes, found once for the file: walking back from each use took
    // time quadratic in the file when many `>` close nothing. `->` is not a bracket.
    let mut opener: Option<Vec<Option<usize>>> = None;
    let mut out = Vec::new();
    for j in 0..toks.len() {
        if kind(j) != IDENT || lexed.text(toks[j]).trim_start_matches("r#") != ident {
            continue;
        }
        let how = if colon2(j) {
            let mut k = j - 2;
            let mut seg = String::new();
            if k >= 1 && kind(k - 1) == R_ANGLE {
                // Back over a generic argument list to its `<`. The `>` of `->` stands for
                // itself.
                let open = opener.get_or_insert_with(|| {
                    let mut open = vec![None; toks.len()];
                    let mut stack = Vec::new();
                    for (i, o) in open.iter_mut().enumerate() {
                        match kind(i) {
                            L_ANGLE => stack.push(i),
                            R_ANGLE if i >= 1 && kind(i - 1) == MINUS => *o = Some(i),
                            R_ANGLE => *o = stack.pop(),
                            _ => {}
                        }
                    }
                    open
                });
                if let Some(m) = open[k - 1] {
                    if colon2(m) {
                        // `Foo::<T>::x`; at the start of the file, `::<T>::x` has no segment.
                        seg = m.checked_sub(3).map(name).unwrap_or_default();
                    } else if m >= 1 && matches!(kind(m - 1), IDENT | SELF_TYPE_KW) {
                        seg = name(m - 1);
                    } else if m + 1 < toks.len() {
                        seg = name(m + 1);
                    }
                }
            } else if k >= 1 {
                k -= 1;
                seg = name(k);
            }
            IdentUse::Path(seg)
        } else if j >= 1 && kind(j - 1) == DOT {
            IdentUse::Member
        } else if j >= 1 && kind(j - 1) == FN_KW {
            IdentUse::FnName
        } else {
            IdentUse::Bare
        };
        out.push((line_of(&starts, start(j) as u32), start(j) as u32, how));
    }
    out
}

/// Whether a module's macros stay in scope after it: with `#[macro_use]` they do, and with an
/// attribute that names `macro_use` under a condition, such as `#[cfg_attr(x, macro_use)]`,
/// they may.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MacroUse {
    No,
    Yes,
    Maybe,
}

pub(crate) fn macro_use(module: &SyntaxNode) -> MacroUse {
    let inner = module
        .children()
        .filter(|n| n.kind() == SyntaxKind::ITEM_LIST)
        .flat_map(|l| l.children());
    let mut out = MacroUse::No;
    for attr in module
        .children()
        .chain(inner)
        .filter(|n| n.kind() == SyntaxKind::ATTR)
    {
        let text: String = attr
            .text()
            .to_string()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if text == "#[macro_use]" || text == "#![macro_use]" {
            return MacroUse::Yes;
        }
        if text.contains("macro_use") {
            out = MacroUse::Maybe;
        }
    }
    out
}

struct Builder {
    line_starts: Vec<u32>,
    out: Outline,
    /// Inside a body: items go to [`Outline::defs`], and `mod` and `use` are not recorded.
    local: bool,
    /// The `macro_rules!` seen so far: name, the module scopes it is in scope in, and rules if
    /// they parse. An empty name stands for macros of any name that this file does not show.
    macros: Vec<(String, Vec<u32>, Option<MacroRules>)>,
    /// The inline modules being walked, each with an id of its own. A container path does not
    /// tell a module from an impl or a trait of the same name, or two `#[cfg]` modules apart.
    scopes: Vec<u32>,
    next_scope: u32,
    /// Walking the items of an expansion, whose own macro calls are not expanded: their items
    /// would not be listed, and a macro that defines itself again and calls itself expands
    /// without end.
    in_expansion: bool,
}

impl Builder {
    fn items(&mut self, items: impl Iterator<Item = ast::Item>, container: &mut Vec<String>) {
        for item in items {
            match item {
                ast::Item::Fn(it) => self.with_body(Kind::Fn, &it, container),
                ast::Item::Struct(it) => self.with_fields(Kind::Struct, &it, container),
                ast::Item::Enum(it) => self.with_fields(Kind::Enum, &it, container),
                ast::Item::Union(it) => self.with_fields(Kind::Union, &it, container),
                ast::Item::TypeAlias(it) => self.named(Kind::Type, &it, container),
                ast::Item::Const(it) => self.constant(&it, container),
                ast::Item::Static(it) => self.with_body(Kind::Static, &it, container),
                ast::Item::MacroRules(it) => {
                    self.named(Kind::MacroRules, &it, container);
                    // A macro defined in a body is in scope only there, and calls in bodies
                    // are not expanded.
                    if let Some(name) = it.name().filter(|_| !self.local) {
                        let rules = it.token_tree().and_then(|t| MacroRules::parse(t.syntax()));
                        self.macros
                            .push((name.text().to_string(), self.scopes.clone(), rules));
                    }
                }
                ast::Item::MacroDef(it) => self.named(Kind::Macro, &it, container),
                ast::Item::Module(it) => {
                    let Some(name) = it.name().map(|n| n.text().to_string()) else {
                        continue;
                    };
                    let line = self.push(Kind::Mod, name.clone(), it.syntax(), container);
                    if !self.local {
                        self.out.mods.push(ModDecl {
                            container: container.clone(),
                            name: name.clone(),
                            inline: it.item_list().is_some(),
                            line,
                        });
                    }
                    let macro_use = if self.local {
                        MacroUse::No
                    } else {
                        macro_use(it.syntax())
                    };
                    if let Some(list) = it.item_list() {
                        container.push(name);
                        let scope = self.next_scope;
                        self.scopes.push(scope);
                        self.next_scope += 1;
                        let first = self.macros.len();
                        self.items(list.items(), container);
                        self.scopes.pop();
                        container.pop();
                        if macro_use == MacroUse::Yes {
                            // The macros defined in the module itself stay in scope after it.
                            for (_, scopes, _) in &mut self.macros[first..] {
                                if scopes.len() == self.scopes.len() + 1
                                    && scopes.starts_with(&self.scopes)
                                    && scopes.last() == Some(&scope)
                                {
                                    scopes.pop();
                                }
                            }
                        }
                    }
                    if macro_use == MacroUse::Maybe
                        || (macro_use == MacroUse::Yes && it.item_list().is_none())
                    {
                        // Macros this file cannot see may be in scope from here: any name.
                        self.macros.push((String::new(), self.scopes.clone(), None));
                    }
                }
                ast::Item::Impl(it) => {
                    let ty = it
                        .self_ty()
                        .map(|t| normalize(t.syntax()))
                        .unwrap_or_default();
                    let neg = if it.excl_token().is_some() { "!" } else { "" };
                    let (name, segment) = match it.trait_() {
                        Some(tr) => {
                            let tr = normalize(tr.syntax());
                            (
                                format!("impl {neg}{tr} for {ty}"),
                                format!("<{ty} as {neg}{tr}>"),
                            )
                        }
                        None => (format!("impl {ty}"), ty),
                    };
                    self.push(Kind::Impl, name, it.syntax(), container);
                    if let Some(list) = it.assoc_item_list() {
                        container.push(segment);
                        self.assoc_items(list.assoc_items(), container);
                        container.pop();
                    }
                }
                ast::Item::Trait(it) => {
                    let Some(name) = it.name().map(|n| n.text().to_string()) else {
                        continue;
                    };
                    self.push(Kind::Trait, name.clone(), it.syntax(), container);
                    if let Some(list) = it.assoc_item_list() {
                        container.push(name);
                        self.assoc_items(list.assoc_items(), container);
                        container.pop();
                    }
                }
                ast::Item::ExternBlock(it) => {
                    // Extern blocks are transparent: their items belong to the enclosing module.
                    // Each item's signature starts with the block's header, such as
                    // `extern "C"`, and its attribute hash covers the block's attributes, so an
                    // item moved to a block with another ABI or `#[link]` is a change.
                    let Some(list) = it.extern_item_list() else {
                        continue;
                    };
                    let block = it.syntax();
                    let header = signature(block, body_start(block, Kind::Mod));
                    let mut attrs = TokenHasher::default();
                    for attr in block.descendants().filter(|n| is_attr(n.kind())) {
                        if attr_of(&attr, block) {
                            hash_tokens(&mut attrs, &NodeOrToken::Node(attr));
                        }
                    }
                    let attrs = attrs.finish();
                    for ext in list.extern_items() {
                        let (items, defs) = (self.out.items.len(), self.out.defs.len());
                        match ext {
                            ast::ExternItem::Fn(it) => self.named(Kind::Fn, &it, container),
                            ast::ExternItem::Static(it) => self.named(Kind::Static, &it, container),
                            ast::ExternItem::TypeAlias(it) => {
                                self.named(Kind::Type, &it, container)
                            }
                            ast::ExternItem::MacroCall(_) => {}
                        }
                        for it in &mut self.out.items[items..] {
                            it.signature = format!("{header} {}", it.signature);
                            let mut h = blake3::Hasher::new();
                            h.update(&attrs);
                            h.update(&it.attr_hash);
                            it.attr_hash =
                                h.finalize().as_bytes()[..16].try_into().expect("16 bytes");
                        }
                        for d in &mut self.out.defs[defs..] {
                            d.signature = format!("{header} {}", d.signature);
                        }
                    }
                }
                ast::Item::Use(_) if self.local => {}
                ast::Item::Use(it) => {
                    let Some(tree) = it.use_tree() else { continue };
                    let line =
                        self.push(Kind::Use, normalize(tree.syntax()), it.syntax(), container);
                    // Each edge carries the visibility and attributes of its item, so that
                    // `item-diff` sees `use` become `pub use`, or gain a `#[cfg]`.
                    let attr_hash = self.out.items.last().map_or([0; 16], |u| u.attr_hash);
                    let vis = ast::HasVisibility::visibility(&it)
                        .map_or_else(String::new, |v| normalize(v.syntax()));
                    let mut leaves = Vec::new();
                    flatten_use(&tree, &mut leaves);
                    for (path, alias, glob) in leaves {
                        self.out.uses.push(UseEdge {
                            container: container.clone(),
                            path,
                            alias,
                            glob,
                            line,
                            vis: vis.clone(),
                            attr_hash,
                        });
                    }
                }
                ast::Item::MacroCall(it) if !self.local => self.expand_call(&it, container),
                ast::Item::MacroCall(_) => {}
                ast::Item::ExternCrate(_) | ast::Item::AsmExpr(_) => {}
            }
        }
    }

    fn assoc_items(&mut self, items: impl Iterator<Item = ast::AssocItem>, container: &[String]) {
        for item in items {
            match item {
                ast::AssocItem::Fn(it) => self.with_body(Kind::Fn, &it, container),
                ast::AssocItem::Const(it) => self.constant(&it, container),
                ast::AssocItem::TypeAlias(it) => self.named(Kind::Type, &it, container),
                ast::AssocItem::MacroCall(it) if !self.local => self.expand_call(&it, container),
                ast::AssocItem::MacroCall(_) => {}
            }
        }
    }

    /// Lists the items that a call of a `macro_rules!` defined earlier in the file, in the
    /// same inline module or an enclosing one (its textual scope), defines. Not called inside
    /// a body, whose items are not listed. A call that does not expand defines none.
    fn expand_call(&mut self, call: &ast::MacroCall, container: &[String]) {
        let Some(path) = call.path() else { return };
        if self.in_expansion || path.qualifier().is_some() {
            return;
        }
        let Some(name) = path.segment().and_then(|s| s.name_ref()) else {
            return;
        };
        let name = name.text().to_string();
        // rustc reads `r#m` as the name `m`, and compares names in Unicode normal form C,
        // which this module does not compute: a name that differs from the call's and is not
        // ASCII may be the same name, so the call is not expanded.
        let name = bare(&name);
        let Some(text) = self
            .macros
            .iter()
            .rev()
            .find(|(n, scopes, _)| {
                let n = bare(n);
                (n.is_empty() || n == name || !(n.is_ascii() && name.is_ascii()))
                    && self.scopes.starts_with(scopes)
            })
            .filter(|(n, _, _)| n.is_empty() || bare(n) == name)
            .and_then(|(_, _, rules)| rules.as_ref())
            .zip(call.token_tree())
            .and_then(|(rules, args)| rules.expand(args.syntax()))
        else {
            return;
        };
        // An expansion that nests too deeply does not expand, as one over the step budget.
        let Some(file) = parse_checked(&text)
            .ok()
            .filter(|p| !p.has_errors())
            .map(|p| p.file())
        else {
            return;
        };
        let mut sub = Builder {
            line_starts: line_starts(&text),
            out: Outline::default(),
            local: false,
            macros: Vec::new(),
            scopes: Vec::new(),
            next_scope: 0,
            in_expansion: true,
        };
        sub.items(file.items(), &mut container.to_vec());
        let range = call.syntax().text_range();
        let line = line_of(&self.line_starts, head_start(call.syntax()).into());
        for mut it in sub.out.items.into_iter().filter(|it| it.kind != Kind::Use) {
            it.start = range.start().into();
            it.end = range.end().into();
            it.line = line;
            it.generated = true;
            self.out.generated.push(it);
        }
    }

    /// Records the file-level code that no outlined item covers. Each inner attribute, `extern
    /// crate`, macro call and extern block is one entry. The inner doc comments form one entry,
    /// and any other tokens form one more.
    fn toplevel(&mut self, file: &SyntaxNode) {
        use SyntaxKind::*;
        let mut docs: Option<(u32, TokenHasher)> = None;
        let mut other: Option<(u32, TokenHasher)> = None;
        for el in file.children_with_tokens() {
            let line = line_of(&self.line_starts, el.text_range().start().into());
            let label = match &el {
                NodeOrToken::Token(t) if t.kind().is_trivia() => continue,
                NodeOrToken::Node(n) if is_indexed(n.kind()) => continue,
                NodeOrToken::Node(n) if n.kind() == ATTR => normalize(n),
                NodeOrToken::Node(n) if matches!(n.kind(), EXTERN_CRATE | EXTERN_BLOCK) => {
                    signature(n, body_start(n, Kind::Mod))
                }
                NodeOrToken::Node(n) if n.kind() == MACRO_CALL => {
                    let path = ast::MacroCall::cast(n.clone())
                        .and_then(|m| m.path())
                        .map(|p| normalize(p.syntax()))
                        .unwrap_or_default();
                    format!("{path}!")
                }
                _ => {
                    let acc = if el.kind() == DOC_COMMENT {
                        &mut docs
                    } else {
                        &mut other
                    };
                    let (_, h) = acc.get_or_insert_with(|| (line, TokenHasher::default()));
                    hash_tokens(h, &el);
                    continue;
                }
            };
            let mut h = TokenHasher::default();
            hash_tokens(&mut h, &el);
            self.out.toplevel.push(TopLevel {
                label,
                line,
                hash: h.finish(),
            });
        }
        for (label, acc) in [("inner doc comments", docs), ("other tokens", other)] {
            if let Some((line, h)) = acc {
                self.out.toplevel.push(TopLevel {
                    label: label.to_string(),
                    line,
                    hash: h.finish(),
                });
            }
        }
    }

    fn named(&mut self, kind: Kind, it: &impl HasName, container: &[String]) {
        if let Some(name) = it.name() {
            self.push(kind, name.text().to_string(), it.syntax(), container);
        }
    }

    /// A `fn`, `const` or `static`, and the items inside its body, which go to
    /// [`Outline::defs`] under the item's name.
    /// A `const _` is not an item, but the items in its body are recorded under `_`.
    fn with_body(&mut self, kind: Kind, it: &impl HasName, container: &[String]) {
        let name = match it.name() {
            Some(name) => {
                let name = name.text().to_string();
                self.push(kind, name.clone(), it.syntax(), container);
                name
            }
            None if kind == Kind::Const => "_".to_string(),
            None => return,
        };
        let mut inner = container.to_vec();
        inner.push(name);
        let local = std::mem::replace(&mut self.local, true);
        let mut walk = it.syntax().preorder();
        while let Some(event) = walk.next() {
            let WalkEvent::Enter(n) = event else { continue };
            if n == *it.syntax() {
                continue;
            }
            if let Some(item) = ast::Item::cast(n) {
                self.items(std::iter::once(item), &mut inner);
                walk.skip_subtree();
            }
        }
        self.local = local;
    }

    /// A `struct`, `enum` or `union`, and its named fields and variants, which go to
    /// [`Outline::defs`]. A field of a variant has the variant in its container.
    fn with_fields(&mut self, kind: Kind, it: &impl HasName, container: &[String]) {
        let Some(name) = it.name() else { return };
        let name = name.text().to_string();
        self.push(kind, name.clone(), it.syntax(), container);
        let mut inner = container.to_vec();
        inner.push(name);
        self.fields(it.syntax(), &mut inner);
    }

    /// The named fields and the variants under a struct, union, enum or variant node.
    fn fields(&mut self, node: &SyntaxNode, container: &mut Vec<String>) {
        use SyntaxKind::*;
        for list in node.children() {
            let kind = match list.kind() {
                RECORD_FIELD_LIST => Kind::Field,
                VARIANT_LIST => Kind::Variant,
                _ => continue,
            };
            for child in list.children() {
                let Some(name) = ast::AnyHasName::cast(child.clone()).and_then(|n| n.name()) else {
                    continue;
                };
                let name = name.text().to_string();
                self.def(kind, name.clone(), &child, container);
                if kind == Kind::Variant {
                    container.push(name);
                    self.fields(&child, container);
                    container.pop();
                }
            }
        }
    }

    /// Records one entry of [`Outline::defs`] and returns its line.
    fn def(&mut self, kind: Kind, name: String, node: &SyntaxNode, container: &[String]) -> u32 {
        let line = self.head_line(node);
        self.out.defs.push(Def {
            kind,
            name,
            container: container.to_vec(),
            line,
            signature: signature(node, body_start(node, kind)),
        });
        line
    }

    /// Line of the first token after the doc comments and attributes.
    fn head_line(&self, node: &SyntaxNode) -> u32 {
        line_of(&self.line_starts, head_start(node).into())
    }

    /// Records a `const` and the items inside its body. An unnamed one, `const _`, is listed
    /// under the name `_`, so edits to it, such as a static assertion, are compared like other
    /// items, and the items in its body are recorded under `_`. Inside a body it is not listed:
    /// the enclosing item's hashes cover it.
    fn constant(&mut self, it: &ast::Const, container: &[String]) {
        if it.name().is_none() && it.underscore_token().is_some() && !self.local {
            self.push(Kind::Const, "_".to_string(), it.syntax(), container);
        }
        self.with_body(Kind::Const, it, container);
    }

    /// Records one item and returns its line. Inside a body, the item goes to
    /// [`Outline::defs`].
    fn push(&mut self, kind: Kind, name: String, node: &SyntaxNode, container: &[String]) -> u32 {
        if self.local {
            return self.def(kind, name, node, container);
        }
        let range = node.text_range();
        let line = self.head_line(node);
        let body = body_start(node, kind);
        let (body_hash, attr_hash) = content_hashes(
            node,
            body,
            matches!(kind, Kind::Mod | Kind::Impl | Kind::Trait),
        );
        self.out.items.push(Item {
            kind,
            name,
            container: container.to_vec(),
            start: range.start().into(),
            end: range.end().into(),
            line,
            signature: signature(node, body),
            doc: first_doc_line(node),
            body_hash,
            attr_hash,
            generated: false,
        });
        line
    }
}

/// Offset of the first token after the doc comments and attributes.
fn head_start(node: &SyntaxNode) -> TextSize {
    node.children_with_tokens()
        .find(|el| !is_attr(el.kind()) && !el.kind().is_trivia())
        .map_or(node.text_range().start(), |el| el.text_range().start())
}

/// Hashes a token sequence. A comma before a closing bracket or the `>` that closes a
/// generic list is left out, as in
/// [`Norm`], so rustfmt's trailing commas do not change the hash. The comma of a
/// one-element tuple is kept: see [`comma_is_semantic`]. rustfmt also adds and removes the
/// braces of a match arm or closure body that holds only a tail expression ([`bare_brace`]),
/// the comma after a match arm ([`arm_comma`]), and the `;` after a `return`, `break` or
/// `continue` that ends a block ([`final_jump_semicolon`]), so those are left out too.
#[derive(Default)]
struct TokenHasher {
    h: blake3::Hasher,
    comma: bool,
}

impl TokenHasher {
    /// Hashes one token. A comma is held back until the next token shows whether it is a
    /// trailing comma, unless it is semantic.
    fn token(&mut self, t: &SyntaxToken) {
        let text = t.text();
        if bare_brace(t) || arm_comma(t) || final_jump_semicolon(t) {
            return;
        }
        if self.comma && !matches!(text, ")" | "]" | "}") && !closes_generics(t) {
            self.h.update(b",\0");
        }
        self.comma = text == "," && !comma_is_semantic(t);
        if !self.comma {
            self.h.update(text.as_bytes());
            self.h.update(&[0]);
        }
    }

    fn finish(mut self) -> [u8; 16] {
        if self.comma {
            self.h.update(b",\0");
        }
        self.h.finalize().as_bytes()[..16]
            .try_into()
            .expect("16 bytes")
    }
}

fn is_attr(kind: SyntaxKind) -> bool {
    matches!(kind, SyntaxKind::ATTR | SyntaxKind::DOC_COMMENT)
}

/// Node kinds that the outline lists as items. A container's body hash skips them.
fn is_indexed(kind: SyntaxKind) -> bool {
    use SyntaxKind::*;
    matches!(
        kind,
        FN | STRUCT
            | ENUM
            | UNION
            | TRAIT
            | IMPL
            | TYPE_ALIAS
            | CONST
            | STATIC
            | MODULE
            | MACRO_RULES
            | MACRO_DEF
            | USE
    )
}

/// Offset where the item's body starts: the block, item list, field list or macro body, the
/// `=` of a `const` or `static`, or the final `;`. Everything before it, minus attributes and
/// doc comments, is the header.
fn body_start(node: &SyntaxNode, kind: Kind) -> TextSize {
    use SyntaxKind::*;
    node.children_with_tokens()
        .find(|el| {
            let k = el.kind();
            k == SEMICOLON
                || match kind {
                    Kind::Use | Kind::Type => false,
                    Kind::Const | Kind::Static => k == EQ,
                    _ => matches!(
                        k,
                        BLOCK_EXPR
                            | ITEM_LIST
                            | ASSOC_ITEM_LIST
                            | VARIANT_LIST
                            | RECORD_FIELD_LIST
                            | EXTERN_ITEM_LIST
                            | TOKEN_TREE
                    ),
                }
        })
        .map_or(node.text_range().end(), |el| el.text_range().start())
}

/// The item header, normalized by [`Norm`].
fn signature(node: &SyntaxNode, body: TextSize) -> String {
    let mut n = Norm::default();
    for el in node.children_with_tokens() {
        if el.text_range().start() >= body {
            break;
        }
        if is_attr(el.kind()) {
            continue;
        }
        match el {
            NodeOrToken::Token(t) => n.push(&t),
            NodeOrToken::Node(node) => {
                for t in node
                    .descendants_with_tokens()
                    .filter_map(NodeOrToken::into_token)
                {
                    n.push(&t);
                }
            }
        }
    }
    let out = n.out;
    match out.strip_suffix(',') {
        Some(s) if !n.kept => s.to_string(),
        _ => out,
    }
}

/// The node's tokens, normalized by [`Norm`].
fn normalize(node: &SyntaxNode) -> String {
    let mut n = Norm::default();
    for t in node
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
    {
        n.push(&t);
    }
    n.out
}

/// Joins tokens so that one-line and rustfmt's multi-line layouts give the same text: a run of
/// trivia becomes one space, except after an opening bracket or the `<` of a generic list and
/// before a closing bracket or a comma, and a trailing comma before a closing bracket or the `>` of a generic list is
/// dropped. The comma of a
/// one-element tuple is kept: see [`comma_is_semantic`].
#[derive(Default)]
pub(crate) struct Norm {
    pub(crate) out: String,
    /// Trivia came after the last token.
    space: bool,
    /// The last token is a semantic comma.
    kept: bool,
    /// The last token opens a generic list.
    angle: bool,
}

impl Norm {
    pub(crate) fn push(&mut self, t: &SyntaxToken) {
        self.push_as(t, t.text());
    }

    /// Pushes `t` written as `text`.
    pub(crate) fn push_as(&mut self, t: &SyntaxToken, text: &str) {
        if t.kind().is_trivia() {
            self.space = !self.out.is_empty();
            return;
        }
        let closing = matches!(text, ")" | "]" | "}");
        let trailing = !self.kept && self.out.ends_with(',') && (closing || closes_generics(t));
        if trailing {
            self.out.pop();
        }
        if self.space
            && !closing
            && !trailing
            && !self.angle
            && text != ","
            && !self.out.ends_with(['(', '[', '{'])
        {
            self.out.push(' ');
        }
        self.space = false;
        self.kept = comma_is_semantic(t);
        self.angle = text == "<" && in_generic_list(t);
        self.out.push_str(text);
    }
}

/// Whether `t` is the `<` or `>` of a generic parameter or argument list. A `<` or `>` in a
/// macro's token tree is a plain token, as in a comparison.
fn in_generic_list(t: &SyntaxToken) -> bool {
    t.parent().is_some_and(|p| {
        matches!(
            p.kind(),
            SyntaxKind::GENERIC_PARAM_LIST | SyntaxKind::GENERIC_ARG_LIST
        )
    })
}

/// Whether `t` is the `>` that closes a generic list, so that a comma before it is rustfmt's
/// trailing comma.
fn closes_generics(t: &SyntaxToken) -> bool {
    t.kind() == SyntaxKind::R_ANGLE && in_generic_list(t)
}

/// Whether `t` is a brace of a block that holds only a tail expression and is a match arm's
/// expression, as in `_ => { x }`, or a closure's body without a return type, as in
/// `|v| { x }`. rustfmt adds and removes these braces with the line width. Blocks with a
/// statement, an inner attribute, an attribute, a label or a modifier (`unsafe`, `async`,
/// `const`, `try`) are not the same as their tail and keep their braces.
fn bare_brace(t: &SyntaxToken) -> bool {
    use SyntaxKind::*;
    if !matches!(t.kind(), L_CURLY | R_CURLY) {
        return false;
    }
    let Some(list) = t.parent().filter(|p| p.kind() == STMT_LIST) else {
        return false;
    };
    let Some(block) = list.parent().filter(|b| b.kind() == BLOCK_EXPR) else {
        return false;
    };
    let Some(owner) = block.parent() else {
        return false;
    };
    match owner.kind() {
        MATCH_ARM => {}
        CLOSURE_EXPR if !owner.children().any(|c| c.kind() == RET_TYPE) => {}
        _ => return false,
    }
    let bare = block
        .children_with_tokens()
        .all(|el| el.kind() == STMT_LIST || el.kind().is_trivia());
    let tail_only = list
        .children_with_tokens()
        .filter(|el| !el.kind().is_trivia() && !matches!(el.kind(), L_CURLY | R_CURLY))
        .map(|el| {
            el.into_node().filter(|n| {
                ast::Expr::can_cast(n.kind())
                    || n.last_token().is_some_and(|t| final_jump_semicolon(&t))
            })
        })
        .collect::<Option<Vec<_>>>()
        .is_some_and(|v| v.len() == 1);
    bare && tail_only
}

/// Whether `t` is the comma that ends a match arm. Only an arm whose body does not end in a
/// block needs it, and rustfmt adds or removes the others (`match_block_trailing_comma`), so
/// the body hash leaves every arm comma out. Valid code reads the same without them.
fn arm_comma(t: &SyntaxToken) -> bool {
    t.kind() == SyntaxKind::COMMA
        && t.parent()
            .is_some_and(|p| p.kind() == SyntaxKind::MATCH_ARM)
}

/// Whether `t` is the `;` after a `return`, `break` or `continue` that ends a block, as in
/// `{ g(); return x; }`. The block's value is the same without it, and rustfmt's
/// `trailing_semicolon` option adds or removes it.
fn final_jump_semicolon(t: &SyntaxToken) -> bool {
    use SyntaxKind::*;
    if t.kind() != SEMICOLON {
        return false;
    }
    let Some(stmt) = t.parent().filter(|p| p.kind() == EXPR_STMT) else {
        return false;
    };
    let jump = stmt
        .children()
        .next()
        .is_some_and(|e| matches!(e.kind(), RETURN_EXPR | BREAK_EXPR | CONTINUE_EXPR));
    let last = stmt.parent().is_some_and(|p| p.kind() == STMT_LIST)
        && std::iter::successors(stmt.next_sibling_or_token(), |el| {
            el.next_sibling_or_token()
        })
        .find(|el| !el.kind().is_trivia())
        .is_some_and(|el| el.kind() == R_CURLY);
    jump && last
}

/// Whether a comma changes the meaning: the comma of a one-element tuple, `(x,)`, in an
/// expression, a type or a pattern. In a macro's token tree, where the syntax is unknown, a
/// parenthesized group with one comma at its end is taken as a tuple unless a name, `>`, `)`,
/// `]` or `!` comes right before it, as in a call `f(x,)`. The `>` of `->` and `=>` does not
/// count, so `-> (u8,)` keeps its comma. Other trailing commas, as in
/// `f(x,)`, `[x,]`, `S { x, }` and `(x, y,)`, do not change the meaning.
fn comma_is_semantic(t: &SyntaxToken) -> bool {
    use SyntaxKind::*;
    if t.kind() != COMMA {
        return false;
    }
    let Some(parent) = t.parent() else {
        return false;
    };
    let commas = || {
        parent
            .children_with_tokens()
            .filter(|el| el.kind() == COMMA)
            .count()
    };
    let next_is_close = || {
        std::iter::successors(t.next_sibling_or_token(), |el| el.next_sibling_or_token())
            .find(|el| !el.kind().is_trivia())
            .is_some_and(|el| el.kind() == R_PAREN)
    };
    match parent.kind() {
        TUPLE_EXPR | TUPLE_TYPE | TUPLE_PAT => commas() == 1 && next_is_close(),
        TOKEN_TREE => {
            let opens_paren = parent.first_token().is_some_and(|f| f.kind() == L_PAREN);
            let nested = parent.parent().is_some_and(|p| p.kind() == TOKEN_TREE);
            let call = std::iter::successors(parent.prev_sibling_or_token(), |el| {
                el.prev_sibling_or_token()
            })
            .find(|el| !el.kind().is_trivia())
            .is_some_and(|el| match el.kind() {
                // In a token tree `->` and `=>` are `-` or `=` and `>`: not a turbofish.
                R_ANGLE => !el
                    .prev_sibling_or_token()
                    .is_some_and(|p| matches!(p.kind(), MINUS | EQ)),
                IDENT | SELF_TYPE_KW | R_PAREN | R_BRACK | BANG => true,
                _ => false,
            });
            opens_paren && nested && !call && commas() == 1 && next_is_close()
        }
        _ => false,
    }
}

/// Hashes the body tokens (from `body` on) and the attribute and doc comment tokens. The
/// attributes and doc comments of the item, of its fields and variants, and the inner ones of
/// its item list go to the attribute hash. For a container, the indexed child items are left
/// out of the body hash.
fn content_hashes(node: &SyntaxNode, body: TextSize, container: bool) -> ([u8; 16], [u8; 16]) {
    let mut body_h = TokenHasher::default();
    let mut attrs = TokenHasher::default();
    let mut in_attr: Option<SyntaxNode> = None;
    let mut walk = node.preorder_with_tokens();
    while let Some(event) = walk.next() {
        match event {
            WalkEvent::Enter(NodeOrToken::Node(n)) => {
                if in_attr.is_none() && is_attr(n.kind()) && attr_of(&n, node) {
                    in_attr = Some(n);
                } else if container && n != *node && is_indexed(n.kind()) {
                    walk.skip_subtree();
                }
            }
            WalkEvent::Leave(NodeOrToken::Node(n)) => {
                if in_attr.as_ref() == Some(&n) {
                    in_attr = None;
                }
            }
            WalkEvent::Enter(NodeOrToken::Token(t)) if !t.kind().is_trivia() => {
                let h = if in_attr.is_some() {
                    &mut attrs
                } else if t.text_range().start() >= body {
                    &mut body_h
                } else {
                    continue;
                };
                h.token(&t);
            }
            WalkEvent::Enter(NodeOrToken::Token(_)) | WalkEvent::Leave(NodeOrToken::Token(_)) => {}
        }
    }
    (body_h.finish(), attrs.finish())
}

/// Whether an attribute or doc comment belongs to `item`: it is a child of the item, or of a
/// field, variant, field list, variant list or item list on the way up to the item.
fn attr_of(attr: &SyntaxNode, item: &SyntaxNode) -> bool {
    use SyntaxKind::*;
    let mut p = attr.parent();
    while let Some(n) = p {
        if n == *item {
            return true;
        }
        if !matches!(
            n.kind(),
            RECORD_FIELD
                | TUPLE_FIELD
                | VARIANT
                | RECORD_FIELD_LIST
                | TUPLE_FIELD_LIST
                | VARIANT_LIST
                | ITEM_LIST
                | ASSOC_ITEM_LIST
                | EXTERN_ITEM_LIST
        ) {
            return false;
        }
        p = n.parent();
    }
    false
}

/// Hashes the non-trivia tokens of an element. Indexed items inside it are left out.
fn hash_tokens(h: &mut TokenHasher, el: &SyntaxElement) {
    let mut walk = match el {
        NodeOrToken::Node(n) => n.preorder_with_tokens(),
        NodeOrToken::Token(t) => return h.token(t),
    };
    while let Some(event) = walk.next() {
        match event {
            WalkEvent::Enter(NodeOrToken::Node(n)) if is_indexed(n.kind()) => walk.skip_subtree(),
            WalkEvent::Enter(NodeOrToken::Token(t)) if !t.kind().is_trivia() => h.token(&t),
            _ => {}
        }
    }
}

fn first_doc_line(node: &SyntaxNode) -> String {
    let Some(item) = ast::AnyHasAttrs::cast(node.clone()) else {
        return String::new();
    };
    item.doc_comments()
        .filter(|d| d.kind().is_outer())
        .flat_map(|d| d.text().lines().map(str::to_string).collect::<Vec<_>>())
        .map(|l| l.trim().trim_start_matches('*').trim().to_string())
        .find(|l| !l.is_empty())
        .unwrap_or_default()
}

/// Calls `leaf` for each leaf of a use tree, with the paths of the trees around it and its own.
pub(crate) fn use_leaves(
    tree: &ast::UseTree,
    prefix: &mut Vec<ast::Path>,
    leaf: &mut impl FnMut(&[ast::Path], &ast::UseTree),
) {
    let own = tree.path();
    prefix.extend(own.clone());
    match tree.use_tree_list() {
        Some(list) => list.use_trees().for_each(|t| use_leaves(&t, prefix, leaf)),
        None => leaf(prefix, tree),
    }
    if own.is_some() {
        prefix.pop();
    }
}

/// Flattens a use tree into `(path, alias, glob)` leaves.
fn flatten_use(tree: &ast::UseTree, out: &mut Vec<(String, Option<String>, bool)>) {
    use_leaves(tree, &mut Vec::new(), &mut |paths, leaf| {
        let text = |p: &ast::Path| -> String {
            p.syntax()
                .descendants_with_tokens()
                .filter_map(NodeOrToken::into_token)
                .filter(|t| !t.kind().is_trivia())
                .map(|t| t.text().to_string())
                .collect()
        };
        let path = paths.iter().map(text).collect::<Vec<_>>().join("::");
        if leaf.star_token().is_some() {
            return out.push((path, None, true));
        }
        // `a::{self}` imports `a`.
        let path = path
            .strip_suffix("::self")
            .map(str::to_string)
            .unwrap_or(path);
        let alias = leaf.rename().map(|r| match r.name() {
            Some(n) => n.text().to_string(),
            None => "_".to_string(),
        });
        out.push((path, alias, false));
    });
}

pub(crate) fn line_starts(text: &str) -> Vec<u32> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i as u32 + 1))
        .collect()
}

fn line_of(starts: &[u32], offset: u32) -> u32 {
    starts.partition_point(|&s| s <= offset) as u32
}
