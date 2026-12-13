//! Per-file facts for name resolution: a pure function of a `.rs` file's bytes, stored by blob
//! id like the outline. A record holds the file's scopes, `mod` declarations, `use` leaves,
//! definitions, impl headers, and the path and method-call sites with their enclosing item.
//!
//! Every table is a `Vec` of fixed-size rows. A name is a `u32` rank in the sorted name arena,
//! and a reference to a row is a `u32` index. `defs` and `uses` are sorted by their lookup key,
//! so the resolver finds a name with a binary search.

use std::{collections::BTreeMap, io};

use ra_ap_syntax::{
    AstNode, SourceFile, SyntaxKind, SyntaxNode, WalkEvent,
    ast::{self, HasGenericArgs, HasGenericParams, HasName, HasVisibility},
};

use crate::{
    codec::{Reader, Writer, invalid},
    outline::{EDITION, Kind, checked_text, line_starts, on_parse_stack, use_leaves},
};

const MAGIC: &[u8; 4] = b"NAFX";
const FORMAT: u8 = 1;

/// No row: the file's root scope has no parent, a glob has no name, and so on.
pub const NONE: u32 = u32::MAX;

/// A path as written: a run of [`Seg`] rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PathRef {
    pub start: u32,
    pub len: u32,
    pub flags: u8,
}

/// The path starts with `::`.
pub const ABSOLUTE: u8 = 1;
/// The path has a part that is not a name, such as `<T as Trait>::`.
pub const OPAQUE: u8 = 2;
/// The first segment is a generic parameter or a local binding of the enclosing item.
pub const HEAD_BOUND: u8 = 4;

/// One path segment: its name, and the 1-based line and 0-based byte column of its token.
/// `self`, `super`, `crate` and `Self` are names here; no identifier is spelled like them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seg {
    pub name: u32,
    pub line: u32,
    pub col: u32,
}

/// A place where names are declared: the file, an inline module, or a block with items.
/// A lookup that fails in a block goes on in its parent; one in a module does not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scope {
    pub parent: u32,
    pub module: bool,
    /// A macro call here may declare names that the record does not list.
    pub macros: bool,
    /// An inline module with a `#[path]` attribute: its `mod` declarations are not followed.
    pub path_attr: bool,
}

/// A `mod name;` declaration, with the name of its `#[path]` file if it has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModDecl {
    pub def: u32,
    pub path: u32,
    /// The path attribute could not be read, as under `cfg_attr`.
    pub opaque: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Vis {
    Private,
    Super,
    Crate,
    Pub,
    /// `pub(in path)`.
    In,
}

const VIS: [Vis; 5] = [Vis::Private, Vis::Super, Vis::Crate, Vis::Pub, Vis::In];

/// A definition. `defs` is sorted by `(owner + 1, scope, name)`, so the items of a scope come
/// first, each scope's by name, then the items of each [`Owner`] by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Def {
    /// The impl, trait, enum or struct that holds an associated item, variant or field.
    pub owner: u32,
    pub scope: u32,
    pub name: u32,
    pub kind: Kind,
    pub vis: Vis,
    pub flags: u8,
    pub line: u32,
    pub col: u32,
    /// The scope of an inline module; the [`Owner`] of a struct, enum, union or trait.
    pub link: u32,
    /// The target of a type alias, or the declared type of a field, when it is a plain path.
    pub path: PathRef,
}

/// A tuple or unit struct or variant: its name is also a value.
pub const CTOR: u8 = 1;
/// The item has a `#[cfg]` attribute.
pub const CFG: u8 = 2;
/// A function with a `self` parameter.
pub const METHOD: u8 = 4;
/// [`Def::path`] names a trait: the type is `dyn Trait` or `impl Trait`.
pub const DYN: u8 = 8;

/// One leaf of a `use` tree, or an `extern crate`. `uses` is sorted by `(scope, name)`; a glob
/// has the name [`NONE`], so the globs of a scope come last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Use {
    pub scope: u32,
    pub name: u32,
    pub vis: Vis,
    pub path: PathRef,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerKind {
    Impl,
    Trait,
    Enum,
    Struct,
}

const OWNER_KINDS: [OwnerKind; 4] = [
    OwnerKind::Impl,
    OwnerKind::Trait,
    OwnerKind::Enum,
    OwnerKind::Struct,
];

/// What holds associated items, variants or fields, and what `Self` names inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Owner {
    pub kind: OwnerKind,
    pub scope: u32,
    /// The definition of a trait, enum or struct. [`NONE`] for an impl.
    pub def: u32,
    /// The self type of an impl, when it is a plain path, references aside.
    pub self_path: PathRef,
    /// The trait of a trait impl.
    pub trait_path: PathRef,
    pub has_trait: bool,
    /// The trait of the impl has generic arguments, as `From<u8>`: a type can have several
    /// impls of it.
    pub trait_args: bool,
    pub line: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteKind {
    /// `path(..)`.
    Call,
    /// A path expression or pattern that is not called.
    Value,
    /// A path in a type, a struct literal or a struct pattern.
    Type,
    /// `receiver.name(..)`.
    Method,
}

const SITE_KINDS: [SiteKind; 4] = [
    SiteKind::Call,
    SiteKind::Value,
    SiteKind::Type,
    SiteKind::Method,
];

/// What a method call's receiver is, as far as the syntax declares it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recv {
    Other,
    /// Not a receiver: the site is a call read from the tokens of a macro's arguments, which
    /// the macro may use in any way.
    Tokens,
    /// `self`.
    SelfValue,
    /// `self.field`: [`Site::recv_path`] is the field's name.
    SelfField,
    /// A parameter or `let` with a declared type: [`Site::recv_path`] is the type's path.
    Typed,
    /// As [`Recv::Typed`], for `dyn Trait` and `impl Trait`: the path is the trait's.
    TypedDyn,
}

impl Recv {
    /// Whether [`Site::recv_path`] is stored.
    fn has_path(self) -> bool {
        matches!(self, Recv::SelfField | Recv::Typed | Recv::TypedDyn)
    }
}

const RECVS: [Recv; 6] = [
    Recv::Other,
    Recv::Tokens,
    Recv::SelfValue,
    Recv::SelfField,
    Recv::Typed,
    Recv::TypedDyn,
];

/// A use of a path, or a method call. `sites` is in file order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Site {
    /// The innermost definition around the site.
    pub owner: u32,
    pub scope: u32,
    /// The innermost [`Owner`] around the site: what `Self` is.
    pub within: u32,
    pub kind: SiteKind,
    pub path: PathRef,
    pub recv: Recv,
    pub recv_path: PathRef,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// Sorted, without duplicates. Raw prefixes are removed.
    pub names: Vec<String>,
    pub scopes: Vec<Scope>,
    pub mods: Vec<ModDecl>,
    pub defs: Vec<Def>,
    pub uses: Vec<Use>,
    pub owners: Vec<Owner>,
    pub sites: Vec<Site>,
    pub segs: Vec<Seg>,
}

impl Facts {
    /// The rank of a name in this file, if the file has it.
    pub fn sym(&self, name: &str) -> Option<u32> {
        self.names
            .binary_search_by(|n| n.as_str().cmp(name))
            .ok()
            .map(|i| i as u32)
    }

    pub fn name(&self, sym: u32) -> &str {
        &self.names[sym as usize]
    }

    pub fn segs(&self, p: PathRef) -> &[Seg] {
        &self.segs[p.start as usize..(p.start + p.len) as usize]
    }

    /// The definitions of `name` that `owner` holds, or with [`NONE`], that `scope` declares.
    pub fn defs_named(&self, owner: u32, scope: u32, name: u32) -> &[Def] {
        let key = |d: &Def| (d.owner.wrapping_add(1), d.scope, d.name);
        let want = (owner.wrapping_add(1), scope, name);
        let lo = self.defs.partition_point(|d| key(d) < want);
        let hi = self.defs.partition_point(|d| key(d) <= want);
        &self.defs[lo..hi]
    }

    /// The index of the first row of [`Facts::defs_named`].
    pub fn def_index(&self, defs: &[Def]) -> u32 {
        // `defs` is a subslice of `self.defs`.
        ((defs.as_ptr() as usize - self.defs.as_ptr() as usize) / size_of::<Def>()) as u32
    }

    /// The `use` leaves of `scope` that bind `name`; its globs with [`NONE`].
    pub fn uses_named(&self, scope: u32, name: u32) -> &[Use] {
        let lo = self
            .uses
            .partition_point(|u| (u.scope, u.name) < (scope, name));
        let hi = self
            .uses
            .partition_point(|u| (u.scope, u.name) <= (scope, name));
        &self.uses[lo..hi]
    }

    /// The nearest module scope at or above `scope`.
    pub fn module_of(&self, mut scope: u32) -> u32 {
        while !self.scopes[scope as usize].module {
            scope = self.scopes[scope as usize].parent;
        }
        scope
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.fixed(MAGIC);
        w.u8(FORMAT);
        w.strs(&self.names);
        w.varint(self.scopes.len() as u64);
        for s in &self.scopes {
            opt(&mut w, s.parent);
            w.u8(u8::from(s.module) | u8::from(s.macros) << 1 | u8::from(s.path_attr) << 2);
        }
        w.varint(self.mods.len() as u64);
        for m in &self.mods {
            w.varint(m.def.into());
            opt(&mut w, m.path);
            w.u8(m.opaque.into());
        }
        // The segments of the sites follow those of the other tables, in site order, so a
        // site's start is implied.
        let head = self
            .sites
            .first()
            .map_or(self.segs.len(), |s| s.path.start as usize);
        w.varint(self.segs.len() as u64);
        let mut line = 0u32;
        for s in &self.segs {
            w.varint(s.name.into());
            // Zigzag of the line's distance from the segment before.
            let d = i64::from(s.line) - i64::from(line);
            w.varint(((d << 1) ^ (d >> 63)) as u64);
            w.varint(s.col.into());
            line = s.line;
        }
        w.varint(head as u64);
        w.varint(self.defs.len() as u64);
        for d in &self.defs {
            opt(&mut w, d.owner);
            w.varint(d.scope.into());
            w.varint(d.name.into());
            w.u8(d.kind as u8);
            w.u8(d.vis as u8 | d.flags << 3);
            w.varint(d.line.into());
            w.varint(d.col.into());
            opt(&mut w, d.link);
            path(&mut w, d.path);
        }
        w.varint(self.uses.len() as u64);
        for u in &self.uses {
            w.varint(u.scope.into());
            opt(&mut w, u.name);
            w.u8(u.vis as u8);
            path(&mut w, u.path);
        }
        w.varint(self.owners.len() as u64);
        for o in &self.owners {
            w.u8(o.kind as u8 | u8::from(o.has_trait) << 3 | u8::from(o.trait_args) << 4);
            w.varint(o.scope.into());
            opt(&mut w, o.def);
            path(&mut w, o.self_path);
            path(&mut w, o.trait_path);
            w.varint(o.line.into());
        }
        w.varint(self.sites.len() as u64);
        for s in &self.sites {
            opt(&mut w, s.owner);
            w.varint(s.scope.into());
            opt(&mut w, s.within);
            w.u8(s.kind as u8 | (s.recv as u8) << 2 | s.path.flags << 5);
            w.varint(s.path.len.into());
            if s.recv.has_path() {
                w.varint(s.recv_path.len.into());
                w.u8(s.recv_path.flags);
            }
        }
        w.buf
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Facts> {
        let mut r = Reader::new(bytes);
        r.header(MAGIC, FORMAT)?;
        let mut f = Facts {
            names: r.strs()?,
            ..Facts::default()
        };
        for _ in 0..r.count()? {
            let (parent, bits) = (unopt(&mut r)?, r.u8()?);
            f.scopes.push(Scope {
                parent,
                module: bits & 1 != 0,
                macros: bits & 2 != 0,
                path_attr: bits & 4 != 0,
            });
        }
        for _ in 0..r.count()? {
            f.mods.push(ModDecl {
                def: r.u32()?,
                path: unopt(&mut r)?,
                opaque: r.u8()? != 0,
            });
        }
        let mut line = 0u32;
        for _ in 0..r.count()? {
            let name = r.u32()?;
            let z = r.varint()?;
            let d = (z >> 1) as i64 ^ -((z & 1) as i64);
            line = u32::try_from(i64::from(line) + d).map_err(|_| invalid("line out of range"))?;
            let col = r.u32()?;
            f.segs.push(Seg { name, line, col });
        }
        let mut next = r.u32()?;
        for _ in 0..r.count()? {
            let (owner, scope, name) = (unopt(&mut r)?, r.u32()?, r.u32()?);
            let kind = Kind::from_u8(r.u8()?)?;
            let bits = r.u8()?;
            f.defs.push(Def {
                owner,
                scope,
                name,
                kind,
                vis: *pick(&VIS, bits & 7)?,
                flags: bits >> 3,
                line: r.u32()?,
                col: r.u32()?,
                link: unopt(&mut r)?,
                path: unpath(&mut r)?,
            });
        }
        for _ in 0..r.count()? {
            f.uses.push(Use {
                scope: r.u32()?,
                name: unopt(&mut r)?,
                vis: *pick(&VIS, r.u8()?)?,
                path: unpath(&mut r)?,
            });
        }
        for _ in 0..r.count()? {
            let bits = r.u8()?;
            f.owners.push(Owner {
                kind: *pick(&OWNER_KINDS, bits & 7)?,
                has_trait: bits & 8 != 0,
                trait_args: bits & 16 != 0,
                scope: r.u32()?,
                def: unopt(&mut r)?,
                self_path: unpath(&mut r)?,
                trait_path: unpath(&mut r)?,
                line: r.u32()?,
            });
        }
        for _ in 0..r.count()? {
            let (owner, scope, within, bits) = (unopt(&mut r)?, r.u32()?, unopt(&mut r)?, r.u8()?);
            let mut run = |len: u32, flags: u8| {
                let p = PathRef {
                    start: next,
                    len,
                    flags,
                };
                next = next.saturating_add(len);
                p
            };
            let recv = *pick(&RECVS, (bits >> 2) & 7)?;
            let path = run(r.u32()?, bits >> 5);
            let recv_path = match recv.has_path() {
                true => run(r.u32()?, r.u8()?),
                false => PathRef::default(),
            };
            f.sites.push(Site {
                owner,
                scope,
                within,
                kind: *pick(&SITE_KINDS, bits & 3)?,
                path,
                recv,
                recv_path,
            });
        }
        r.finish()?;
        f.check()?;
        Ok(f)
    }

    /// Checks every index of a decoded record, so that the resolver can index without checks.
    fn check(&self) -> io::Result<()> {
        let bad = || invalid("facts index out of range");
        let (names, scopes) = (self.names.len() as u32, self.scopes.len() as u32);
        let (defs, owners) = (self.defs.len() as u32, self.owners.len() as u32);
        let in_or_none = |v: u32, n: u32| v == NONE || v < n;
        let path_ok = |p: PathRef| {
            p.start
                .checked_add(p.len)
                .is_some_and(|end| end as usize <= self.segs.len())
        };
        let ok = self.scopes.first().is_some_and(|s| s.module && s.parent == NONE)
            // A parent comes before its children, so a walk up ends.
            && self.scopes.iter().enumerate().skip(1).all(|(i, s)| (s.parent as usize) < i)
            && self.segs.iter().all(|s| s.name < names)
            && self.mods.iter().all(|m| m.def < defs && in_or_none(m.path, names))
            && self.defs.iter().all(|d| {
                let links = if d.kind == Kind::Mod { scopes } else { owners };
                in_or_none(d.owner, owners)
                    && d.scope < scopes
                    && d.name < names
                    && in_or_none(d.link, links)
                    && path_ok(d.path)
            })
            && self
                .uses
                .iter()
                .all(|u| u.scope < scopes && in_or_none(u.name, names) && path_ok(u.path))
            && self.owners.iter().all(|o| {
                o.scope < scopes
                    && in_or_none(o.def, defs)
                    && path_ok(o.self_path)
                    && path_ok(o.trait_path)
            })
            && self.sites.iter().all(|s| {
                in_or_none(s.owner, defs)
                    && s.scope < scopes
                    && in_or_none(s.within, owners)
                    && path_ok(s.path)
                    && path_ok(s.recv_path)
            });
        if ok { Ok(()) } else { Err(bad()) }
    }
}

/// An index or [`NONE`], as a varint: zero is [`NONE`].
fn opt(w: &mut Writer, v: u32) {
    w.varint(u64::from(v.wrapping_add(1)));
}

fn unopt(r: &mut Reader) -> io::Result<u32> {
    Ok(r.u32()?.wrapping_sub(1))
}

fn path(w: &mut Writer, p: PathRef) {
    w.varint(p.len.into());
    if p.len != 0 {
        w.varint(p.start.into());
        w.u8(p.flags);
    }
}

fn unpath(r: &mut Reader) -> io::Result<PathRef> {
    let len = r.u32()?;
    Ok(match len {
        0 => PathRef::default(),
        _ => PathRef {
            len,
            start: r.u32()?,
            flags: r.u8()?,
        },
    })
}

fn pick<T>(all: &[T], v: u8) -> io::Result<&T> {
    all.get(usize::from(v))
        .ok_or_else(|| invalid("unknown facts tag"))
}

/// The facts of a file, with the checks and the errors of [`crate::outline::parse`].
pub fn parse(bytes: &[u8]) -> io::Result<Facts> {
    parse_text(&checked_text(bytes)?)
}

/// The facts of text that [`checked_text`] gave.
pub fn parse_text(text: &str) -> io::Result<Facts> {
    on_parse_stack(|| build(text))
}

fn build(text: &str) -> Facts {
    let file = SourceFile::parse(text, EDITION).tree();
    let mut x = Extract {
        line_starts: line_starts(text),
        shift: 0,
        macro_depth: 0,
        names: BTreeMap::new(),
        out: Facts::default(),
        site_segs: Vec::new(),
        scopes: vec![0],
        owners: Vec::new(),
        defs: Vec::new(),
        bound: Vec::new(),
        locals: Vec::new(),
        frames: Vec::new(),
    };
    x.out.scopes.push(Scope {
        parent: NONE,
        module: true,
        macros: false,
        path_attr: false,
    });
    x.walk(file.syntax());
    x.finish()
}

/// The standard macros whose arguments are expressions. `matches!` is not one: its second
/// argument is a pattern, where a name can be a binding.
const EXPR_MACROS: [&str; 20] = [
    "assert",
    "assert_eq",
    "assert_ne",
    "dbg",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "eprint",
    "eprintln",
    "format",
    "format_args",
    "panic",
    "print",
    "println",
    "todo",
    "unimplemented",
    "unreachable",
    "vec",
    "write",
    "writeln",
];

/// How deep standard macros in the arguments of standard macros are parsed; deeper ones are
/// read as tokens.
const MAX_MACRO_DEPTH: u32 = 8;

/// The text before the arguments of a macro, when they are parsed as a call's.
const ARGS_PREFIX: &str = "fn f(){f(";

#[derive(PartialEq)]
enum Descend {
    Yes,
    No,
}

/// What entering a node pushed, to pop when the walk leaves it.
struct Frame {
    node: SyntaxNode,
    scope: bool,
    owner: bool,
    def: bool,
    bound: usize,
    locals: bool,
}

/// A local binding name of a function, how often the function binds it, and its declared
/// type if it is bound once, by a parameter or a `let`.
struct Local {
    name: String,
    count: u32,
    ty: Option<ast::Type>,
}

struct Extract {
    line_starts: Vec<u32>,
    /// What to add to an offset of the tree in hand to get the file's: not zero inside the
    /// arguments of a macro call, which are parsed apart.
    shift: i64,
    /// How many macro calls deep the tree in hand is.
    macro_depth: u32,
    /// Name to provisional id, in order of first use. [`Extract::finish`] ranks them.
    names: BTreeMap<String, u32>,
    out: Facts,
    /// The segments of the sites, apart until [`Extract::finish`] puts them last.
    site_segs: Vec<Seg>,
    scopes: Vec<u32>,
    owners: Vec<u32>,
    defs: Vec<u32>,
    /// The generic parameters in scope.
    bound: Vec<String>,
    /// The bindings of each enclosing item with a body, sorted by name.
    locals: Vec<Vec<Local>>,
    frames: Vec<Frame>,
}

impl Extract {
    fn sym(&mut self, name: &str) -> u32 {
        let name = name.strip_prefix("r#").unwrap_or(name);
        let next = self.names.len() as u32;
        *self.names.entry(name.to_string()).or_insert(next)
    }

    fn scope(&self) -> u32 {
        *self.scopes.last().expect("the file scope")
    }

    fn pos(&self, offset: u32) -> (u32, u32) {
        let offset = (i64::from(offset) + self.shift) as u32;
        let line = self.line_starts.partition_point(|&s| s <= offset);
        (line as u32, offset - self.line_starts[line - 1])
    }

    fn seg(&mut self, name: &str, node: &SyntaxNode) -> Seg {
        let (line, col) = self.pos(node.text_range().start().into());
        Seg {
            name: self.sym(name),
            line,
            col,
        }
    }

    /// Walks a tree, in preorder. In the arguments of a macro, `name = value` names a format
    /// argument: the name is no path.
    fn walk(&mut self, root: &SyntaxNode) {
        use SyntaxKind as K;
        let named_arg = |node: &SyntaxNode| {
            node.kind() == K::PATH_EXPR
                && node.parent().is_some_and(|p| {
                    p.kind() == K::BIN_EXPR
                        && p.parent().as_ref() == Some(root)
                        && p.first_child().as_ref() == Some(node)
                        && p.children_with_tokens().any(|t| t.kind() == K::EQ)
                })
        };
        let mut walk = root.preorder();
        while let Some(event) = walk.next() {
            match event {
                WalkEvent::Enter(node) => {
                    if (self.shift != 0 && named_arg(&node)) || self.enter(&node) == Descend::No {
                        walk.skip_subtree();
                    }
                }
                WalkEvent::Leave(node) => self.leave(&node),
            }
        }
    }

    /// The calls in the arguments of a macro call. The arguments of a standard macro that
    /// takes expressions are parsed as expressions, and read as code. Of any other macro,
    /// each `name(` and `.name(` is a site that only says that it is there
    /// ([`Recv::Tokens`]): the macro may use the tokens in any way.
    fn macro_args(&mut self, call: &SyntaxNode, in_items: bool) {
        use SyntaxKind as K;
        let Some(tree) = call.children().find(|n| n.kind() == K::TOKEN_TREE) else {
            return;
        };
        let name = ast::MacroCall::cast(call.clone())
            .and_then(|c| c.path()?.segment()?.name_ref())
            .map(|n| n.text().to_string());
        let text = tree.text().to_string();
        // Each level parses its text again: a bound keeps the work linear in the file.
        let exprs = !in_items
            && self.macro_depth < MAX_MACRO_DEPTH
            && name.is_some_and(|n| EXPR_MACROS.contains(&n.as_str()));
        if exprs
            && text.len() >= 2
            && text.is_char_boundary(1)
            && text.is_char_boundary(text.len() - 1)
        {
            let source = format!("{ARGS_PREFIX}{});}}", &text[1..text.len() - 1]);
            let parse = SourceFile::parse(&source, EDITION);
            let args = parse
                .tree()
                .syntax()
                .descendants()
                .find(|n| n.kind() == K::ARG_LIST);
            if let (true, Some(args)) = (parse.errors().is_empty(), args) {
                let start: u32 = tree.text_range().start().into();
                let shift = self.shift;
                self.shift += i64::from(start) + 1 - ARGS_PREFIX.len() as i64;
                // The bindings of the arguments, as of a closure in them, with those around.
                let mut bindings = locals(&args);
                if let Some(outer) = self.locals.last() {
                    bindings.extend(outer.iter().map(|l| Local {
                        name: l.name.clone(),
                        count: l.count,
                        ty: l.ty.clone(),
                    }));
                    bindings.sort_by(|a, b| a.name.cmp(&b.name));
                    bindings.dedup_by(|b, a| {
                        let same = a.name == b.name;
                        if same {
                            a.count += b.count;
                        }
                        same
                    });
                }
                self.locals.push(bindings);
                self.macro_depth += 1;
                self.walk(&args);
                self.macro_depth -= 1;
                self.locals.pop();
                self.shift = shift;
                return;
            }
        }
        let tokens: Vec<_> = tree
            .descendants_with_tokens()
            .filter_map(|t| t.into_token())
            .filter(|t| !matches!(t.kind(), K::WHITESPACE | K::COMMENT))
            .collect();
        for (i, t) in tokens.iter().enumerate() {
            let called = tokens.get(i + 1).is_some_and(|n| n.kind() == K::L_PAREN);
            if t.kind() != K::IDENT || !called {
                continue;
            }
            let before = i.checked_sub(1).map(|j| tokens[j].kind());
            let kind = match before {
                Some(K::FN_KW) => continue,
                Some(K::DOT) => SiteKind::Method,
                _ => SiteKind::Call,
            };
            let (line, col) = self.pos(t.text_range().start().into());
            let seg = Seg {
                name: self.sym(t.text()),
                line,
                col,
            };
            let path = self.store(vec![seg], 0, true);
            self.site(kind, path, Recv::Tokens, PathRef::default());
        }
    }

    /// The `mod name;` declarations at the top of the braces of a macro call in item position,
    /// as `cfg_unix! { mod sys; }`. They are taken as declared where the call is: a macro
    /// that takes items gives them back in place. The resolver uses one only if its file is
    /// where a declaration at that place puts it.
    fn macro_mods(&mut self, call: &SyntaxNode) {
        use SyntaxKind as K;
        let Some(tree) = call.children().find(|n| n.kind() == K::TOKEN_TREE) else {
            return;
        };
        if tree.first_token().is_none_or(|t| t.kind() != K::L_CURLY) {
            return;
        }
        // The item so far: its visibility text, whether an attribute may move it, and the
        // `mod` keyword with the name after it.
        let (mut vis, mut opaque, mut name) = (String::new(), false, None);
        let mut after_mod = false;
        for part in tree.children_with_tokens() {
            let text = || part.to_string().split_whitespace().collect::<String>();
            match part.kind() {
                K::WHITESPACE | K::COMMENT | K::L_CURLY | K::R_CURLY => continue,
                K::PUB_KW => vis = "pub".to_string(),
                K::TOKEN_TREE if vis == "pub" && text().starts_with('(') => vis += &text(),
                K::TOKEN_TREE if text().starts_with("[path") || text().starts_with("[cfg_attr") => {
                    opaque = true
                }
                K::MOD_KW => after_mod = true,
                K::IDENT if after_mod && name.is_none() => name = part.into_token(),
                K::SEMICOLON => {
                    if let (true, Some(token)) = (after_mod, name.take()) {
                        let (line, col) = self.pos(token.text_range().start().into());
                        let def = self.out.defs.len() as u32;
                        let (scope, name) = (self.scope(), self.sym(token.text()));
                        self.out.defs.push(Def {
                            owner: NONE,
                            scope,
                            name,
                            kind: Kind::Mod,
                            vis: vis_of(&vis),
                            flags: CFG,
                            line,
                            col,
                            link: NONE,
                            path: PathRef::default(),
                        });
                        self.out.mods.push(ModDecl {
                            def,
                            path: NONE,
                            opaque,
                        });
                    }
                    (vis, opaque, after_mod) = (String::new(), false, false);
                }
                K::TOKEN_TREE if text().starts_with('{') => {
                    (vis, opaque, after_mod, name) = (String::new(), false, false, None);
                }
                K::TOKEN_TREE | K::POUND => {}
                // Any other token: not a plain `mod name;`.
                _ if after_mod => (after_mod, name) = (false, None),
                _ => vis.clear(),
            }
        }
    }

    fn frame(&mut self, node: &SyntaxNode) -> &mut Frame {
        if self.frames.last().is_none_or(|f| f.node != *node) {
            self.frames.push(Frame {
                node: node.clone(),
                scope: false,
                owner: false,
                def: false,
                bound: self.bound.len(),
                locals: false,
            });
        }
        self.frames.last_mut().expect("pushed")
    }

    fn leave(&mut self, node: &SyntaxNode) {
        if self.frames.last().is_none_or(|f| f.node != *node) {
            return;
        }
        let f = self.frames.pop().expect("checked");
        if f.scope {
            self.scopes.pop();
        }
        if f.owner {
            self.owners.pop();
        }
        if f.def {
            self.defs.pop();
        }
        if f.locals {
            self.locals.pop();
        }
        self.bound.truncate(f.bound);
    }

    fn push_scope(&mut self, node: &SyntaxNode, module: bool, path_attr: bool) -> u32 {
        let scope = self.out.scopes.len() as u32;
        self.out.scopes.push(Scope {
            parent: self.scope(),
            module,
            macros: false,
            path_attr,
        });
        self.scopes.push(scope);
        self.frame(node).scope = true;
        scope
    }

    /// Adds a definition named by `name`, in the current scope or owner. Returns its
    /// provisional index.
    fn def(&mut self, kind: Kind, name: Option<SyntaxNode>, node: &SyntaxNode, owned: bool) -> u32 {
        let (text, at) = match &name {
            Some(n) => (n.text().to_string(), n),
            None => ("_".to_string(), node),
        };
        let seg = self.seg(&text, at);
        let vis = match (owned, ast::AnyHasVisibility::cast(node.clone())) {
            (false, Some(v)) => visibility(v.visibility()),
            _ => Vis::Pub,
        };
        let flags = if attrs(node).any(|a| a.starts_with("#[cfg(")) {
            CFG
        } else {
            0
        };
        self.out.defs.push(Def {
            owner: match owned {
                true => self.owners.last().copied().unwrap_or(NONE),
                false => NONE,
            },
            scope: self.scope(),
            name: seg.name,
            kind,
            vis,
            flags,
            line: seg.line,
            col: seg.col,
            link: NONE,
            path: PathRef::default(),
        });
        self.out.defs.len() as u32 - 1
    }

    /// Makes `def` the owner of the sites below `node`, and its generic parameters bound.
    fn open(&mut self, node: &SyntaxNode, def: u32) {
        self.defs.push(def);
        self.frame(node).def = true;
        self.bind_generics(node);
    }

    fn bind_generics(&mut self, node: &SyntaxNode) {
        self.frame(node);
        let Some(list) =
            ast::AnyHasGenericParams::cast(node.clone()).and_then(|n| n.generic_param_list())
        else {
            return;
        };
        for p in list.generic_params() {
            let name = match p {
                ast::GenericParam::TypeParam(p) => p.name(),
                ast::GenericParam::ConstParam(p) => p.name(),
                ast::GenericParam::LifetimeParam(_) => None,
            };
            if let Some(n) = name {
                self.bound.push(unraw(n.text()).to_string());
            }
        }
    }

    fn open_owner(&mut self, node: &SyntaxNode, owner: Owner) {
        self.out.owners.push(owner);
        self.owners.push(self.out.owners.len() as u32 - 1);
        self.frame(node).owner = true;
    }

    fn owner(&self, kind: OwnerKind, def: u32, node: &SyntaxNode) -> Owner {
        Owner {
            kind,
            scope: self.scope(),
            def,
            self_path: PathRef::default(),
            trait_path: PathRef::default(),
            has_trait: false,
            trait_args: false,
            line: self.pos(node.text_range().start().into()).0,
        }
    }

    /// Whether the node is an associated item, a variant or a field of the innermost owner.
    fn owned(&self, node: &SyntaxNode) -> bool {
        node.parent().is_some_and(|p| {
            matches!(
                p.kind(),
                SyntaxKind::ASSOC_ITEM_LIST
                    | SyntaxKind::VARIANT_LIST
                    | SyntaxKind::RECORD_FIELD_LIST
            ) && p.parent().is_some_and(|pp| {
                // A field of a variant is not listed: the enum owns variants only.
                self.frames
                    .iter()
                    .rev()
                    .find(|f| f.owner)
                    .is_some_and(|f| f.node == pp)
            })
        })
    }

    fn enter(&mut self, node: &SyntaxNode) -> Descend {
        use SyntaxKind as K;
        let name = || node.children().find(|n| n.kind() == K::NAME);
        match node.kind() {
            K::MODULE => {
                let Some(name) = name() else {
                    return Descend::No;
                };
                let def = self.def(Kind::Mod, Some(name), node, false);
                let path = attrs(node).find_map(|a| path_attr(&a));
                if node.children().any(|n| n.kind() == K::ITEM_LIST) {
                    let scope = self.push_scope(node, true, path.is_some());
                    self.out.defs[def as usize].link = scope;
                } else {
                    let (path, opaque) = match path {
                        Some(Some(p)) => (self.sym_exact(&p), false),
                        Some(None) => (NONE, true),
                        None => (NONE, false),
                    };
                    self.out.mods.push(ModDecl { def, path, opaque });
                }
            }
            K::FN | K::CONST | K::STATIC => {
                let kind = match node.kind() {
                    K::FN => Kind::Fn,
                    K::CONST => Kind::Const,
                    _ => Kind::Static,
                };
                let def = self.def(kind, name(), node, self.owned(node));
                if ast::Fn::cast(node.clone())
                    .and_then(|f| f.param_list())
                    .is_some_and(|p| p.self_param().is_some())
                {
                    self.out.defs[def as usize].flags |= METHOD;
                }
                self.open(node, def);
                self.locals.push(locals(node));
                self.frame(node).locals = true;
            }
            K::STRUCT | K::UNION | K::ENUM | K::TRAIT => {
                let Some(name) = name() else {
                    return Descend::No;
                };
                let (kind, owner) = match node.kind() {
                    K::STRUCT => (Kind::Struct, OwnerKind::Struct),
                    K::UNION => (Kind::Union, OwnerKind::Struct),
                    K::ENUM => (Kind::Enum, OwnerKind::Enum),
                    _ => (Kind::Trait, OwnerKind::Trait),
                };
                let def = self.def(kind, Some(name), node, false);
                if ast::Struct::cast(node.clone())
                    .is_some_and(|s| !matches!(s.kind(), ast::StructKind::Record(_)))
                {
                    self.out.defs[def as usize].flags |= CTOR;
                }
                self.open(node, def);
                let owner = self.owner(owner, def, node);
                self.out.defs[def as usize].link = self.out.owners.len() as u32;
                self.open_owner(node, owner);
            }
            K::VARIANT => {
                if let Some(name) = name().filter(|_| self.owned(node)) {
                    let def = self.def(Kind::Variant, Some(name), node, true);
                    let record = node.children().any(|n| n.kind() == K::RECORD_FIELD_LIST);
                    self.out.defs[def as usize].flags |= if record { 0 } else { CTOR };
                }
            }
            K::RECORD_FIELD => {
                if let Some(name) = name().filter(|_| self.owned(node)) {
                    let def = self.def(Kind::Field, Some(name), node, true);
                    let ty = ast::RecordField::cast(node.clone()).and_then(|f| f.ty());
                    let (path, dynamic) = self.type_path(ty, false);
                    let d = &mut self.out.defs[def as usize];
                    d.path = path;
                    d.flags |= if dynamic { DYN } else { 0 };
                }
            }
            K::TYPE_ALIAS => {
                let Some(name) = name() else {
                    return Descend::No;
                };
                let def = self.def(Kind::Type, Some(name), node, self.owned(node));
                self.open(node, def);
                let ty = ast::TypeAlias::cast(node.clone()).and_then(|t| t.ty());
                self.out.defs[def as usize].path = match ty {
                    Some(ast::Type::PathType(p)) => self.path_of(p.path(), false, false),
                    _ => PathRef::default(),
                };
            }
            K::IMPL => {
                self.bind_generics(node);
                let mut owner = self.owner(OwnerKind::Impl, NONE, node);
                if let Some(it) = ast::Impl::cast(node.clone()) {
                    owner.has_trait = it.for_token().is_some();
                    owner.self_path = self.type_path(it.self_ty(), false).0;
                    owner.trait_path = match it.trait_() {
                        Some(ast::Type::PathType(p)) => {
                            owner.trait_args = p
                                .path()
                                .and_then(|p| p.segment())
                                .is_some_and(|s| s.generic_arg_list().is_some());
                            self.path_of(p.path(), false, false)
                        }
                        _ => PathRef::default(),
                    };
                }
                self.open_owner(node, owner);
            }
            K::MACRO_RULES | K::MACRO_DEF => {
                let kind = match node.kind() {
                    K::MACRO_RULES => Kind::MacroRules,
                    _ => Kind::Macro,
                };
                if let Some(name) = name() {
                    self.def(kind, Some(name), node, false);
                }
                return Descend::No;
            }
            K::MACRO_CALL => {
                let in_items = node.parent().is_some_and(|p| {
                    matches!(
                        p.kind(),
                        K::SOURCE_FILE | K::ITEM_LIST | K::MACRO_ITEMS | K::EXTERN_ITEM_LIST
                    )
                });
                if in_items {
                    let scope = self.scope() as usize;
                    self.out.scopes[scope].macros = true;
                    self.macro_mods(node);
                }
                self.macro_args(node, in_items);
                return Descend::No;
            }
            K::USE => {
                if let Some(it) = ast::Use::cast(node.clone()) {
                    self.use_item(&it);
                }
                return Descend::No;
            }
            K::EXTERN_CRATE => {
                if let Some(it) = ast::ExternCrate::cast(node.clone()) {
                    self.extern_crate(&it);
                }
                return Descend::No;
            }
            K::BLOCK_EXPR => {
                let list = node.children().find(|n| n.kind() == K::STMT_LIST);
                let (items, macros) = list.map_or((false, false), |l| block_items(&l));
                if items || macros {
                    let scope = self.push_scope(node, false, false);
                    self.out.scopes[scope as usize].macros = macros;
                }
            }
            K::PATH if node.parent().is_none_or(|p| p.kind() != K::PATH) => self.path_site(node),
            K::METHOD_CALL_EXPR => {
                if let Some(call) = ast::MethodCallExpr::cast(node.clone()) {
                    self.method_site(&call);
                }
            }
            K::ATTR | K::VISIBILITY => return Descend::No,
            _ => {}
        }
        Descend::Yes
    }

    /// A name as written, quotes and all: the value of a `#[path]` attribute.
    fn sym_exact(&mut self, text: &str) -> u32 {
        let next = self.names.len() as u32;
        *self.names.entry(text.to_string()).or_insert(next)
    }

    fn use_item(&mut self, it: &ast::Use) {
        let Some(tree) = it.use_tree() else { return };
        let vis = visibility(it.visibility());
        let scope = self.scope();
        let mut leaves = Vec::new();
        use_leaves(&tree, &mut Vec::new(), &mut |paths, leaf| {
            leaves.push((paths.to_vec(), leaf.clone()));
        });
        for (paths, leaf) in leaves {
            let mut segs = Vec::new();
            let mut flags = 0;
            for p in &paths {
                flags |= self.segments(p, &mut segs);
            }
            // `a::{self}` imports `a`; a leading `self::` stays.
            let self_sym = self.sym("self");
            if segs.len() > 1 && segs.last().is_some_and(|s| s.name == self_sym) {
                segs.pop();
            }
            let glob = leaf.star_token().is_some();
            let name = match (glob, leaf.rename(), segs.last()) {
                (true, ..) => NONE,
                (false, Some(r), _) => match r.name() {
                    Some(n) => self.sym(n.text()),
                    // `as _` binds no name.
                    None => continue,
                },
                (false, None, Some(last)) => last.name,
                (false, None, None) => continue,
            };
            let path = self.store(segs, flags, false);
            self.out.uses.push(Use {
                scope,
                name,
                vis,
                path,
            });
        }
    }

    fn extern_crate(&mut self, it: &ast::ExternCrate) {
        let Some(name) = it.name_ref() else { return };
        let text = name.text().to_string();
        let seg = self.seg(&text, name.syntax());
        let bound = match it.rename() {
            Some(r) => match r.name() {
                Some(n) => self.sym(n.text()),
                None => return,
            },
            None => seg.name,
        };
        // `extern crate self as x` names this crate.
        let (seg, flags) = match text.as_str() {
            "self" => (
                Seg {
                    name: self.sym("crate"),
                    ..seg
                },
                0,
            ),
            _ => (seg, ABSOLUTE),
        };
        let path = self.store(vec![seg], flags, false);
        self.out.uses.push(Use {
            scope: self.scope(),
            name: bound,
            vis: visibility(it.visibility()),
            path,
        });
    }

    /// Appends the segments of a path to `out`. Returns its flags.
    fn segments(&mut self, path: &ast::Path, out: &mut Vec<Seg>) -> u8 {
        let mut flags = 0;
        for (i, s) in path.segments().enumerate() {
            if i == 0 && out.is_empty() && s.coloncolon_token().is_some() {
                flags |= ABSOLUTE;
            }
            let node = s.syntax();
            match s.kind() {
                Some(ast::PathSegmentKind::Name(n)) => {
                    let text = n.text().to_string();
                    out.push(self.seg(&text, n.syntax()));
                }
                Some(ast::PathSegmentKind::SelfKw) => out.push(self.seg("self", node)),
                Some(ast::PathSegmentKind::SuperKw) => out.push(self.seg("super", node)),
                Some(ast::PathSegmentKind::CrateKw) => out.push(self.seg("crate", node)),
                Some(ast::PathSegmentKind::SelfTypeKw) => out.push(self.seg("Self", node)),
                Some(ast::PathSegmentKind::Type { .. }) | None => flags |= OPAQUE,
            }
        }
        flags
    }

    fn store(&mut self, segs: Vec<Seg>, flags: u8, site: bool) -> PathRef {
        let to = match site {
            true => &mut self.site_segs,
            false => &mut self.out.segs,
        };
        let p = PathRef {
            start: to.len() as u32,
            len: segs.len() as u32,
            flags,
        };
        to.extend(segs);
        p
    }

    /// The stored path, with [`HEAD_BOUND`] if its first segment is a generic parameter, or
    /// with `value`, a local binding of an enclosing item.
    fn path_of(&mut self, path: Option<ast::Path>, value: bool, site: bool) -> PathRef {
        let Some(path) = path else {
            return PathRef::default();
        };
        let mut segs = Vec::new();
        let mut flags = self.segments(&path, &mut segs);
        if let Some(head) = path.first_segment().and_then(|s| s.name_ref())
            && flags & ABSOLUTE == 0
        {
            let text = head.text();
            let head = unraw(text);
            let local =
                value && segs.len() == 1 && self.locals.iter().any(|l| local(l, head).is_some());
            if local || self.bound.iter().any(|b| b == head) {
                flags |= HEAD_BOUND;
            }
        }
        self.store(segs, flags, site)
    }

    /// The path of a declared type, references and parentheses aside, and whether it names a
    /// trait (`dyn Trait`, `impl Trait`). Empty if the type is anything else.
    fn type_path(&mut self, ty: Option<ast::Type>, site: bool) -> (PathRef, bool) {
        let mut ty = ty;
        loop {
            ty = match ty {
                Some(ast::Type::RefType(r)) => r.ty(),
                Some(ast::Type::ParenType(p)) => p.ty(),
                other => break ty = other,
            };
        }
        let bound = |list: Option<ast::TypeBoundList>| {
            let mut bounds = list?.bounds();
            match (bounds.next()?.ty()?, bounds.next()) {
                (ast::Type::PathType(p), None) => p.path(),
                _ => None,
            }
        };
        match ty {
            Some(ast::Type::PathType(p)) => (self.path_of(p.path(), false, site), false),
            Some(ast::Type::DynTraitType(d)) => {
                (self.path_of(bound(d.type_bound_list()), false, site), true)
            }
            Some(ast::Type::ImplTraitType(d)) => {
                (self.path_of(bound(d.type_bound_list()), false, site), true)
            }
            _ => (PathRef::default(), false),
        }
    }

    fn site(&mut self, kind: SiteKind, path: PathRef, recv: Recv, recv_path: PathRef) {
        self.out.sites.push(Site {
            owner: self.defs.last().copied().unwrap_or(NONE),
            scope: self.scope(),
            within: self.owners.last().copied().unwrap_or(NONE),
            kind,
            path,
            recv,
            recv_path,
        });
    }

    fn path_site(&mut self, node: &SyntaxNode) {
        use SyntaxKind as K;
        let Some(parent) = node.parent() else { return };
        let kind = match parent.kind() {
            K::PATH_EXPR => {
                let called = parent.parent().is_some_and(|c| {
                    c.kind() == K::CALL_EXPR && c.first_child().is_some_and(|f| f == parent)
                });
                if called {
                    SiteKind::Call
                } else {
                    SiteKind::Value
                }
            }
            K::TUPLE_STRUCT_PAT | K::PATH_PAT => SiteKind::Value,
            K::PATH_TYPE | K::RECORD_EXPR | K::RECORD_PAT => SiteKind::Type,
            _ => return,
        };
        let value = matches!(parent.kind(), K::PATH_EXPR);
        let Some(path) = ast::Path::cast(node.clone()) else {
            return;
        };
        // `self` alone is the receiver, and `Self` alone names no item by a path.
        let lone_keyword = path.qualifier().is_none()
            && path.segment().is_some_and(|s| {
                !matches!(s.kind(), Some(ast::PathSegmentKind::Name(_)))
                    && s.coloncolon_token().is_none()
            });
        if lone_keyword {
            return;
        }
        let segs = self.site_segs.len();
        let path = self.path_of(Some(path), value, true);
        // A local binding that is not called is no use of an item.
        if path.flags & HEAD_BOUND != 0 && path.len == 1 && kind == SiteKind::Value {
            self.site_segs.truncate(segs);
            return;
        }
        if path.len != 0 {
            self.site(kind, path, Recv::Other, PathRef::default());
        }
    }

    fn method_site(&mut self, call: &ast::MethodCallExpr) {
        let Some(name) = call.name_ref() else { return };
        let seg = self.seg(name.text(), name.syntax());
        let path = self.store(vec![seg], 0, true);
        let mut receiver = call.receiver();
        while let Some(ast::Expr::ParenExpr(p)) = receiver {
            receiver = p.expr();
        }
        let single = |e: &ast::PathExpr| {
            let p = e.path()?;
            match (p.qualifier(), p.segment()?.kind()?) {
                (None, kind) => Some(kind),
                _ => None,
            }
        };
        let typed_self = self
            .locals
            .last()
            .is_some_and(|l| local(l, "self").is_some());
        let (recv, recv_path) = match receiver {
            _ if typed_self => (Recv::Other, PathRef::default()),
            Some(ast::Expr::PathExpr(e)) => match single(&e) {
                Some(ast::PathSegmentKind::SelfKw) => (Recv::SelfValue, PathRef::default()),
                Some(ast::PathSegmentKind::Name(n)) => {
                    let text = n.text();
                    let ty = self
                        .locals
                        .last()
                        .and_then(|l| local(l, unraw(text)))
                        .filter(|l| l.count == 1)
                        .and_then(|l| l.ty.clone());
                    match self.type_path(ty, true) {
                        (p, _) if p.len == 0 => (Recv::Other, p),
                        (p, true) => (Recv::TypedDyn, p),
                        (p, false) => (Recv::Typed, p),
                    }
                }
                _ => (Recv::Other, PathRef::default()),
            },
            Some(ast::Expr::FieldExpr(f)) => {
                let on_self = matches!(
                    f.expr(),
                    Some(ast::Expr::PathExpr(e))
                        if matches!(single(&e), Some(ast::PathSegmentKind::SelfKw))
                );
                match f.name_ref().filter(|_| on_self) {
                    Some(n) => {
                        let seg = self.seg(n.text(), n.syntax());
                        (Recv::SelfField, self.store(vec![seg], 0, true))
                    }
                    None => (Recv::Other, PathRef::default()),
                }
            }
            _ => (Recv::Other, PathRef::default()),
        };
        self.site(SiteKind::Method, path, recv, recv_path);
    }

    /// Ranks the names, sorts `defs` and `uses` by their keys, and puts the site segments last.
    fn finish(mut self) -> Facts {
        let mut rank = vec![0u32; self.names.len()];
        let mut names = Vec::with_capacity(self.names.len());
        for (i, (name, id)) in std::mem::take(&mut self.names).into_iter().enumerate() {
            rank[id as usize] = i as u32;
            names.push(name);
        }
        let mut f = self.out;
        f.names = names;
        let head = f.segs.len() as u32;
        f.segs.extend(self.site_segs);
        let sym = |s: u32| if s == NONE { NONE } else { rank[s as usize] };
        for s in &mut f.segs {
            s.name = sym(s.name);
        }
        for d in &mut f.defs {
            d.name = sym(d.name);
        }
        for u in &mut f.uses {
            u.name = sym(u.name);
        }
        for m in &mut f.mods {
            m.path = sym(m.path);
        }
        for s in &mut f.sites {
            s.path.start += head;
            if s.recv_path.len != 0 {
                s.recv_path.start += head;
            }
        }
        // Sort the definitions, then point every reference at the new places.
        let mut order: Vec<u32> = (0..f.defs.len() as u32).collect();
        order.sort_by_key(|&i| {
            let d = &f.defs[i as usize];
            (d.owner.wrapping_add(1), d.scope, d.name, i)
        });
        let mut place = vec![0u32; order.len()];
        for (new, &old) in order.iter().enumerate() {
            place[old as usize] = new as u32;
        }
        f.defs = order.iter().map(|&i| f.defs[i as usize]).collect();
        let moved = |d: u32| if d == NONE { NONE } else { place[d as usize] };
        for m in &mut f.mods {
            m.def = moved(m.def);
        }
        for o in &mut f.owners {
            o.def = moved(o.def);
        }
        for s in &mut f.sites {
            s.owner = moved(s.owner);
        }
        f.mods.sort_by_key(|m| m.def);
        f.uses.sort_by_key(|u| (u.scope, u.name));
        f
    }
}

fn unraw(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

fn local<'a>(locals: &'a [Local], name: &str) -> Option<&'a Local> {
    locals
        .binary_search_by(|l| l.name.as_str().cmp(name))
        .ok()
        .map(|i| &locals[i])
}

/// The names that the patterns under an item bind, sorted. A name bound once by a parameter
/// or a `let` carries its declared type.
fn locals(item: &SyntaxNode) -> Vec<Local> {
    let mut all: Vec<Local> = item
        .descendants()
        .filter_map(ast::IdentPat::cast)
        .filter_map(|p| {
            let name = unraw(p.name()?.text()).to_string();
            let parent = p.syntax().parent()?;
            let ty = match parent.kind() {
                SyntaxKind::PARAM => ast::Param::cast(parent)?.ty(),
                SyntaxKind::LET_STMT => ast::LetStmt::cast(parent)?.ty(),
                _ => None,
            };
            Some(Local { name, count: 1, ty })
        })
        .collect();
    // `self: Pin<&mut Self>`: the receiver is not a plain `Self`. It counts as a local.
    let typed_self = |p: ast::SelfParam| p.ty().is_some();
    if item
        .descendants()
        .filter_map(ast::SelfParam::cast)
        .any(typed_self)
    {
        all.push(Local {
            name: "self".to_string(),
            count: 1,
            ty: None,
        });
    }
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all.dedup_by(|b, a| {
        let same = a.name == b.name;
        if same {
            a.count += 1;
        }
        same
    });
    all
}

/// Whether a block declares items or imports, and whether a macro call in it may declare some.
fn block_items(list: &SyntaxNode) -> (bool, bool) {
    use SyntaxKind as K;
    let (mut items, mut macros) = (false, false);
    for child in list.children() {
        match child.kind() {
            K::USE
            | K::FN
            | K::STRUCT
            | K::ENUM
            | K::UNION
            | K::TRAIT
            | K::TYPE_ALIAS
            | K::CONST
            | K::STATIC
            | K::MODULE
            | K::EXTERN_CRATE => items = true,
            K::MACRO_CALL | K::EXPR_STMT | K::MACRO_EXPR => {
                let call = match child.kind() {
                    K::MACRO_CALL => Some(child),
                    _ => child
                        .descendants()
                        .take(3)
                        .find(|n| n.kind() == K::MACRO_CALL),
                };
                macros |= call.is_some_and(|c| declares_items(&c));
            }
            _ => {}
        }
    }
    (items, macros)
}

/// Whether the arguments of a macro call hold a keyword that starts an item.
fn declares_items(call: &SyntaxNode) -> bool {
    use SyntaxKind as K;
    call.descendants_with_tokens().any(|t| {
        matches!(
            t.kind(),
            K::FN_KW
                | K::STRUCT_KW
                | K::ENUM_KW
                | K::UNION_KW
                | K::TRAIT_KW
                | K::TYPE_KW
                | K::CONST_KW
                | K::STATIC_KW
                | K::MOD_KW
                | K::USE_KW
        )
    })
}

fn visibility(v: Option<ast::Visibility>) -> Vis {
    let Some(v) = v else { return Vis::Private };
    let text: String = v
        .syntax()
        .text()
        .to_string()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    vis_of(&text)
}

/// The visibility that a visibility's text without whitespace gives.
fn vis_of(text: &str) -> Vis {
    match text {
        "" => Vis::Private,
        "pub" => Vis::Pub,
        "pub(crate)" | "crate" => Vis::Crate,
        "pub(super)" => Vis::Super,
        "pub(self)" => Vis::Private,
        _ => Vis::In,
    }
}

/// The outer attributes of a node, without whitespace.
fn attrs(node: &SyntaxNode) -> impl Iterator<Item = String> {
    node.children()
        .filter(|n| n.kind() == SyntaxKind::ATTR)
        .map(|a| {
            a.text()
                .to_string()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect()
        })
}

/// For an attribute that sets or may set a module's path: the path, if it is a plain string.
fn path_attr(attr: &str) -> Option<Option<String>> {
    let plain = attr
        .strip_prefix("#[path=\"")
        .and_then(|rest| rest.strip_suffix("\"]"))
        .filter(|p| !p.contains(['"', '\\']));
    match plain {
        Some(p) => Some(Some(p.to_string())),
        None if attr.starts_with("#[path") || attr.contains("path=") => Some(None),
        None => None,
    }
}
