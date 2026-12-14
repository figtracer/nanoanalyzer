//! Per-file marks for `impact` and `tests`: a pure function of a `.rs` file's bytes, stored by
//! blob id like the outline and the facts.
//!
//! A record holds the file's [`Unit`]s (each item, impl, macro definition, macro call in item
//! position, and documentation test), and every identifier that may name something ([`Tok`]).
//! The facts say what a token resolves to; the marks say that the token is there, also where
//! the facts have no site: in the tokens of a macro, in an attribute, in a pattern. `impact`
//! treats a token without an exact answer as a use of everything of that name, so that it
//! misses nothing.
//!
//! Units are in file order, so a unit comes after the ones around it. Tokens are sorted by
//! `(name, at)`: the uses of one name are a run, found with a binary search.

use std::{collections::BTreeMap, io};

use ra_ap_syntax::{
    AstNode, AstToken, NodeOrToken, SourceFile, SyntaxKind, SyntaxNode, SyntaxToken, WalkEvent,
    ast::{self, HasName},
};

use crate::{
    codec::{Reader, Writer, invalid},
    facts::NONE,
    outline::{EDITION, checked_text, ident_tokens, line_starts, on_parse_stack},
};

const MAGIC: &[u8; 4] = b"NAMK";
const FORMAT: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum UnitKind {
    /// The file: what is outside every other unit.
    File,
    Fn,
    Struct,
    Enum,
    Union,
    Trait,
    TypeAlias,
    Const,
    Static,
    Mod,
    Impl,
    /// A `macro_rules!` or a `macro`.
    MacroDef,
    /// A macro call where an item can be: it may declare any item.
    MacroCall,
    /// The code blocks in the documentation of the parent unit: its documentation tests.
    Doc,
}

const UNIT_KINDS: [UnitKind; 14] = [
    UnitKind::File,
    UnitKind::Fn,
    UnitKind::Struct,
    UnitKind::Enum,
    UnitKind::Union,
    UnitKind::Trait,
    UnitKind::TypeAlias,
    UnitKind::Const,
    UnitKind::Static,
    UnitKind::Mod,
    UnitKind::Impl,
    UnitKind::MacroDef,
    UnitKind::MacroCall,
    UnitKind::Doc,
];

impl UnitKind {
    pub fn as_str(self) -> &'static str {
        match self {
            UnitKind::File => "file",
            UnitKind::Fn => "fn",
            UnitKind::Struct => "struct",
            UnitKind::Enum => "enum",
            UnitKind::Union => "union",
            UnitKind::Trait => "trait",
            UnitKind::TypeAlias => "type",
            UnitKind::Const => "const",
            UnitKind::Static => "static",
            UnitKind::Mod => "mod",
            UnitKind::Impl => "impl",
            UnitKind::MacroDef => "macro",
            UnitKind::MacroCall => "macro call",
            UnitKind::Doc => "doc test",
        }
    }
}

/// The unit has an attribute that makes it a test: `#[test]`, or any attribute that is not
/// known to be something else, as `#[tokio::test]` or `#[rstest]`.
pub const TEST: u16 = 1;
/// `#[bench]`.
pub const BENCH: u16 = 2;
/// The unit has a `#[cfg]` or a `#[cfg_attr]`.
pub const CFG: u16 = 4;
/// The unit has an attribute macro, which may rewrite it.
pub const ATTR_MACRO: u16 = 8;
/// Code that runs or is linked without being named: `#[ctor]`, `#[global_allocator]`,
/// `#[panic_handler]`, `#[used]`, `#[link_section]`.
pub const STARTUP: u16 = 16;
/// `#[no_mangle]` or `#[export_name]`: foreign code can call it by name.
pub const NO_MANGLE: u16 = 32;
/// An item of an `extern` block: its body is elsewhere.
pub const FOREIGN: u16 = 64;
/// An impl of a trait.
pub const TRAIT_IMPL: u16 = 128;
/// Documentation that only some builds have: `#[cfg_attr(.., doc = ..)]`.
pub const DOC_OPAQUE: u16 = 256;
/// A [`UnitKind::Doc`] of inner documentation (`//!`): it documents the module.
pub const INNER_DOC: u16 = 512;
/// A [`UnitKind::Doc`] whose text is in another file, `#[doc = include_str!(..)]`: its span
/// is the attribute's, and [`Marks::doc_files`] has the path if it is known.
pub const DOC_FILE: u16 = 4096;
/// A function that is a procedural macro: `#[proc_macro]`, `#[proc_macro_attribute]` or
/// `#[proc_macro_derive]`.
pub const PROC_MACRO: u16 = 8192;
/// `#[cfg(test)]`: only tests build the unit.
pub const CFG_TEST: u16 = 16384;
/// A macro that other crates may call: a `#[macro_export]` `macro_rules!`, or a `macro`.
pub const EXPORTED_MACRO: u16 = 32768;
/// A macro definition or call with `impl` in its tokens: it may implement a trait.
pub const HAS_IMPL: u16 = 1024;
/// A macro definition that declares an item named by an argument: `fn $name`.
pub const DECLARES_ARG: u16 = 2048;

/// A unit of a file: what a change touches and what a token belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unit {
    pub kind: UnitKind,
    pub flags: u16,
    /// The unit around it. [`NONE`] for the file.
    pub parent: u32,
    /// Its name, or [`NONE`]: an impl, the file, a documentation test.
    pub name: u32,
    /// The byte offset of its name, where the facts have its definition.
    pub name_at: u32,
    /// The byte span of the whole unit, with its attributes and documentation.
    pub start: u32,
    pub end: u32,
    /// Where its body starts: tokens before it are in its header. `end` if it has none.
    pub body: u32,
    /// For an impl, the offsets of the last names of its self type and of its trait, when
    /// they are plain paths. Else [`NONE`].
    pub self_at: u32,
    pub trait_at: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    /// A path segment.
    Ref,
    /// The name of a method call.
    Method,
    /// The name in an identifier pattern: a new binding, or a constant, a unit struct or a
    /// variant.
    Pat,
    /// An identifier in the tokens of a macro call, a macro definition or an attribute.
    Loose,
    /// The name of a macro that is called.
    Macro,
    /// An identifier in a string of an attribute, as `#[serde(with = "module")]`.
    Str,
}

const CLASSES: [Class; 6] = [
    Class::Ref,
    Class::Method,
    Class::Pat,
    Class::Loose,
    Class::Macro,
    Class::Str,
];

/// A [`Class::Loose`] token before a `!`: a macro call in tokens.
pub const BANG: u8 = 1;
/// A [`Class::Loose`] token after `fn`, `struct`, `mod` and so on: the macro may declare it.
pub const DEFINES: u8 = 2;
/// The unit binds this name: a parameter, a `let`, a generic parameter.
pub const LOCAL: u8 = 4;

/// An identifier that may name something. The unit that it belongs to is the innermost one
/// around `at` ([`Marks::unit_at`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Tok {
    pub name: u32,
    pub at: u32,
    pub class: Class,
    pub flags: u8,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    /// Sorted, without duplicates. Raw prefixes are removed.
    pub names: Vec<String>,
    /// The byte offset of the start of each line.
    pub line_starts: Vec<u32>,
    /// In file order. The first is the file.
    pub units: Vec<Unit>,
    /// Sorted by `(name, at)`.
    pub toks: Vec<Tok>,
    /// `(name, unit)` of each enum variant, sorted: a use of the variant is a use of the enum.
    pub variants: Vec<(u32, u32)>,
    /// `(name, unit)` of each identifier in the code of a [`UnitKind::Doc`], sorted.
    pub doc_toks: Vec<(u32, u32)>,
    /// `(name, at)` of each word of a string literal that may be part of a path: a run of
    /// letters, digits, `_`, `-` and `.` in a string with a `/` or without whitespace.
    /// Sorted.
    pub strs: Vec<(u32, u32)>,
    /// `(unit, path)` of each [`DOC_FILE`] unit whose file is known: relative to the file's
    /// directory, or with a leading `/` to the package's, as
    /// `concat!(env!("CARGO_MANIFEST_DIR"), "/README.md")` gives it. Sorted.
    pub doc_files: Vec<(u32, String)>,
    /// `(alias, name)` of each `use .. name as alias`, sorted.
    pub aliases: Vec<(u32, u32)>,
}

impl Marks {
    pub fn sym(&self, name: &str) -> Option<u32> {
        self.names
            .binary_search_by(|n| n.as_str().cmp(name))
            .ok()
            .map(|i| i as u32)
    }

    pub fn name(&self, sym: u32) -> &str {
        &self.names[sym as usize]
    }

    /// The tokens named `sym`.
    pub fn toks_named(&self, sym: u32) -> &[Tok] {
        let from = self.toks.partition_point(|t| t.name < sym);
        let to = self.toks.partition_point(|t| t.name <= sym);
        &self.toks[from..to]
    }

    /// The offsets of the string words named `sym`.
    pub fn strs_named(&self, sym: u32) -> impl Iterator<Item = u32> + '_ {
        let from = self.strs.partition_point(|s| s.0 < sym);
        self.strs[from..]
            .iter()
            .take_while(move |s| s.0 == sym)
            .map(|s| s.1)
    }

    /// The innermost unit around a byte offset that is not a documentation test.
    pub fn unit_at(&self, at: u32) -> u32 {
        // The last unit that starts at or before the offset, then outward to one that holds it.
        let mut u = self.units.partition_point(|u| u.start <= at) as u32 - 1;
        loop {
            let unit = &self.units[u as usize];
            if unit.kind != UnitKind::Doc && (at < unit.end || unit.parent == NONE) {
                return u;
            }
            u = if unit.parent == NONE { 0 } else { unit.parent };
        }
    }

    /// The byte offset of a 1-based line and a 0-based byte column.
    pub fn offset(&self, line: u32, col: u32) -> u32 {
        // Line 0 is a place that a macro's transcriber wrote: none in the file.
        (line as usize)
            .checked_sub(1)
            .and_then(|l| self.line_starts.get(l))
            .map_or(u32::MAX, |s| s + col)
    }

    /// The 1-based line of a byte offset.
    pub fn line(&self, at: u32) -> u32 {
        self.line_starts.partition_point(|&s| s <= at) as u32
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.fixed(MAGIC);
        w.u8(FORMAT);
        w.strs(&self.names);
        w.varint(self.line_starts.len() as u64);
        for pair in self.line_starts.windows(2) {
            w.varint((pair[1] - pair[0]).into());
        }
        w.varint(self.units.len() as u64);
        for u in &self.units {
            w.u8(u.kind as u8);
            w.varint(u.flags.into());
            opt(&mut w, u.parent);
            opt(&mut w, u.name);
            w.varint(u.start.into());
            w.varint((u.end - u.start).into());
            w.varint((u.name_at - u.start).into());
            w.varint((u.body - u.start).into());
            opt(&mut w, u.self_at);
            opt(&mut w, u.trait_at);
        }
        w.varint(self.toks.len() as u64);
        let mut last = (0u32, 0u32);
        for t in &self.toks {
            // A new name starts its offsets again.
            let same = t.name == last.0;
            w.varint((t.name - last.0).into());
            w.varint((t.at - if same { last.1 } else { 0 }).into());
            w.u8(t.class as u8 | t.flags << 3);
            last = (t.name, t.at);
        }
        for pairs in [&self.variants, &self.doc_toks, &self.strs, &self.aliases] {
            w.varint(pairs.len() as u64);
            for &(name, unit) in pairs {
                w.varint(name.into());
                w.varint(unit.into());
            }
        }
        w.varint(self.doc_files.len() as u64);
        for (unit, path) in &self.doc_files {
            w.varint((*unit).into());
            w.str(path);
        }
        w.buf
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Marks> {
        let mut r = Reader::new(bytes);
        r.header(MAGIC, FORMAT)?;
        let mut m = Marks {
            names: r.strs()?,
            ..Marks::default()
        };
        let add = |a: u32, b: u32| a.checked_add(b).ok_or_else(|| invalid("offset overflow"));
        let lines = r.count()?;
        let mut at = 0u32;
        for i in 0..lines {
            if i > 0 {
                at = add(at, r.u32()?)?;
            }
            m.line_starts.push(at);
        }
        for _ in 0..r.count()? {
            let kind = *pick(&UNIT_KINDS, r.u8()?)?;
            let flags = u16::try_from(r.varint()?).map_err(|_| invalid("unit flags"))?;
            let (parent, name, start) = (unopt(&mut r)?, unopt(&mut r)?, r.u32()?);
            m.units.push(Unit {
                kind,
                flags,
                parent,
                name,
                start,
                end: add(start, r.u32()?)?,
                name_at: add(start, r.u32()?)?,
                body: add(start, r.u32()?)?,
                self_at: unopt(&mut r)?,
                trait_at: unopt(&mut r)?,
            });
        }
        let mut last = (0u32, 0u32);
        for _ in 0..r.count()? {
            let step = r.u32()?;
            let name = add(last.0, step)?;
            let at = add(if step == 0 { last.1 } else { 0 }, r.u32()?)?;
            let bits = r.u8()?;
            m.toks.push(Tok {
                name,
                at,
                class: *pick(&CLASSES, bits & 7)?,
                flags: bits >> 3,
            });
            last = (name, at);
        }
        for pairs in [
            &mut m.variants,
            &mut m.doc_toks,
            &mut m.strs,
            &mut m.aliases,
        ] {
            for _ in 0..r.count()? {
                pairs.push((r.u32()?, r.u32()?));
            }
        }
        for _ in 0..r.count()? {
            m.doc_files.push((r.u32()?, r.str()?));
        }
        r.finish()?;
        m.check()?;
        Ok(m)
    }

    /// Every index is in range, and the units nest: a reader need not check again.
    fn check(&self) -> io::Result<()> {
        let names = self.names.len() as u32;
        let units = self.units.len() as u32;
        let name_ok = |n: u32| n < names;
        let first_ok = self
            .units
            .first()
            .is_some_and(|u| u.kind == UnitKind::File && u.parent == NONE);
        let units_ok = self.units.iter().enumerate().skip(1).all(|(i, u)| {
            (u.parent as usize) < i
                && (u.name == NONE || name_ok(u.name))
                && self.units[i - 1].start <= u.start
        });
        let pairs_ok = |pairs: &[(u32, u32)]| pairs.iter().all(|&(n, u)| name_ok(n) && u < units);
        if !first_ok
            || !units_ok
            || !self.toks.iter().all(|t| name_ok(t.name))
            || !self.toks.is_sorted()
            || !pairs_ok(&self.variants)
            || !pairs_ok(&self.doc_toks)
            || !self.strs.iter().all(|&(n, _)| name_ok(n))
            || !self.strs.is_sorted()
            || !self.aliases.iter().all(|&(a, n)| name_ok(a) && name_ok(n))
            || !self.aliases.is_sorted()
            || !self.doc_files.iter().all(|&(u, _)| u < units)
        {
            return Err(invalid("marks record out of range"));
        }
        Ok(())
    }
}

fn opt(w: &mut Writer, v: u32) {
    w.varint(if v == NONE { 0 } else { u64::from(v) + 1 });
}

fn unopt(r: &mut Reader) -> io::Result<u32> {
    Ok(match r.varint()? {
        0 => NONE,
        v => u32::try_from(v - 1).map_err(|_| invalid("index out of range"))?,
    })
}

fn pick<T>(all: &[T], v: u8) -> io::Result<&T> {
    all.get(usize::from(v))
        .ok_or_else(|| invalid("unknown variant"))
}

pub fn parse(bytes: &[u8]) -> io::Result<Marks> {
    parse_text(&checked_text(bytes)?)
}

/// The marks of text that [`checked_text`] gave.
pub fn parse_text(text: &str) -> io::Result<Marks> {
    on_parse_stack(|| build(text))
}

/// What an attribute is, by the last name of its path.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Attr {
    /// An attribute of the language or of a tool, which adds no code.
    Inert,
    Cfg,
    Test,
    Bench,
    Startup,
    NoMangle,
    Doc,
    /// An attribute macro that is known to make no test.
    Macro,
    /// Any other attribute macro: it may make the item a test.
    Unknown,
}

/// The attributes of the language and of the tools, which add no code.
const INERT: &[&str] = &[
    "allow",
    "automatically_derived",
    "cold",
    "collapse_debuginfo",
    "coverage",
    "crate_name",
    "crate_type",
    "debugger_visualizer",
    "deny",
    "deprecated",
    "derive",
    "diagnostic",
    "do_not_recommend",
    "expect",
    "feature",
    "ffi_const",
    "ffi_pure",
    "forbid",
    "fundamental",
    "inline",
    "instruction_set",
    "lang",
    "link",
    "link_name",
    "link_ordinal",
    "macro_export",
    "macro_use",
    "marker",
    "may_dangle",
    "must_use",
    "naked",
    "no_builtins",
    "no_core",
    "no_implicit_prelude",
    "no_link",
    "no_main",
    "no_sanitize",
    "no_std",
    "non_exhaustive",
    "on_unimplemented",
    "optimize",
    "path",
    "proc_macro",
    "proc_macro_attribute",
    "proc_macro_derive",
    "recursion_limit",
    "repr",
    "rustc_const_stable",
    "rustc_const_unstable",
    "rustc_on_unimplemented",
    "rustfmt",
    "skip",
    "stable",
    "target_feature",
    "track_caller",
    "type_length_limit",
    "unstable",
    "warn",
    "windows_subsystem",
    "clippy",
    "rustdoc",
    "miri",
];

/// Test attributes that make one test of the function's name.
const PLAIN_TESTS: &[&str] = &[
    "test",
    "core::prelude::v1::test",
    "std::prelude::v1::test",
    "async_std::test",
    "test_log::test",
    "tokio::test",
];

/// Attribute macros of common crates that rewrite a function and make no test of it.
const NOT_TESTS: &[&str] = &[
    "async_recursion",
    "async_trait",
    "automock",
    "cached",
    "debug_handler",
    "fixture",
    "inherent",
    "instrument",
    "launch",
    "main",
    "memoize",
    "once",
    "pin_project",
    "pinned_drop",
    "pymethods",
    "pyfunction",
    "pyclass",
    "wasm_bindgen",
    "napi",
    "template",
];

/// Classifies an attribute by its path, as written without spaces: `tokio::test`.
fn attr_of(path: &str) -> Attr {
    let mut segs = path.split("::");
    let first = segs.next().unwrap_or("");
    let last = path.rsplit("::").next().unwrap_or(path);
    // A tool attribute: `clippy::x`, `rustfmt::skip`.
    if matches!(
        first,
        "clippy" | "rustfmt" | "rustdoc" | "miri" | "diagnostic"
    ) {
        return Attr::Inert;
    }
    match last {
        "cfg" | "cfg_attr" => Attr::Cfg,
        "doc" => Attr::Doc,
        "bench" => Attr::Bench,
        "should_panic" | "ignore" => Attr::Test,
        // Another `test` is an attribute macro, which may add tests of other names.
        "test" if PLAIN_TESTS.contains(&path) => Attr::Test,
        "test" => Attr::Unknown,
        "ctor"
        | "dtor"
        | "global_allocator"
        | "panic_handler"
        | "alloc_error_handler"
        | "used"
        | "link_section"
        | "start" => Attr::Startup,
        "no_mangle" | "export_name" => Attr::NoMangle,
        _ if INERT.contains(&last) => Attr::Inert,
        _ if NOT_TESTS.contains(&last) => Attr::Macro,
        _ => Attr::Unknown,
    }
}

/// An open unit of the walk.
struct Open {
    unit: u32,
    /// Where the unit's node ends: the walk closes the unit when it leaves that node.
    node: SyntaxNode,
    /// The names that the unit binds.
    locals: Vec<u32>,
    /// The text of its documentation, each piece with the offset of its start.
    doc: Vec<(u32, String)>,
    inner_doc: Vec<(u32, String)>,
    /// `(start, end, inner, path)` of each `#[doc = ..]` whose text is in another file.
    doc_files: Vec<(u32, u32, bool, Option<String>)>,
    /// The identifiers of an attribute macro's unit that are parameters: the macro may read
    /// their names, as `rstest` reads a parameter as the name of a fixture.
    params: Vec<(u32, u32)>,
}

struct Build {
    names: BTreeMap<String, u32>,
    out: Marks,
    open: Vec<Open>,
    /// How many token trees the walk is in.
    trees: u32,
    /// The attribute that the walk is in, and whether its tokens and strings may name code:
    /// those of an attribute of the language, as `derive` or `allow`, do not.
    attr: Option<bool>,
}

fn build(text: &str) -> Marks {
    let file = SourceFile::parse(text, EDITION).tree();
    let mut b = Build {
        names: BTreeMap::new(),
        out: Marks {
            line_starts: line_starts(text),
            ..Marks::default()
        },
        open: Vec::new(),
        trees: 0,
        attr: None,
    };
    b.walk(file.syntax());
    b.finish()
}

/// The kind of unit that a node is, if it is one.
fn unit_kind(node: &SyntaxNode) -> Option<UnitKind> {
    use SyntaxKind as K;
    Some(match node.kind() {
        K::SOURCE_FILE => UnitKind::File,
        K::FN => UnitKind::Fn,
        K::STRUCT => UnitKind::Struct,
        K::ENUM => UnitKind::Enum,
        K::UNION => UnitKind::Union,
        K::TRAIT => UnitKind::Trait,
        K::TYPE_ALIAS => UnitKind::TypeAlias,
        K::CONST => UnitKind::Const,
        K::STATIC => UnitKind::Static,
        K::MODULE => UnitKind::Mod,
        K::IMPL => UnitKind::Impl,
        K::MACRO_RULES | K::MACRO_DEF => UnitKind::MacroDef,
        K::MACRO_CALL => {
            let parent = node.parent()?.kind();
            let item = matches!(
                parent,
                K::SOURCE_FILE
                    | K::ITEM_LIST
                    | K::ASSOC_ITEM_LIST
                    | K::EXTERN_ITEM_LIST
                    | K::MACRO_ITEMS
            );
            return item.then_some(UnitKind::MacroCall);
        }
        _ => return None,
    })
}

/// The keywords and contextual keywords after which a macro's tokens declare a name.
fn declares(kind: SyntaxKind, text: &str) -> bool {
    use SyntaxKind as K;
    matches!(
        kind,
        K::FN_KW
            | K::STRUCT_KW
            | K::ENUM_KW
            | K::TRAIT_KW
            | K::MOD_KW
            | K::CONST_KW
            | K::STATIC_KW
            | K::TYPE_KW
    ) || (kind == K::IDENT && matches!(text, "union" | "macro_rules"))
}

/// A comment of any kind: the lexer gives documentation comments kinds of their own.
fn comment(kind: SyntaxKind) -> bool {
    use SyntaxKind as K;
    matches!(
        kind,
        K::COMMENT | K::DOC_COMMENT | K::INNER_DOC_COMMENT | K::OUTER_DOC_COMMENT
    )
}

fn trivia(kind: SyntaxKind) -> bool {
    kind == SyntaxKind::WHITESPACE || comment(kind)
}

fn prev_token(t: &SyntaxToken) -> Option<SyntaxToken> {
    std::iter::successors(t.prev_token(), |t| t.prev_token()).find(|t| !trivia(t.kind()))
}

fn next_token(t: &SyntaxToken) -> Option<SyntaxToken> {
    std::iter::successors(t.next_token(), |t| t.next_token()).find(|t| !trivia(t.kind()))
}

impl Build {
    fn sym(&mut self, name: &str) -> u32 {
        let name = name.strip_prefix("r#").unwrap_or(name);
        let next = self.names.len() as u32;
        *self.names.entry(name.to_string()).or_insert(next)
    }

    fn top(&mut self) -> &mut Open {
        self.open.last_mut().expect("the file is open")
    }

    fn walk(&mut self, root: &SyntaxNode) {
        use SyntaxKind as K;
        let mut walk = root.preorder_with_tokens();
        while let Some(event) = walk.next() {
            match event {
                WalkEvent::Enter(NodeOrToken::Node(node)) => match node.kind() {
                    // A `use` names nothing by itself: the resolver follows it.
                    // Neither does the predicate of a `cfg`.
                    K::USE | K::EXTERN_CRATE | K::CFG_ATOM | K::CFG_COMPOSITE => {
                        self.aliases(&node);
                        walk.skip_subtree()
                    }
                    K::TOKEN_TREE => self.trees += 1,
                    K::ATTR => self.enter_attr(&node),
                    K::VARIANT => self.variant(&node),
                    _ => self.enter(&node),
                },
                WalkEvent::Enter(NodeOrToken::Token(t)) => self.token(&t),
                WalkEvent::Leave(NodeOrToken::Node(node)) => {
                    match node.kind() {
                        K::TOKEN_TREE => self.trees -= 1,
                        K::ATTR => self.attr = None,
                        _ => {}
                    }
                    if self.open.last().is_some_and(|o| o.node == node) {
                        self.close();
                    }
                }
                WalkEvent::Leave(NodeOrToken::Token(_)) => {}
            }
        }
    }

    /// Opens a unit for a node that is one, and notes where the body of the open unit starts.
    fn enter(&mut self, node: &SyntaxNode) {
        use SyntaxKind as K;
        let start: u32 = node.text_range().start().into();
        if matches!(
            node.kind(),
            K::BLOCK_EXPR
                | K::ASSOC_ITEM_LIST
                | K::ITEM_LIST
                | K::RECORD_FIELD_LIST
                | K::TUPLE_FIELD_LIST
                | K::VARIANT_LIST
        ) && let Some(open) = self.open.last()
            && node.parent().as_ref() == Some(&open.node)
        {
            let unit = &mut self.out.units[open.unit as usize];
            unit.body = unit.body.min(start);
        }
        let Some(kind) = unit_kind(node) else { return };
        let end: u32 = node.text_range().end().into();
        let name_node = match kind {
            UnitKind::MacroCall => ast::MacroCall::cast(node.clone())
                .and_then(|c| c.path()?.segment()?.name_ref())
                .map(|n| n.syntax().clone()),
            UnitKind::Impl | UnitKind::File => None,
            _ => ast::AnyHasName::cast(node.clone())
                .and_then(|n| n.name())
                .map(|n| n.syntax().clone()),
        };
        let name = name_node.as_ref().map(|n| n.text().to_string());
        let mut unit = Unit {
            kind,
            flags: 0,
            parent: self.open.last().map_or(NONE, |o| o.unit),
            name: name.as_deref().map_or(NONE, |n| self.sym(n)),
            name_at: name_node.map_or(start, |n| n.text_range().start().into()),
            start,
            end,
            body: end,
            self_at: NONE,
            trait_at: NONE,
        };
        if node
            .parent()
            .is_some_and(|p| p.kind() == K::EXTERN_ITEM_LIST)
        {
            unit.flags |= FOREIGN;
        }
        if let Some(imp) = ast::Impl::cast(node.clone()) {
            let last = |ty: Option<ast::Type>| {
                let mut ty = ty?;
                while let ast::Type::RefType(r) = &ty {
                    ty = r.ty()?;
                }
                match ty {
                    ast::Type::PathType(p) => {
                        let name = p.path()?.segment()?.name_ref()?;
                        Some(u32::from(name.syntax().text_range().start()))
                    }
                    _ => None,
                }
            };
            unit.self_at = last(imp.self_ty()).unwrap_or(NONE);
            if imp.trait_().is_some() {
                unit.flags |= TRAIT_IMPL;
                unit.trait_at = last(imp.trait_()).unwrap_or(NONE);
            }
        }
        // A macro definition's tokens are a body with no header.
        if matches!(kind, UnitKind::MacroDef | UnitKind::MacroCall) {
            unit.body = start;
        }
        if node.kind() == K::MACRO_DEF {
            unit.flags |= EXPORTED_MACRO;
        }
        self.out.units.push(unit);
        self.open.push(Open {
            unit: self.out.units.len() as u32 - 1,
            node: node.clone(),
            locals: Vec::new(),
            doc: Vec::new(),
            inner_doc: Vec::new(),
            doc_files: Vec::new(),
            params: Vec::new(),
        });
    }

    /// Notes the renames of a `use`, as [`Marks::aliases`].
    fn aliases(&mut self, node: &SyntaxNode) {
        for tree in node.descendants().filter_map(ast::UseTree::cast) {
            let Some(rename) = tree.rename().and_then(|r| r.name()) else {
                continue;
            };
            let Some(name) = tree
                .path()
                .and_then(|p| p.segment())
                .and_then(|s| s.name_ref())
            else {
                continue;
            };
            let pair = (self.sym(rename.text()), self.sym(name.text()));
            self.out.aliases.push(pair);
        }
    }

    fn variant(&mut self, node: &SyntaxNode) {
        let name = ast::Variant::cast(node.clone()).and_then(|v| v.name());
        if let Some(name) = name {
            let sym = self.sym(name.text().as_ref());
            let unit = self.top().unit;
            self.out.variants.push((sym, unit));
        }
    }

    /// Sets the flags that an attribute gives its unit, and takes the text of a `doc`.
    fn enter_attr(&mut self, node: &SyntaxNode) {
        let Some(attr) = ast::Attr::cast(node.clone()) else {
            return;
        };
        // An outer attribute is a child of its item; an inner one is in the item's body or
        // in the file. An attribute of a field, a statement or a parameter says nothing of
        // the unit, but its tokens and strings are the unit's.
        let inner = attr.excl_token().is_some();
        let own = inner || node.parent().as_ref() == Some(&self.top().node);
        let span = (
            node.text_range().start().into(),
            node.text_range().end().into(),
        );
        let mut strings = false;
        if let Some(meta) = attr.meta() {
            self.meta(meta, own, inner, span, &mut strings);
        }
        self.attr = Some(strings);
    }

    /// One attribute, or one that a `cfg_attr` gives. `strings` is set if its strings may
    /// name code: it is an attribute macro or the helper of one.
    fn meta(
        &mut self,
        meta: ast::Meta,
        own: bool,
        inner: bool,
        span: (u32, u32),
        strings: &mut bool,
    ) {
        let at = span.0;
        let meta = match meta {
            ast::Meta::CfgAttrMeta(c) => {
                if own {
                    self.flag(CFG);
                }
                for m in c.metas() {
                    // Documentation that only some builds have is not read here.
                    let doc = m.path().is_some_and(|p| p.syntax().text() == "doc");
                    if doc && own {
                        self.flag(DOC_OPAQUE);
                    } else {
                        self.meta(m, own, inner, span, strings);
                    }
                }
                return;
            }
            ast::Meta::CfgMeta(c) => {
                let test = c
                    .syntax()
                    .text()
                    .to_string()
                    .replace(char::is_whitespace, "");
                if own {
                    self.flag(if test == "cfg(test)" {
                        CFG | CFG_TEST
                    } else {
                        CFG
                    });
                }
                return;
            }
            ast::Meta::UnsafeMeta(u) => match u.meta() {
                Some(m) => return self.meta(m, own, inner, span, strings),
                None => return,
            },
            m => m,
        };
        let Some(path) = meta.path() else { return };
        let path = path
            .syntax()
            .text()
            .to_string()
            .replace(char::is_whitespace, "");
        let kind = attr_of(&path);
        // The names in a `derive`, and in a `proc_macro_derive` the macro's own and those of
        // its helper attributes, are names of procedural macros.
        let derives = matches!(path.as_str(), "derive" | "proc_macro_derive");
        *strings |= matches!(kind, Attr::Macro | Attr::Unknown) || derives;
        if !own {
            return;
        }
        if matches!(
            path.as_str(),
            "proc_macro" | "proc_macro_attribute" | "proc_macro_derive"
        ) {
            self.flag(PROC_MACRO);
        }
        if path == "macro_export" {
            self.flag(EXPORTED_MACRO);
        }
        match kind {
            Attr::Inert | Attr::Cfg => {}
            Attr::Test => self.flag(TEST),
            Attr::Bench => self.flag(TEST | BENCH),
            Attr::Startup => self.flag(STARTUP),
            Attr::NoMangle => self.flag(NO_MANGLE),
            Attr::Macro => self.flag(ATTR_MACRO),
            Attr::Unknown => self.attr_macro(),
            Attr::Doc => {
                let ast::Meta::KeyValueMeta(kv) = &meta else {
                    // `#[doc(hidden)]` and the like.
                    return;
                };
                let text = match kv.expr() {
                    Some(ast::Expr::Literal(lit)) => match lit.kind() {
                        ast::LiteralKind::String(s) => s.value().ok().map(|v| v.to_string()),
                        _ => None,
                    },
                    _ => None,
                };
                match (text, inner) {
                    (Some(text), false) => self.top().doc.push((at, text)),
                    (Some(text), true) => self.top().inner_doc.push((at, text)),
                    // `#[doc = include_str!("..")]`, or text that is not known here.
                    (None, _) => {
                        let path = match kv.expr() {
                            Some(ast::Expr::MacroExpr(m)) => {
                                m.macro_call().and_then(|c| included(&c))
                            }
                            _ => None,
                        };
                        self.top().doc_files.push((span.0, span.1, inner, path));
                    }
                }
            }
        }
    }

    fn flag(&mut self, flags: u16) {
        let unit = self.top().unit;
        self.out.units[unit as usize].flags |= flags;
    }

    /// An attribute that is not known: on a function, a module or an impl it is an attribute
    /// macro, which may make tests. On a type it is most often the helper of a derive.
    fn attr_macro(&mut self) {
        let unit = self.top().unit;
        let u = &mut self.out.units[unit as usize];
        if matches!(u.kind, UnitKind::Fn | UnitKind::Mod | UnitKind::Impl) {
            u.flags |= TEST | ATTR_MACRO;
        }
    }

    fn tok(&mut self, name: &str, at: u32, class: Class, flags: u8) {
        let name = self.sym(name);
        self.out.toks.push(Tok {
            name,
            at,
            class,
            flags,
        });
    }

    fn token(&mut self, t: &SyntaxToken) {
        use SyntaxKind as K;
        let at: u32 = t.text_range().start().into();
        match t.kind() {
            k if comment(k) => self.comment(t, at),
            K::STRING if self.attr == Some(true) => {
                // The words of the string that can be names.
                let text = t.text();
                for (i, w) in runs(text, |c| c.is_alphanumeric() || c == '_') {
                    if !w.starts_with(|c: char| c.is_ascii_digit()) {
                        self.tok(w, at + i as u32, Class::Str, 0);
                    }
                }
                self.string_words(text, at);
            }
            K::STRING | K::BYTE_STRING => self.string_words(t.text(), at),
            K::IDENT if self.attr != Some(false) => self.ident(t, at),
            K::IMPL_KW if self.trees > 0 => self.flag(HAS_IMPL),
            K::DOLLAR
                if self.trees > 0
                    && prev_token(t).is_some_and(|b| declares(b.kind(), b.text())) =>
            {
                self.flag(DECLARES_ARG)
            }
            _ => {}
        }
    }

    /// Notes the words of a string literal that may be part of a path, as [`Marks::strs`].
    fn string_words(&mut self, text: &str, at: u32) {
        if text.contains(char::is_whitespace) && !text.contains('/') {
            return;
        }
        let path = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
        for (i, w) in runs(text, path) {
            let sym = self.sym(w);
            self.out.strs.push((sym, at + i as u32));
        }
    }

    fn ident(&mut self, t: &SyntaxToken, at: u32) {
        use SyntaxKind as K;
        let text = t.text();
        let parent = t.parent().expect("a token has a parent");
        let grand = parent.parent().map(|g| g.kind());
        match parent.kind() {
            K::NAME => match grand {
                Some(K::IDENT_PAT) => {
                    let sym = self.sym(text);
                    self.top().locals.push(sym);
                    // A parameter of a function: an attribute macro may read its name.
                    let param = parent
                        .ancestors()
                        .nth(2)
                        .is_some_and(|n| n.kind() == K::PARAM);
                    if param {
                        self.top().params.push((sym, at));
                    }
                    self.tok(text, at, Class::Pat, 0);
                }
                Some(K::TYPE_PARAM | K::CONST_PARAM) => {
                    let sym = self.sym(text);
                    self.top().locals.push(sym);
                }
                _ => {}
            },
            K::NAME_REF => match grand {
                Some(K::METHOD_CALL_EXPR) => self.tok(text, at, Class::Method, 0),
                Some(
                    K::FIELD_EXPR | K::RECORD_EXPR_FIELD | K::RECORD_PAT_FIELD | K::ASSOC_TYPE_ARG,
                ) => {}
                Some(K::PATH_SEGMENT) => {
                    // The last name of the path of a macro call is the macro's.
                    let path = parent.parent().and_then(|s| s.parent());
                    let called = path.as_ref().is_some_and(|p| {
                        p.parent().is_some_and(|c| c.kind() == K::MACRO_CALL)
                            && ast::Path::cast(p.clone())
                                .and_then(|p| p.segment())
                                .is_some_and(|s| s.syntax() == &parent.parent().expect("a segment"))
                    });
                    let class = if called { Class::Macro } else { Class::Ref };
                    self.tok(text, at, class, 0);
                }
                _ => self.tok(text, at, Class::Ref, 0),
            },
            _ if self.trees > 0 => {
                let before = prev_token(t);
                let after = next_token(t);
                // `$name` and the `expr` of `$name:expr` are not names of code.
                if before.as_ref().is_some_and(|b| b.kind() == K::DOLLAR) {
                    return;
                }
                let fragment = before.as_ref().is_some_and(|b| {
                    b.kind() == K::COLON
                        && prev_token(b)
                            .and_then(|n| prev_token(&n))
                            .is_some_and(|d| d.kind() == K::DOLLAR)
                });
                if fragment {
                    return;
                }
                let mut flags = 0;
                if after.as_ref().is_some_and(|a| a.kind() == K::BANG) {
                    flags |= BANG;
                }
                if let Some(b) = &before {
                    if declares(b.kind(), b.text()) {
                        flags |= DEFINES;
                    }
                    // `let x`, `for x`, `|x|`: a binding in the tokens.
                    let closure = b.kind() == K::PIPE
                        && after
                            .as_ref()
                            .is_some_and(|a| matches!(a.kind(), K::PIPE | K::COMMA | K::COLON));
                    if matches!(b.kind(), K::LET_KW | K::MUT_KW | K::FOR_KW | K::REF_KW) || closure
                    {
                        let sym = self.sym(text);
                        self.top().locals.push(sym);
                    }
                }
                self.tok(text, at, Class::Loose, flags);
            }
            // An identifier that the parser gave no place: it may name anything.
            _ => self.tok(text, at, Class::Loose, 0),
        }
    }

    fn comment(&mut self, t: &SyntaxToken, at: u32) {
        let text = t.text();
        let (inner, body) = if let Some(b) = text.strip_prefix("///") {
            // `////` is a plain comment.
            if b.starts_with('/') {
                return;
            }
            (false, b)
        } else if let Some(b) = text.strip_prefix("//!") {
            (true, b)
        } else if let Some(b) = text.strip_prefix("/**") {
            if b.starts_with('*') || b.starts_with('/') {
                return;
            }
            (false, b.strip_suffix("*/").unwrap_or(b))
        } else if let Some(b) = text.strip_prefix("/*!") {
            (true, b.strip_suffix("*/").unwrap_or(b))
        } else {
            return;
        };
        let piece = (at + 3, body.to_string());
        if inner {
            self.top().inner_doc.push(piece);
        } else {
            self.top().doc.push(piece);
        }
    }

    /// Closes the innermost unit: marks its local names, and adds a unit for the code in its
    /// documentation.
    fn close(&mut self) {
        let open = self.open.pop().expect("a unit is open");
        let u = self.out.units[open.unit as usize];
        let mut locals = open.locals;
        locals.sort_unstable();
        locals.dedup();
        // The parameters of an attribute macro's function are names that the macro may use.
        if u.flags & ATTR_MACRO != 0 {
            for &(name, at) in &open.params {
                self.out.toks.push(Tok {
                    name,
                    at,
                    class: Class::Loose,
                    flags: 0,
                });
            }
        }
        // The tokens of this unit since it opened; inner units have closed and marked theirs.
        for t in self.out.toks.iter_mut().rev() {
            if t.at < u.start {
                break;
            }
            if t.class == Class::Loose && locals.binary_search(&t.name).is_ok() {
                t.flags |= LOCAL;
            }
        }
        for (start, end, inner, path) in open.doc_files {
            let unit = self.out.units.len() as u32;
            let flags = if inner {
                DOC_FILE | INNER_DOC
            } else {
                DOC_FILE
            };
            self.out.units.push(Unit {
                kind: UnitKind::Doc,
                flags,
                parent: open.unit,
                name: NONE,
                name_at: start,
                start,
                end,
                body: end,
                self_at: NONE,
                trait_at: NONE,
            });
            self.out.doc_files.extend(path.map(|p| (unit, p)));
        }
        for (doc, flags) in [(open.doc, 0), (open.inner_doc, INNER_DOC)] {
            let names = doc_code(&doc);
            if names.is_empty() {
                continue;
            }
            let at = doc[0].0;
            let unit = self.out.units.len() as u32;
            // In file order: the documentation test comes where its unit's inner units would.
            self.out.units.push(Unit {
                kind: UnitKind::Doc,
                flags,
                parent: open.unit,
                name: NONE,
                name_at: at,
                start: at,
                end: at,
                body: at,
                self_at: NONE,
                trait_at: NONE,
            });
            for name in names {
                let sym = self.sym(&name);
                self.out.doc_toks.push((sym, unit));
            }
        }
    }

    /// Renumbers the names by their order and sorts the tables.
    fn finish(mut self) -> Marks {
        let mut rank = vec![0u32; self.names.len()];
        for (i, (name, old)) in self.names.iter().enumerate() {
            rank[*old as usize] = i as u32;
            self.out.names.push(name.clone());
        }
        let m = &mut self.out;
        for u in &mut m.units {
            if u.name != NONE {
                u.name = rank[u.name as usize];
            }
        }
        for t in &mut m.toks {
            t.name = rank[t.name as usize];
        }
        for (name, _) in m
            .variants
            .iter_mut()
            .chain(&mut m.doc_toks)
            .chain(&mut m.strs)
        {
            *name = rank[*name as usize];
        }
        for (alias, name) in &mut m.aliases {
            (*alias, *name) = (rank[*alias as usize], rank[*name as usize]);
        }
        // Units were pushed when they opened, but a documentation test when its unit closed.
        let mut order: Vec<u32> = (0..m.units.len() as u32).collect();
        order.sort_by_key(|&i| (m.units[i as usize].start, i));
        let mut place = vec![0u32; order.len()];
        for (new, &old) in order.iter().enumerate() {
            place[old as usize] = new as u32;
        }
        let moved = |u: u32| if u == NONE { NONE } else { place[u as usize] };
        m.units = order
            .iter()
            .map(|&old| {
                let mut u = m.units[old as usize];
                u.parent = moved(u.parent);
                u
            })
            .collect();
        for (_, unit) in m.variants.iter_mut().chain(&mut m.doc_toks) {
            *unit = place[*unit as usize];
        }
        for (unit, _) in &mut m.doc_files {
            *unit = place[*unit as usize];
        }
        m.toks.sort_unstable();
        m.toks.dedup();
        m.variants.sort_unstable();
        m.variants.dedup();
        m.doc_toks.sort_unstable();
        m.doc_toks.dedup();
        m.strs.sort_unstable();
        m.strs.dedup();
        m.doc_files.sort_unstable();
        m.aliases.sort_unstable();
        m.aliases.dedup();
        self.out
    }
}

/// The maximal runs of characters of `text` that `word` takes, with their byte offsets.
fn runs(text: &str, word: impl Fn(char) -> bool) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut from = None;
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        match (word(c), from) {
            (true, None) => from = Some(i),
            (false, Some(f)) => {
                out.push((f, &text[f..i]));
                from = None;
            }
            _ => {}
        }
    }
    out
}

/// The path that `include_str!("path")` or
/// `include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/path"))` reads, as
/// [`Marks::doc_files`] holds it.
fn included(call: &ast::MacroCall) -> Option<String> {
    use SyntaxKind as K;
    let name = call.path()?.segment()?.name_ref()?;
    if name.text() != "include_str" {
        return None;
    }
    let toks: Vec<SyntaxToken> = call
        .token_tree()?
        .syntax()
        .descendants_with_tokens()
        .filter_map(|e| e.into_token())
        .filter(|t| !trivia(t.kind()))
        .collect();
    let lit = |t: &SyntaxToken| {
        ast::String::cast(t.clone()).and_then(|s| s.value().ok().map(|v| v.to_string()))
    };
    let texts: Vec<&str> = toks.iter().map(|t| t.text()).collect();
    match texts.as_slice() {
        ["(", _, ")"] if toks[1].kind() == K::STRING => lit(&toks[1]),
        [
            "(",
            "concat",
            "!",
            "(",
            "env",
            "!",
            "(",
            "\"CARGO_MANIFEST_DIR\"",
            ")",
            ",",
            _,
            ")",
            ")",
        ] => lit(&toks[10]).filter(|p| p.starts_with('/')),
        _ => None,
    }
}

/// The identifiers in the code that rustdoc tests in a documentation file, as
/// `#[doc = include_str!(..)]` reads it.
pub fn doc_file_names(text: &str) -> Vec<String> {
    doc_code(&[(0, text.to_string())])
}

/// The words after a code fence that leave the block Rust code that rustdoc tests.
const RUST_FENCE: &[&str] = &[
    "rust",
    "should_panic",
    "no_run",
    "compile_fail",
    "edition2015",
    "edition2018",
    "edition2021",
    "edition2024",
    "standalone_crate",
];

/// The identifiers in the code that rustdoc tests in a documentation text: the fenced blocks
/// that are Rust, and indented blocks. Sorted, without duplicates.
fn doc_code(doc: &[(u32, String)]) -> Vec<String> {
    let text: String = doc.iter().map(|(_, t)| format!("{t}\n")).collect();
    let mut code = String::new();
    // The fence that opened the block that the line is in, and whether the block is tested.
    let mut fence: Option<(String, bool)> = None;
    let mut blank = true;
    for line in text.lines() {
        // A `///` line starts with one space that is not part of the text; a line of a
        // block comment may start with ` * `.
        let line = line.trim_start().strip_prefix("* ").unwrap_or(line);
        let trimmed = line.trim_start();
        let ticks = trimmed.len() - trimmed.trim_start_matches(['`', '~']).len();
        match &fence {
            Some((open, tested)) => {
                if ticks >= open.len() && trimmed.starts_with(open.as_str()) {
                    fence = None;
                } else if *tested {
                    // A hidden line, `# use x;`, is code too.
                    let line = trimmed.strip_prefix("# ").unwrap_or(trimmed);
                    code.push_str(line);
                    code.push('\n');
                }
            }
            None if ticks >= 3 => {
                let info = &trimmed[ticks..];
                let mut words = info
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .map(|w| w.trim_matches(|c| c == '{' || c == '}' || c == '.'))
                    .filter(|w| !w.is_empty());
                let tested = words.all(|w| RUST_FENCE.contains(&w));
                fence = Some((trimmed[..ticks].to_string(), tested));
            }
            // An indented block after a blank line is code.
            None => {
                let indent = line.len() - trimmed.len();
                if indent >= 5 && (blank || !code.is_empty()) && !trimmed.is_empty() {
                    code.push_str(trimmed);
                    code.push('\n');
                }
            }
        }
        blank = trimmed.is_empty();
    }
    let mut names: Vec<String> = ident_tokens(&code)
        .into_iter()
        .map(|(_, n)| n.to_string())
        .collect();
    // Code with no identifier is still a test.
    if !code.trim().is_empty() {
        names.push("main".to_string());
    }
    names.sort_unstable();
    names.dedup();
    names
}
