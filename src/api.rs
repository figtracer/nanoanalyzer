//! `api`: the public API of each library crate at two revisions, and the semver class of each
//! change, without a build.
//!
//! Three steps, each a function of the one before:
//!
//! 1. A [`Surface`] per `.rs` blob (store space `api`): for each item, field and variant, what
//!    its users can depend on: visibility, attributes (`doc(hidden)`, `non_exhaustive`,
//!    `derive`, `repr`, `must_use`, `deprecated`, `macro_export`), generic parameters, bounds,
//!    parameter and return types, qualifiers. Types are normalized text, with generic
//!    parameters named by their place, so that renaming `T` is no change. Rows are keyed by the
//!    place of the item's name, as the facts' definitions are.
//! 2. An [`Api`] per revision: the public paths of each library crate, from the crate root
//!    through `pub mod`, `pub use` (resolved by [`World`]) and glob re-exports, with the
//!    associated items, variants and trait impls of each public type.
//! 3. A [`Report`]: the two APIs merged by path, and each difference classified major, minor
//!    or unknown by a named rule. Unknown says why; it is never a guess.

use std::{collections::BTreeMap, io};

use ra_ap_syntax::{
    AstNode, SourceFile, SyntaxKind, SyntaxNode, SyntaxToken,
    ast::{self, HasGenericParams, HasName, HasTypeBounds, HasVisibility},
};

use crate::{
    codec::{Reader, Writer, invalid},
    facts::{NONE, Origins, OwnerKind, Run, Use, place},
    layout::TargetKind,
    outline::{EDITION, Kind, Norm, checked_text, line_starts, on_parse_stack},
    resolve::{DefId, Outcome, World},
    source::ObjectSource,
    store::Space,
    symtree::Index,
};

const MAGIC: &[u8; 4] = b"NAAP";
const FORMAT: u8 = 1;

/// Calls of macros nested deeper than this are not read as items.
const MAX_MACRO_DEPTH: u32 = 8;

// Row flags.
/// `#[doc(hidden)]`: not part of the public API.
pub const HIDDEN: u32 = 1;
pub const NON_EXHAUSTIVE: u32 = 1 << 1;
pub const MUST_USE: u32 = 1 << 2;
pub const DEPRECATED: u32 = 1 << 3;
/// Under `#[cfg(test)]`: never in the API.
pub const TEST: u32 = 1 << 4;
/// Under another `#[cfg(..)]`.
pub const CFG: u32 = 1 << 5;
/// A `macro_rules!` with `#[macro_export]`.
pub const EXPORTED: u32 = 1 << 6;
/// A trait item with a default: a body, or `= ..` for a type or a const.
pub const DEFAULT: u32 = 1 << 7;
pub const UNSAFE: u32 = 1 << 8;
pub const CONST: u32 = 1 << 9;
pub const ASYNC: u32 = 1 << 10;
/// A `static mut`.
pub const MUT: u32 = 1 << 11;
/// A tuple struct or variant.
pub const TUPLE: u32 = 1 << 12;
/// A unit struct or variant.
pub const UNIT: u32 = 1 << 13;
/// A negative impl, `impl !Send for T`.
pub const NEGATIVE: u32 = 1 << 14;
/// `pub`, without a restriction.
pub const PUBLIC: u32 = 1 << 15;
/// An item of an `extern` block.
pub const FOREIGN: u32 = 1 << 16;

/// A generic parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gen {
    pub kind: GenKind,
    pub name: u32,
    pub default: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum GenKind {
    Lifetime,
    Type,
    Const,
}

const GEN_KINDS: [GenKind; 3] = [GenKind::Lifetime, GenKind::Type, GenKind::Const];

/// A field of a struct, union or variant. A tuple field is named by its place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: u32,
    pub ty: u32,
    pub public: bool,
    pub hidden: bool,
}

/// An item, a variant, an associated item or an impl. A `use` row is a `use` item that is
/// hidden or under `cfg(test)`: its leaves are not re-exports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    /// The place of the name, as a facts definition has it; for an impl or a `use`, of the
    /// item's start.
    pub line: u32,
    pub col: u32,
    pub kind: Kind,
    pub flags: u32,
    pub name: u32,
    /// The enum, trait or impl that holds the row, or [`NONE`].
    pub parent: u32,
    pub gens: Run,
    /// Parameter types; [`Row::recv`] holds `self`.
    pub params: Run,
    /// Bounds as `left: bound` atoms, sorted: of the generic parameters and the `where`
    /// clause, a trait's supertraits (`Self: ..`), an associated type's bounds.
    pub bounds: Run,
    pub derives: Run,
    /// The parts of `#[repr(..)]`.
    pub repr: Run,
    pub fields: Run,
    /// The receiver of a method, or [`NONE`].
    pub recv: u32,
    /// The return type of a function; the type of a const, a static or a type alias; the self
    /// type of an impl; the discriminant of a variant. [`NONE`] if there is none.
    pub ty: u32,
    /// The ABI of a function; the trait of an impl, from its last path segment.
    pub abi: u32,
    /// For a `use` row, where the item ends.
    pub end: (u32, u32),
}

/// The surface of one file. Rows are in text order, a parent before its children.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Surface {
    pub names: Vec<String>,
    pub rows: Vec<Row>,
    /// The rows sorted by place, so that a lookup by place is a binary search. Not stored: in
    /// a file without expanded macro calls, the order of `rows`.
    pub by_place: Vec<u32>,
    pub gens: Vec<Gen>,
    pub fields: Vec<Field>,
    /// The names that runs of parameters, bounds, derives and reprs list.
    pub list: Vec<u32>,
}

impl Surface {
    pub fn text(&self, sym: u32) -> &str {
        match sym {
            NONE => "",
            s => &self.names[s as usize],
        }
    }

    pub fn run<'a, T>(&self, table: &'a [T], r: Run) -> &'a [T] {
        &table[r.start as usize..(r.start + r.len) as usize]
    }

    pub fn list(&self, r: Run) -> impl Iterator<Item = &str> + '_ {
        self.run(&self.list, r).iter().map(|&s| self.text(s))
    }

    fn row_by_place(&self, k: usize) -> &Row {
        &self.rows[self.by_place[k] as usize]
    }

    /// The row whose name is at `line` and `col`.
    pub fn at(&self, line: u32, col: u32) -> Option<u32> {
        let k = (self.by_place)
            .partition_point(|&i| place_of_row(&self.rows[i as usize]) < (line, col));
        let r = self.row_by_place(k.min(self.rows.len().saturating_sub(1)));
        let found = k < self.rows.len() && place_of_row(r) == (line, col) && r.kind != Kind::Use;
        found.then(|| self.by_place[k])
    }

    /// The impl rows that start on `line`, in the order of their places.
    pub fn impls_on(&self, line: u32) -> impl Iterator<Item = u32> + '_ {
        let k = (self.by_place).partition_point(|&i| self.rows[i as usize].line < line);
        (k..self.rows.len())
            .take_while(move |&k| self.row_by_place(k).line == line)
            .filter(move |&k| self.row_by_place(k).kind == Kind::Impl)
            .map(|k| self.by_place[k])
    }

    /// Whether a hidden or test-only `use` item holds the place.
    pub fn in_hidden_use(&self, line: u32, col: u32) -> bool {
        let k = (self.by_place)
            .partition_point(|&i| place_of_row(&self.rows[i as usize]) <= (line, col));
        (0..k)
            .rev()
            .take(64)
            .map(|k| self.row_by_place(k))
            .any(|r| r.kind == Kind::Use && (line, col) <= r.end)
    }

    /// The rows whose parent is `row`, in file order.
    pub fn children(&self, row: u32) -> impl Iterator<Item = u32> + '_ {
        (row + 1..self.rows.len() as u32).filter(move |&i| self.rows[i as usize].parent == row)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.fixed(MAGIC);
        w.u8(FORMAT);
        w.strs(&self.names);
        let opt = |w: &mut Writer, v: u32| w.varint(u64::from(v.wrapping_add(1)));
        let run = |w: &mut Writer, r: Run| {
            w.varint(r.start.into());
            w.varint(r.len.into());
        };
        w.varint(self.rows.len() as u64);
        for r in &self.rows {
            w.varint(r.line.into());
            w.varint(r.col.into());
            w.u8(r.kind as u8);
            w.varint(r.flags.into());
            opt(&mut w, r.name);
            opt(&mut w, r.parent);
            for run_ in [r.gens, r.params, r.bounds, r.derives, r.repr, r.fields] {
                run(&mut w, run_);
            }
            for s in [r.recv, r.ty, r.abi] {
                opt(&mut w, s);
            }
            w.varint(r.end.0.into());
            w.varint(r.end.1.into());
        }
        w.varint(self.gens.len() as u64);
        for g in &self.gens {
            w.u8(g.kind as u8 | u8::from(g.default) << 2);
            w.varint(g.name.into());
        }
        w.varint(self.fields.len() as u64);
        for f in &self.fields {
            w.varint(f.name.into());
            opt(&mut w, f.ty);
            w.u8(u8::from(f.public) | u8::from(f.hidden) << 1);
        }
        w.varint(self.list.len() as u64);
        for &s in &self.list {
            w.varint(s.into());
        }
        w.buf
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Surface> {
        let mut r = Reader::new(bytes);
        r.header(MAGIC, FORMAT)?;
        let names = r.strs()?;
        let n = names.len() as u32;
        let sym = |v: u32| match v {
            NONE => Ok(NONE),
            v if v < n => Ok(v),
            _ => Err(invalid("name out of range")),
        };
        let opt = |r: &mut Reader| -> io::Result<u32> { Ok((r.varint()? as u32).wrapping_sub(1)) };
        let run = |r: &mut Reader| -> io::Result<Run> {
            Ok(Run {
                start: r.u32()?,
                len: r.u32()?,
            })
        };
        let mut rows = Vec::with_capacity(r.count()?);
        for _ in 0..rows.capacity() {
            let (line, col) = (r.u32()?, r.u32()?);
            let kind = *crate::outline::KINDS
                .get(r.u8()? as usize)
                .ok_or_else(|| invalid("bad kind"))?;
            let flags = r.u32()?;
            let name = sym(opt(&mut r)?)?;
            let parent = opt(&mut r)?;
            let [gens, params, bounds, derives, repr, fields] = [
                run(&mut r)?,
                run(&mut r)?,
                run(&mut r)?,
                run(&mut r)?,
                run(&mut r)?,
                run(&mut r)?,
            ];
            let (recv, ty, abi) = (sym(opt(&mut r)?)?, sym(opt(&mut r)?)?, sym(opt(&mut r)?)?);
            let end = (r.u32()?, r.u32()?);
            rows.push(Row {
                line,
                col,
                kind,
                flags,
                name,
                parent,
                gens,
                params,
                bounds,
                derives,
                repr,
                fields,
                recv,
                ty,
                abi,
                end,
            });
        }
        let mut gens = Vec::with_capacity(r.count()?);
        for _ in 0..gens.capacity() {
            let b = r.u8()?;
            let kind = *GEN_KINDS
                .get((b & 3) as usize)
                .ok_or_else(|| invalid("bad generic"))?;
            gens.push(Gen {
                kind,
                default: b & 4 != 0,
                name: sym(r.u32()?)?,
            });
        }
        let mut fields = Vec::with_capacity(r.count()?);
        for _ in 0..fields.capacity() {
            let name = sym(r.u32()?)?;
            let ty = sym(opt(&mut r)?)?;
            let b = r.u8()?;
            fields.push(Field {
                name,
                ty,
                public: b & 1 != 0,
                hidden: b & 2 != 0,
            });
        }
        let mut list = Vec::with_capacity(r.count()?);
        for _ in 0..list.capacity() {
            list.push(sym(r.u32()?)?);
        }
        r.finish()?;
        let s = Surface {
            names,
            by_place: by_place(&rows),
            rows,
            gens,
            fields,
            list,
        };
        let fits = |run: Run, len: usize| (run.start as usize + run.len as usize) <= len;
        let ok = s.rows.iter().enumerate().all(|(i, r)| {
            (r.parent == NONE || (r.parent as usize) < i)
                && fits(r.gens, s.gens.len())
                && fits(r.fields, s.fields.len())
                && [r.params, r.bounds, r.derives, r.repr]
                    .iter()
                    .all(|&x| fits(x, s.list.len()))
        });
        if !ok {
            return Err(invalid("bad api record"));
        }
        Ok(s)
    }
}

/// The surface of a file's bytes.
pub fn parse(bytes: &[u8]) -> io::Result<Surface> {
    parse_text(&checked_text(bytes)?)
}

/// The surface of text that [`checked_text`] gave.
pub fn parse_text(text: &str) -> io::Result<Surface> {
    on_parse_stack(|| build(text, None, line_starts(text)))
}

/// The surface of a file's text with macro calls expanded in it, as
/// [`crate::facts::parse_expanded`] reads its facts.
pub fn parse_expanded(text: &str, origins: &Origins, line_starts: &[u32]) -> io::Result<Surface> {
    on_parse_stack(|| build(text, Some(origins), line_starts.to_vec()))
}

fn build(text: &str, origins: Option<&Origins>, line_starts: Vec<u32>) -> Surface {
    {
        let file = SourceFile::parse(text, EDITION).tree();
        let mut x = Extract {
            origins,
            line_starts,
            shift: 0,
            depth: 0,
            names: BTreeMap::new(),
            generics: Vec::new(),
            out: Surface::default(),
        };
        x.items(file.syntax(), NONE);
        x.finish()
    }
}

struct Extract<'o> {
    origins: Option<&'o Origins>,
    line_starts: Vec<u32>,
    /// The offset in the file of the tree being read: not 0 in the braces of a macro call.
    shift: i64,
    depth: u32,
    names: BTreeMap<String, u32>,
    /// The type and const parameters in scope, by place: `$0`, `$1`.
    generics: Vec<String>,
    out: Surface,
}

impl Extract<'_> {
    fn pos(&self, node: &SyntaxNode) -> (u32, u32) {
        let at = (i64::from(u32::from(node.text_range().start())) + self.shift) as u32;
        place(self.origins, &self.line_starts, at)
    }

    /// The place just after the node: after its last byte.
    fn end(&self, node: &SyntaxNode) -> (u32, u32) {
        let at = (i64::from(u32::from(node.text_range().end())) + self.shift) as u32;
        let (line, col) = place(self.origins, &self.line_starts, at.saturating_sub(1));
        (line, col + 1)
    }

    fn sym(&mut self, s: &str) -> u32 {
        let n = self.names.len() as u32;
        *self.names.entry(s.to_string()).or_insert(n)
    }

    /// The normalized text of a node, with the generic parameters in scope named by place.
    fn canon(&mut self, node: Option<&SyntaxNode>) -> u32 {
        let Some(node) = node else { return NONE };
        let text = canon_text(node, &self.generics);
        self.sym(&text)
    }

    fn push_list(&mut self, items: Vec<String>) -> Run {
        let start = self.out.list.len() as u32;
        for s in &items {
            let s = self.sym(s);
            self.out.list.push(s);
        }
        Run {
            start,
            len: items.len() as u32,
        }
    }

    /// Adds a row for `node`, named by `name`, at the place of `at`.
    fn row(&mut self, kind: Kind, node: &SyntaxNode, at: &SyntaxNode, parent: u32) -> u32 {
        let (line, col) = self.pos(at);
        let name = match ast::AnyHasName::cast(node.clone()).and_then(|n| n.name()) {
            Some(n) => self.sym(n.text()),
            None => NONE,
        };
        let attrs: Vec<String> = crate::facts::attrs(node).collect();
        let mut flags = 0;
        let mut derives = Vec::new();
        let mut repr = Vec::new();
        for a in &attrs {
            let flag = |p: &str| a.starts_with(&format!("#[{p}")) || a.contains(&format!(",{p}"));
            if a.starts_with("#[doc(") && a.contains("hidden") {
                flags |= HIDDEN;
            }
            if flag("non_exhaustive") {
                flags |= NON_EXHAUSTIVE;
            }
            if a.starts_with("#[must_use") {
                flags |= MUST_USE;
            }
            if a.starts_with("#[deprecated") {
                flags |= DEPRECATED;
            }
            if a.starts_with("#[macro_export") {
                flags |= EXPORTED;
            }
            if a == "#[cfg(test)]" {
                flags |= TEST;
            } else if a.starts_with("#[cfg(") {
                flags |= CFG;
            }
            if let Some(k) = a.find("derive(") {
                derives.extend(list_inside(&a[k + "derive(".len()..]).into_iter().map(|d| {
                    // A derive names a trait by its last segment.
                    d.rsplit("::").next().unwrap_or("").to_string()
                }));
            }
            if let Some(rest) = a.strip_prefix("#[repr(") {
                repr.extend(list_inside(rest));
            }
        }
        if ast::AnyHasVisibility::cast(node.clone())
            .and_then(|v| v.visibility())
            .is_some_and(|v| v.syntax().text() == "pub")
        {
            flags |= PUBLIC;
        }
        derives.sort();
        derives.dedup();
        repr.sort();
        repr.dedup();
        let derives = self.push_list(derives);
        let repr = self.push_list(repr);
        self.out.rows.push(Row {
            line,
            col,
            kind,
            flags,
            name,
            parent,
            gens: Run::default(),
            params: Run::default(),
            bounds: Run::default(),
            derives,
            repr,
            fields: Run::default(),
            recv: NONE,
            ty: NONE,
            abi: NONE,
            end: (0, 0),
        });
        self.out.rows.len() as u32 - 1
    }

    fn name_node(node: &SyntaxNode) -> SyntaxNode {
        ast::AnyHasName::cast(node.clone())
            .and_then(|n| n.name())
            .map_or_else(|| node.clone(), |n| n.syntax().clone())
    }

    /// The items of a file, an inline module, a macro's braces or an extern block.
    fn items(&mut self, list: &SyntaxNode, parent: u32) {
        for node in list.children() {
            self.item(&node, parent);
        }
    }

    fn item(&mut self, node: &SyntaxNode, parent: u32) {
        use SyntaxKind as K;
        let kind = match node.kind() {
            K::FN => Kind::Fn,
            K::STRUCT => Kind::Struct,
            K::UNION => Kind::Union,
            K::ENUM => Kind::Enum,
            K::TRAIT => Kind::Trait,
            K::IMPL => Kind::Impl,
            K::TYPE_ALIAS => Kind::Type,
            K::CONST => Kind::Const,
            K::STATIC => Kind::Static,
            K::MODULE => Kind::Mod,
            K::MACRO_RULES => Kind::MacroRules,
            K::USE => Kind::Use,
            K::EXTERN_BLOCK => {
                if let Some(list) =
                    ast::ExternBlock::cast(node.clone()).and_then(|b| b.extern_item_list())
                {
                    let from = self.out.rows.len();
                    self.items(list.syntax(), parent);
                    for r in &mut self.out.rows[from..] {
                        r.flags |= FOREIGN;
                    }
                }
                return;
            }
            K::MACRO_CALL => return self.braces(node, parent),
            _ => return,
        };
        if kind == Kind::Use {
            let attrs: Vec<String> = crate::facts::attrs(node).collect();
            let hidden = attrs
                .iter()
                .any(|a| (a.starts_with("#[doc(") && a.contains("hidden")) || a == "#[cfg(test)]");
            if hidden {
                let row = self.row(Kind::Use, node, node, parent);
                self.out.rows[row as usize].end = self.end(node);
            }
            return;
        }
        let at = match kind {
            Kind::Impl => node.clone(),
            _ => Self::name_node(node),
        };
        let row = self.row(kind, node, &at, parent);
        let outer = self.generics.len();
        self.generics(node, row);
        match kind {
            Kind::Fn => self.function(node, row),
            Kind::Struct | Kind::Union => self.fields(node, row),
            Kind::Enum => {
                let variants = ast::Enum::cast(node.clone()).and_then(|e| e.variant_list());
                for v in variants.iter().flat_map(|l| l.variants()) {
                    let at = Self::name_node(v.syntax());
                    let var = self.row(Kind::Variant, v.syntax(), &at, row);
                    self.fields(v.syntax(), var);
                    let discr = v.const_arg().map(|c| c.syntax().clone());
                    self.out.rows[var as usize].ty = self.canon(discr.as_ref());
                }
            }
            Kind::Trait => {
                let t = ast::Trait::cast(node.clone()).expect("a trait");
                if t.unsafe_token().is_some() {
                    self.out.rows[row as usize].flags |= UNSAFE;
                }
                let mut atoms = self.atoms_of(node);
                if let Some(b) = t.type_bound_list() {
                    for b in b.bounds() {
                        atoms.push(format!("Self: {}", canon_text(b.syntax(), &self.generics)));
                    }
                }
                self.set_bounds(row, atoms);
                if let Some(list) = t.assoc_item_list() {
                    self.assoc(list.syntax(), row, true);
                }
            }
            Kind::Impl => {
                let i = ast::Impl::cast(node.clone()).expect("an impl");
                let r = &mut self.out.rows[row as usize];
                if i.excl_token().is_some() {
                    r.flags |= NEGATIVE;
                }
                if i.unsafe_token().is_some() {
                    r.flags |= UNSAFE;
                }
                let self_ty = i.self_ty().map(|t| t.syntax().clone());
                self.out.rows[row as usize].ty = self.canon(self_ty.as_ref());
                // The trait by its last segment, with its generic arguments.
                let last = i.trait_().and_then(|t| match t {
                    ast::Type::PathType(p) => p.path().and_then(|p| p.segment()),
                    _ => None,
                });
                let tr = last.map(|s| s.syntax().clone());
                self.out.rows[row as usize].abi = self.canon(tr.as_ref());
                let atoms = self.atoms_of(node);
                self.set_bounds(row, atoms);
                if let Some(list) = i.assoc_item_list() {
                    self.assoc(list.syntax(), row, false);
                }
            }
            Kind::Type => {
                let t = ast::TypeAlias::cast(node.clone()).expect("a type alias");
                let ty = t.ty().map(|t| t.syntax().clone());
                self.out.rows[row as usize].ty = self.canon(ty.as_ref());
                let mut atoms = self.atoms_of(node);
                if let Some(b) = t.type_bound_list() {
                    for b in b.bounds() {
                        atoms.push(format!("Self: {}", canon_text(b.syntax(), &self.generics)));
                    }
                }
                self.set_bounds(row, atoms);
                if t.ty().is_some() {
                    self.out.rows[row as usize].flags |= DEFAULT;
                }
            }
            Kind::Const => {
                let c = ast::Const::cast(node.clone()).expect("a const");
                let ty = c.ty().map(|t| t.syntax().clone());
                self.out.rows[row as usize].ty = self.canon(ty.as_ref());
                if c.body().is_some() {
                    self.out.rows[row as usize].flags |= DEFAULT;
                }
            }
            Kind::Static => {
                let s = ast::Static::cast(node.clone()).expect("a static");
                let ty = s.ty().map(|t| t.syntax().clone());
                self.out.rows[row as usize].ty = self.canon(ty.as_ref());
                if s.mut_token().is_some() {
                    self.out.rows[row as usize].flags |= MUT;
                }
            }
            Kind::Mod => {
                if let Some(list) = ast::Module::cast(node.clone()).and_then(|m| m.item_list()) {
                    self.generics.truncate(outer);
                    self.items(list.syntax(), NONE);
                }
            }
            _ => {}
        }
        self.generics.truncate(outer);
    }

    /// The items of an impl or a trait.
    fn assoc(&mut self, list: &SyntaxNode, owner: u32, in_trait: bool) {
        for node in list.children() {
            let kind = match node.kind() {
                SyntaxKind::FN => Kind::Fn,
                SyntaxKind::TYPE_ALIAS => Kind::Type,
                SyntaxKind::CONST => Kind::Const,
                SyntaxKind::MACRO_CALL => continue,
                _ => continue,
            };
            let before = self.out.rows.len();
            self.item(&node, owner);
            if in_trait
                && kind == Kind::Fn
                && let Some(r) = self.out.rows.get_mut(before)
                && ast::Fn::cast(node.clone()).is_some_and(|f| f.body().is_some())
            {
                r.flags |= DEFAULT;
            }
        }
    }

    /// The generic parameters of an item: rows of [`Surface::gens`], and names in scope.
    fn generics(&mut self, node: &SyntaxNode, row: u32) {
        let Some(list) =
            ast::AnyHasGenericParams::cast(node.clone()).and_then(|g| g.generic_param_list())
        else {
            return;
        };
        let start = self.out.gens.len() as u32;
        for p in list.generic_params() {
            let (kind, name, default) = match &p {
                ast::GenericParam::LifetimeParam(l) => (
                    GenKind::Lifetime,
                    l.lifetime().map(|l| l.text().to_string()),
                    false,
                ),
                ast::GenericParam::TypeParam(t) => (
                    GenKind::Type,
                    t.name().map(|n| n.text().to_string()),
                    t.default_type().is_some(),
                ),
                ast::GenericParam::ConstParam(c) => (
                    GenKind::Const,
                    c.name().map(|n| n.text().to_string()),
                    c.default_val().is_some(),
                ),
            };
            let name = name.unwrap_or_default();
            if kind != GenKind::Lifetime {
                self.generics.push(name.clone());
            }
            let name = self.sym(&name);
            self.out.gens.push(Gen {
                kind,
                name,
                default,
            });
        }
        let len = self.out.gens.len() as u32 - start;
        self.out.rows[row as usize].gens = Run { start, len };
    }

    /// The bounds of an item's generic parameters and `where` clause, as `left: bound` atoms.
    fn atoms_of(&mut self, node: &SyntaxNode) -> Vec<String> {
        let mut atoms = Vec::new();
        let g = &self.generics;
        if let Some(it) = ast::AnyHasGenericParams::cast(node.clone()) {
            for p in it
                .generic_param_list()
                .iter()
                .flat_map(|l| l.generic_params())
            {
                let (left, bounds) = match &p {
                    ast::GenericParam::TypeParam(t) => (
                        t.name().map(|n| canon_text(n.syntax(), g)),
                        t.type_bound_list(),
                    ),
                    ast::GenericParam::LifetimeParam(l) => (
                        l.lifetime().map(|l| l.text().to_string()),
                        l.type_bound_list(),
                    ),
                    ast::GenericParam::ConstParam(c) => {
                        let ty = c
                            .ty()
                            .map(|t| canon_text(t.syntax(), g))
                            .unwrap_or_default();
                        let name = c.name().map(|n| n.text().to_string()).unwrap_or_default();
                        atoms.push(format!("const {}: {ty}", place_of(&name, g)));
                        continue;
                    }
                };
                for b in bounds.iter().flat_map(|l| l.bounds()) {
                    let left = left.clone().unwrap_or_default();
                    atoms.push(format!("{left}: {}", canon_text(b.syntax(), g)));
                }
            }
            for pred in it.where_clause().iter().flat_map(|w| w.predicates()) {
                let left = match (pred.ty(), pred.lifetime()) {
                    (Some(t), _) => canon_text(t.syntax(), g),
                    (None, Some(l)) => l.text().to_string(),
                    _ => String::new(),
                };
                let binder = pred
                    .for_binder()
                    .map(|b| format!("{} ", canon_text(b.syntax(), g)))
                    .unwrap_or_default();
                for b in pred.type_bound_list().iter().flat_map(|l| l.bounds()) {
                    atoms.push(format!("{binder}{left}: {}", canon_text(b.syntax(), g)));
                }
            }
        }
        atoms
    }

    fn set_bounds(&mut self, row: u32, mut atoms: Vec<String>) {
        atoms.sort();
        atoms.dedup();
        self.out.rows[row as usize].bounds = self.push_list(atoms);
    }

    fn function(&mut self, node: &SyntaxNode, row: u32) {
        let f = ast::Fn::cast(node.clone()).expect("a function");
        let mut flags = 0;
        for (tok, flag) in [
            (f.unsafe_token(), UNSAFE),
            (f.const_token(), CONST),
            (f.async_token(), ASYNC),
        ] {
            if tok.is_some() {
                flags |= flag;
            }
        }
        let atoms = self.atoms_of(node);
        self.set_bounds(row, atoms);
        let mut params = Vec::new();
        let mut recv = NONE;
        if let Some(list) = f.param_list() {
            if let Some(s) = list.self_param() {
                let text = match s.ty() {
                    Some(t) => canon_text(t.syntax(), &self.generics),
                    None => {
                        let amp = if s.amp_token().is_some() { "&" } else { "" };
                        let lt = s
                            .lifetime()
                            .map(|l| format!("{} ", l.text()))
                            .unwrap_or_default();
                        let m = if s.amp_token().is_some() && s.mut_token().is_some() {
                            "mut "
                        } else {
                            ""
                        };
                        format!("{amp}{lt}{m}self")
                    }
                };
                recv = self.sym(&text);
            }
            for p in list.params() {
                let ty = p.ty().map(|t| canon_text(t.syntax(), &self.generics));
                params.push(ty.unwrap_or_else(|| "...".to_string()));
            }
        }
        let ret = f
            .ret_type()
            .and_then(|r| r.ty())
            .map(|t| t.syntax().clone());
        let ret = self.canon(ret.as_ref());
        let abi = f.abi().map(|a| a.syntax().clone());
        let abi = self.canon(abi.as_ref());
        let params = self.push_list(params);
        let r = &mut self.out.rows[row as usize];
        r.flags |= flags;
        r.params = params;
        r.recv = recv;
        r.ty = ret;
        r.abi = abi;
    }

    /// The fields of a struct, union or variant.
    fn fields(&mut self, node: &SyntaxNode, row: u32) {
        use SyntaxKind as K;
        let list = node
            .children()
            .find(|n| matches!(n.kind(), K::RECORD_FIELD_LIST | K::TUPLE_FIELD_LIST));
        let flag = match list.as_ref().map(|l| l.kind()) {
            None => UNIT,
            Some(K::TUPLE_FIELD_LIST) => TUPLE,
            _ => 0,
        };
        self.out.rows[row as usize].flags |= flag;
        let start = self.out.fields.len() as u32;
        for (k, f) in list.iter().flat_map(|l| l.children()).enumerate() {
            let (name, ty) = match f.kind() {
                K::RECORD_FIELD => {
                    let rf = ast::RecordField::cast(f.clone()).expect("a field");
                    (
                        rf.name().map(|n| n.text().to_string()).unwrap_or_default(),
                        rf.ty(),
                    )
                }
                K::TUPLE_FIELD => (
                    k.to_string(),
                    ast::TupleField::cast(f.clone()).and_then(|t| t.ty()),
                ),
                _ => continue,
            };
            let attrs: Vec<String> = crate::facts::attrs(&f).collect();
            let hidden = attrs
                .iter()
                .any(|a| a.starts_with("#[doc(") && a.contains("hidden"));
            let public = ast::AnyHasVisibility::cast(f.clone())
                .and_then(|v| v.visibility())
                .is_some_and(|v| v.syntax().text() == "pub");
            let name = self.sym(&name);
            let ty = self.canon(ty.as_ref().map(|t| t.syntax()));
            self.out.fields.push(Field {
                name,
                ty,
                public,
                hidden,
            });
        }
        let len = self.out.fields.len() as u32 - start;
        self.out.rows[row as usize].fields = Run { start, len };
    }

    /// The braces of a macro call in item position, read as items if they parse as items, as
    /// the facts read them.
    fn braces(&mut self, call: &SyntaxNode, parent: u32) {
        let Some(tree) = call.children().find(|n| n.kind() == SyntaxKind::TOKEN_TREE) else {
            return;
        };
        let text = tree.text().to_string();
        if parent != NONE
            || self.depth >= MAX_MACRO_DEPTH
            || !(text.starts_with('{') && text.ends_with('}') && text.len() >= 2)
        {
            return;
        }
        let parse = SourceFile::parse(&text[1..text.len() - 1], EDITION);
        if !parse.errors().is_empty() {
            return;
        }
        let start: u32 = tree.text_range().start().into();
        let shift = self.shift;
        self.shift += i64::from(start) + 1;
        self.depth += 1;
        self.items(parse.tree().syntax(), NONE);
        self.depth -= 1;
        self.shift = shift;
    }

    /// Sorts the names and renumbers every reference to them.
    fn finish(mut self) -> Surface {
        let mut order: Vec<(String, u32)> = std::mem::take(&mut self.names).into_iter().collect();
        order.sort();
        let mut rank = vec![0u32; order.len()];
        for (k, (_, old)) in order.iter().enumerate() {
            rank[*old as usize] = k as u32;
        }
        let re = |s: &mut u32| {
            if *s != NONE {
                *s = rank[*s as usize];
            }
        };
        let out = &mut self.out;
        for r in &mut out.rows {
            for s in [&mut r.name, &mut r.recv, &mut r.ty, &mut r.abi] {
                re(s);
            }
        }
        for g in &mut out.gens {
            re(&mut g.name);
        }
        for f in &mut out.fields {
            re(&mut f.name);
            re(&mut f.ty);
        }
        for s in &mut out.list {
            re(s);
        }
        out.names = order.into_iter().map(|(s, _)| s).collect();
        // A transcriber may write the tokens of a call in another order than the call, and the
        // tokens that it writes itself have no line (see [`crate::facts::place`]).
        out.by_place = by_place(&out.rows);
        self.out
    }
}

fn place_of_row(r: &Row) -> (u32, u32) {
    (r.line, r.col)
}

/// The rows of a surface, sorted by place.
fn by_place(rows: &[Row]) -> Vec<u32> {
    let mut order: Vec<u32> = (0..rows.len() as u32).collect();
    order.sort_by_key(|&i| place_of_row(&rows[i as usize]));
    order
}

/// `$k` for a generic parameter in scope, else the name.
fn place_of(name: &str, generics: &[String]) -> String {
    match generics.iter().rposition(|g| g == name) {
        Some(k) => format!("${k}"),
        None => name.to_string(),
    }
}

/// The normalized text of a node, with each generic parameter in scope written `$k`: a single
/// name, not after `::`.
fn canon_text(node: &SyntaxNode, generics: &[String]) -> String {
    let mut n = Norm::default();
    for t in node
        .descendants_with_tokens()
        .filter_map(|e| e.into_token())
    {
        if t.kind() == SyntaxKind::IDENT
            && is_lone_name(&t)
            && generics.iter().any(|g| g == t.text())
        {
            n.push_as(&t, &place_of(t.text(), generics));
        } else {
            n.push(&t);
        }
    }
    n.out
}

/// Whether a name token is a path of its own first segment, as `T` in `T::Item` and not in
/// `a::T`.
fn is_lone_name(t: &SyntaxToken) -> bool {
    let Some(seg) = t
        .parent()
        .filter(|p| p.kind() == SyntaxKind::NAME_REF)
        .and_then(|p| p.parent())
        .and_then(ast::PathSegment::cast)
    else {
        return false;
    };
    seg.parent_path().qualifier().is_none()
}

/// The comma-separated parts of an attribute's argument list that starts after its `(`, at
/// depth zero, without whitespace (the attribute text has none).
fn list_inside(rest: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut depth, mut cur) = (0i32, String::new());
    for c in rest.chars() {
        match c {
            '(' | '[' | '<' => depth += 1,
            ')' | ']' | '>' if depth == 0 => break,
            ')' | ']' | '>' => depth -= 1,
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    out.push(cur);
    out.retain(|s| !s.is_empty());
    out
}

// ---------------------------------------------------------------------------------------------
// The public API of a revision.

/// The namespace of a public path: two items of one path in different namespaces are two
/// items.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ns {
    Type,
    Value,
    Macro,
    /// A trait impl of a type, as `Type: Trait`.
    Impl,
    /// A re-export of an item of another crate: its namespace is not known.
    Any,
}

/// What a public path names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum What {
    /// A row of a file's surface.
    Row { file: u32, row: u32 },
    /// A trait derived on a type: `#[derive(Trait)]`.
    Derive,
    /// A re-export of another crate's item, with its path as written.
    External(String),
    /// A re-export that does not resolve to one certain item, with the reason.
    Unknown(&'static str),
}

/// One public path of a crate.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pub {
    pub path: String,
    pub ns: Ns,
    pub what: What,
}

/// The public API of one library crate.
#[derive(Clone, Debug, Default)]
pub struct CrateApi {
    pub name: String,
    /// The crate's index in the layout.
    pub krate: u32,
    pub package: String,
    pub version: Option<String>,
    pub features: Vec<String>,
    /// Sorted by path, then namespace.
    pub items: Vec<Pub>,
    /// Every public module path with the blob of its file, sorted.
    pub modules: Vec<ModuleAt>,
}

/// A public module path, its file's blob, and whether a macro call in item position there may
/// declare items that are not read.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModuleAt {
    pub path: String,
    pub blob: String,
    pub macros: bool,
}

/// A revision: its world, the surface of each file, and the API of each library crate.
pub struct Side {
    pub world: World,
    surfaces: Vec<Surface>,
    surface_of: Vec<u32>,
    pub crates: Vec<CrateApi>,
}

impl Side {
    pub fn load<S: ObjectSource>(ix: &mut Index<S>, tree: &str) -> io::Result<Side> {
        let world = World::build(ix, tree)?;
        let mut blobs: Vec<String> = world.files().iter().map(|f| f.blob.clone()).collect();
        blobs.sort_unstable();
        blobs.dedup();
        let mut surfaces = ix.surfaces(&blobs)?;
        let mut surface_of: Vec<u32> = world
            .files()
            .iter()
            .map(|f| blobs.binary_search(&f.blob).expect("listed") as u32)
            .collect();
        // A file with expanded macro calls has the surface of its expanded text, which the
        // expansion stored.
        for e in &world.laid.loaded.expanded {
            let bytes = ix.store.get(Space::Api, &e.key)?.ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "expanded surface not stored")
            })?;
            surface_of[e.file as usize] = surfaces.len() as u32;
            surfaces.push(Surface::decode(&bytes)?);
        }
        let mut side = Side {
            world,
            surfaces,
            surface_of,
            crates: Vec::new(),
        };
        let layout = &side.world.laid.loaded.layout;
        let libs: Vec<u32> = (0..layout.crates.len() as u32)
            .filter(|&k| layout.crates[k as usize].kind == TargetKind::Lib)
            .collect();
        for k in libs {
            let api = side.crate_api(k);
            side.crates.push(api);
        }
        Ok(side)
    }

    pub fn surface(&self, file: u32) -> &Surface {
        &self.surfaces[self.surface_of[file as usize] as usize]
    }

    pub fn row(&self, file: u32, row: u32) -> &Row {
        &self.surface(file).rows[row as usize]
    }

    /// The surface row of a definition, if the surface has one at its place.
    fn row_of(&self, id: DefId) -> Option<u32> {
        let d = self.world.def(id);
        self.surface(id.file).at(d.line, d.col)
    }

    fn crate_api(&self, krate: u32) -> CrateApi {
        let layout = &self.world.laid.loaded.layout;
        let c = &layout.crates[krate as usize];
        let package = &layout.packages[c.package as usize];
        let mut walk = Walk {
            side: self,
            krate,
            items: Vec::new(),
            types: Vec::new(),
            seen: Vec::new(),
            modules: Vec::new(),
        };
        if let Some(&root) = self
            .world
            .laid
            .roots
            .get(krate as usize)
            .filter(|&&r| r != NONE)
        {
            walk.module(root, &c.name, 0);
            walk.exported_macros(&c.name);
            walk.associated();
        }
        let mut items = walk.items;
        items.sort();
        items.dedup_by(|a, b| a.path == b.path && a.ns == b.ns && a.what == b.what);
        let mut modules = walk.modules;
        modules.sort();
        modules.dedup();
        CrateApi {
            name: c.name.clone(),
            krate,
            package: package.name.clone(),
            version: package.version.clone(),
            features: package.features.clone(),
            items,
            modules,
        }
    }
}

/// Re-exports deeper than this are not followed: a cycle of glob re-exports ends here.
const MAX_DEPTH: u32 = 24;

/// The walk of one crate's modules from its root.
struct Walk<'a> {
    side: &'a Side,
    krate: u32,
    items: Vec<Pub>,
    /// Each public type, trait and enum, with a public path: its associated items go under the
    /// first path in sorted order.
    types: Vec<(DefId, String)>,
    /// `(module, path)` already walked.
    seen: Vec<(u32, String)>,
    modules: Vec<ModuleAt>,
}

impl Walk<'_> {
    fn module(&mut self, m: u32, path: &str, depth: u32) {
        let key = (m, path.to_string());
        if depth > MAX_DEPTH || self.seen.contains(&key) {
            return;
        }
        self.seen.push(key);
        let world = &self.side.world;
        let module = &world.laid.modules[m as usize];
        let (file, host) = (module.file, module.scope);
        let facts = world.facts(file);
        let surface = self.side.surface(file);
        let scopes = world.item_scopes(file, host);
        // A template that the resolver did not accept holds items that a macro rewrites.
        let rejected = facts.templates_of(host).len() + 1 > scopes.len();
        self.modules.push(ModuleAt {
            path: path.to_string(),
            blob: world.files()[file as usize].blob.clone(),
            macros: rejected || scopes.iter().any(|&s| facts.scopes[s as usize].macros),
        });
        for scope in scopes {
            let first = facts
                .defs
                .partition_point(|d| d.owner == NONE && d.scope < scope);
            let defs = facts.defs[first..]
                .iter()
                .take_while(|d| d.owner == NONE && d.scope == scope);
            for (k, d) in defs.enumerate() {
                let id = DefId {
                    file,
                    def: (first + k) as u32,
                };
                let Some(row) = surface.at(d.line, d.col) else {
                    continue;
                };
                let r = &surface.rows[row as usize];
                if r.flags & PUBLIC == 0 || r.flags & (HIDDEN | TEST) != 0 {
                    continue;
                }
                let name = facts.name(d.name);
                self.add(id, row, &format!("{path}::{name}"), depth);
            }
            let first = facts.uses.partition_point(|u| u.scope < scope);
            let uses = facts.uses[first..].iter().take_while(|u| u.scope == scope);
            for u in uses.filter(|u| u.vis == crate::facts::Vis::Pub) {
                let at = facts
                    .segs(u.path)
                    .first()
                    .map_or((0, 0), |s| (s.line, s.col));
                if surface.in_hidden_use(at.0, at.1) {
                    continue;
                }
                self.reexport(file, u, path, depth);
            }
        }
    }

    /// Adds the public item `id`, whose surface row is `row`, at `path`.
    fn add(&mut self, id: DefId, row: u32, path: &str, depth: u32) {
        let world = &self.side.world;
        let r = self.side.row(id.file, row);
        let ns = match r.kind {
            Kind::Fn | Kind::Const | Kind::Static => Ns::Value,
            Kind::MacroRules | Kind::Macro => return,
            _ => Ns::Type,
        };
        if r.kind == Kind::Mod {
            let d = world.def(id);
            let child = match d.link {
                NONE => world.module_of_decl(id),
                scope => world
                    .modules_at(id.file, scope)
                    .find(|&m| world.laid.modules[m as usize].krate == self.krate),
            };
            if let Some(child) = child {
                self.module(child, path, depth + 1);
            }
        }
        if matches!(
            r.kind,
            Kind::Struct | Kind::Enum | Kind::Union | Kind::Trait
        ) {
            self.types.push((id, path.to_string()));
        }
        self.items.push(Pub {
            path: path.to_string(),
            ns,
            what: What::Row { file: id.file, row },
        });
    }

    /// Adds what a `pub use` leaf of a module at `path` re-exports.
    fn reexport(&mut self, file: u32, u: &Use, path: &str, depth: u32) {
        let world = &self.side.world;
        let facts = world.facts(file);
        let written = crate::edges::path_text(facts, u.path);
        let mut outcomes = Vec::new();
        let mut found = Vec::new();
        for value in [false, true] {
            world.use_leaf(file, u, value, &mut outcomes);
            if let Some(&last) = outcomes.last() {
                found.push(last);
            }
        }
        found.sort_by_key(|o| format!("{o:?}"));
        found.dedup();
        let glob = u.name == NONE;
        let at = match glob {
            true => path.to_string(),
            false => format!("{path}::{}", facts.name(u.name)),
        };
        // A name that resolves in one namespace and is not found in the other.
        let resolved = found
            .iter()
            .any(|o| matches!(o, Outcome::Resolved(_) | Outcome::Root(_)));
        for o in found {
            match o {
                Outcome::Resolved(id) => {
                    let d = world.def(id);
                    if glob {
                        match d.kind {
                            Kind::Mod => {
                                if let Some(m) = world.module_of_decl(id) {
                                    self.module(m, path, depth + 1);
                                }
                            }
                            Kind::Enum => self.variants_at(id, path),
                            _ => {}
                        }
                        continue;
                    }
                    let Some(row) = self.side.row_of(id) else {
                        continue;
                    };
                    if self.side.row(id.file, row).flags & (HIDDEN | TEST) != 0 {
                        continue;
                    }
                    match d.kind {
                        Kind::Variant => self.items.push(Pub {
                            path: at.clone(),
                            ns: Ns::Type,
                            what: What::Row { file: id.file, row },
                        }),
                        _ => self.add(id, row, &at, depth + 1),
                    }
                }
                Outcome::Root(k) => {
                    if let Some(&root) = world.laid.roots.get(k as usize).filter(|&&r| r != NONE) {
                        self.module(root, &at, depth + 1);
                    }
                }
                Outcome::External => self.items.push(Pub {
                    path: match glob {
                        true => format!("{at}::*"),
                        false => at.clone(),
                    },
                    ns: Ns::Any,
                    what: What::External(written.clone()),
                }),
                Outcome::Unknown(_) if resolved => {}
                Outcome::Unknown(r) => self.items.push(Pub {
                    path: match glob {
                        true => format!("{at}::*"),
                        false => at.clone(),
                    },
                    ns: Ns::Any,
                    what: What::Unknown(r.as_str()),
                }),
                Outcome::Dispatch(_) => {}
            }
        }
    }

    /// The variants of an enum, at `path`: a glob import of the enum.
    fn variants_at(&mut self, id: DefId, path: &str) {
        let Some(row) = self.side.row_of(id) else {
            return;
        };
        let surface = self.side.surface(id.file);
        for v in surface.children(row) {
            let r = &surface.rows[v as usize];
            if r.kind == Kind::Variant && r.flags & HIDDEN == 0 {
                self.items.push(Pub {
                    path: format!("{path}::{}", surface.text(r.name)),
                    ns: Ns::Type,
                    what: What::Row {
                        file: id.file,
                        row: v,
                    },
                });
            }
        }
    }

    /// The `macro_rules!` with `#[macro_export]` in any module of the crate: they are at the
    /// crate root.
    fn exported_macros(&mut self, krate_name: &str) {
        let world = &self.side.world;
        for m in &world.laid.modules {
            if m.krate != self.krate {
                continue;
            }
            let facts = world.facts(m.file);
            let surface = self.side.surface(m.file);
            for scope in world.item_scopes(m.file, m.scope) {
                let first = facts
                    .defs
                    .partition_point(|d| d.owner == NONE && d.scope < scope);
                let defs = facts.defs[first..]
                    .iter()
                    .take_while(|d| d.owner == NONE && d.scope == scope);
                for d in defs.filter(|d| d.kind == Kind::MacroRules) {
                    let Some(row) = surface.at(d.line, d.col) else {
                        continue;
                    };
                    let r = &surface.rows[row as usize];
                    if r.flags & EXPORTED != 0 && r.flags & (HIDDEN | TEST) == 0 {
                        self.items.push(Pub {
                            path: format!("{krate_name}::{}", facts.name(d.name)),
                            ns: Ns::Macro,
                            what: What::Row { file: m.file, row },
                        });
                    }
                }
            }
        }
    }

    /// The variants, trait items, inherent items and trait impls of each public type, under
    /// its first public path.
    fn associated(&mut self) {
        let mut types = std::mem::take(&mut self.types);
        types.sort_by(|a, b| (a.0, a.1.len(), &a.1).cmp(&(b.0, b.1.len(), &b.1)));
        types.dedup_by_key(|t| t.0);
        let side = self.side;
        let world = &side.world;
        for (id, path) in types {
            let Some(row) = side.row_of(id) else { continue };
            let surface = side.surface(id.file);
            let r = surface.rows[row as usize];
            let push = |items: &mut Vec<Pub>, file: u32, row: u32, prefix: &str| {
                let s = side.surface(file);
                let c = &s.rows[row as usize];
                let ns = match c.kind {
                    Kind::Fn | Kind::Const => Ns::Value,
                    _ => Ns::Type,
                };
                items.push(Pub {
                    path: format!("{prefix}::{}", s.text(c.name)),
                    ns,
                    what: What::Row { file, row },
                });
            };
            for c in surface.children(row) {
                let cr = &surface.rows[c as usize];
                if cr.flags & (HIDDEN | TEST) == 0 && cr.kind != Kind::Impl {
                    push(&mut self.items, id.file, c, &path);
                }
            }
            for d in surface.list(r.derives) {
                self.items.push(Pub {
                    path: format!("{path}: {d}"),
                    ns: Ns::Impl,
                    what: What::Derive,
                });
            }
            for (file, owner, has_trait) in world.impls_of(id) {
                let facts = world.facts(file);
                let line = facts.owners[owner as usize].line;
                // The k-th impl that starts on the line, as the facts number them.
                let k = facts.owners[..owner as usize]
                    .iter()
                    .filter(|o| o.kind == OwnerKind::Impl && o.line == line)
                    .count();
                let s = side.surface(file);
                let Some(irow) = s.impls_on(line).nth(k) else {
                    continue;
                };
                let ir = &s.rows[irow as usize];
                if ir.flags & (HIDDEN | TEST) != 0 {
                    continue;
                }
                if has_trait {
                    let neg = if ir.flags & NEGATIVE != 0 { "!" } else { "" };
                    self.items.push(Pub {
                        path: format!("{path}: {neg}{}", s.text(ir.abi)),
                        ns: Ns::Impl,
                        what: What::Row { file, row: irow },
                    });
                    continue;
                }
                for c in s.children(irow) {
                    let cr = &s.rows[c as usize];
                    if cr.flags & PUBLIC != 0 && cr.flags & (HIDDEN | TEST) == 0 {
                        push(&mut self.items, file, c, &path);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The semver class of each change.

/// What a change needs: a major or minor version, or no telling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    Major,
    Minor,
    /// The change may or may not break users; the detail says what changed.
    Unknown,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Major => "major",
            Class::Minor => "minor",
            Class::Unknown => "unknown",
        }
    }
}

/// A version bump.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Bump {
    None,
    Patch,
    Minor,
    Major,
}

impl Bump {
    pub fn as_str(self) -> &'static str {
        match self {
            Bump::None => "none",
            Bump::Patch => "patch",
            Bump::Minor => "minor",
            Bump::Major => "major",
        }
    }

    /// The bump from one version to another, as cargo reads compatibility: in `0.y.z` a new
    /// `y` is major and a new `z` minor; in `0.0.z` a new `z` is major. `None` if a version is
    /// not `x.y.z`.
    pub fn between(old: &str, new: &str) -> Option<Bump> {
        let parse = |v: &str| -> Option<[u64; 3]> {
            let core = v.split(['-', '+']).next()?;
            let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
            let v = [it.next()??, it.next()??, it.next()??];
            it.next().is_none().then_some(v)
        };
        let (a, b) = (parse(old)?, parse(new)?);
        // The first part that is not zero is the major one.
        let major = a.iter().position(|&x| x != 0).unwrap_or(2);
        Some(match (0..3).find(|&k| a[k] != b[k]) {
            None if old == new => Bump::None,
            None => Bump::Patch,
            Some(k) if k <= major => Bump::Major,
            Some(k) if k == major + 1 => Bump::Minor,
            Some(_) => Bump::Patch,
        })
    }
}

/// One classified change of a public item.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub class: Class,
    pub path: String,
    pub kind: &'static str,
    /// The rule that gives the class: see the table in `docs/cli.md`.
    pub rule: &'static str,
    pub detail: String,
}

/// Whether a crate is in both revisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    Both,
    Added,
    Removed,
}

/// The API changes of one library crate.
#[derive(Clone, Debug)]
pub struct CrateReport {
    pub name: String,
    pub package: String,
    pub presence: Presence,
    pub old_version: Option<String>,
    pub new_version: Option<String>,
    /// Major first, then minor, then unknown; by path within a class.
    pub findings: Vec<Finding>,
    pub old_items: usize,
    pub new_items: usize,
}

impl CrateReport {
    /// The bump that the certain findings need: patch if there is none.
    pub fn needed(&self) -> Bump {
        let has = |c: Class| self.findings.iter().any(|f| f.class == c);
        match (has(Class::Major), has(Class::Minor)) {
            (true, _) => Bump::Major,
            (false, true) => Bump::Minor,
            _ => Bump::Patch,
        }
    }

    pub fn unknown(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.class == Class::Unknown)
            .count()
    }

    /// The bump that the manifest versions make, if both are `x.y.z`.
    pub fn bumped(&self) -> Option<Bump> {
        Bump::between(self.old_version.as_deref()?, self.new_version.as_deref()?)
    }
}

/// The API changes of every library crate between two revisions, by crate name.
pub fn compare(old: &Side, new: &Side) -> Vec<CrateReport> {
    let mut names: Vec<&str> = old
        .crates
        .iter()
        .chain(&new.crates)
        .map(|c| c.name.as_str())
        .collect();
    names.sort_unstable();
    names.dedup();
    let find = |side: &'_ Side, name: &str| side.crates.iter().position(|c| c.name == name);
    let mut out = Vec::new();
    for name in names {
        let (o, n) = (find(old, name), find(new, name));
        let pick = |side: &Side, k: Option<usize>| k.map(|k| side.crates[k].clone());
        let (oc, nc) = (pick(old, o), pick(new, n));
        let any = oc.as_ref().or(nc.as_ref()).expect("in one side");
        let mut report = CrateReport {
            name: name.to_string(),
            package: any.package.clone(),
            presence: Presence::Both,
            old_version: oc.as_ref().and_then(|c| c.version.clone()),
            new_version: nc.as_ref().and_then(|c| c.version.clone()),
            findings: Vec::new(),
            old_items: oc.as_ref().map_or(0, |c| c.items.len()),
            new_items: nc.as_ref().map_or(0, |c| c.items.len()),
        };
        match (oc, nc) {
            (Some(oc), Some(nc)) => {
                report.findings = Diff {
                    old: (old, &oc),
                    new: (new, &nc),
                    out: Vec::new(),
                    unread: (0, ""),
                }
                .run();
            }
            (Some(_), None) => {
                report.presence = Presence::Removed;
                report.findings.push(Finding {
                    class: Class::Major,
                    path: name.to_string(),
                    kind: "crate",
                    rule: "removed",
                    detail: "library removed".to_string(),
                });
            }
            (None, _) => report.presence = Presence::Added,
        }
        out.push(report);
    }
    out
}

/// One side of a comparison: the revision and the crate's API there.
type At<'a> = (&'a Side, &'a CrateApi);

struct Diff<'a> {
    old: At<'a>,
    new: At<'a>,
    out: Vec<Finding>,
    /// Paths on both sides whose re-export does not resolve, with the first reason.
    unread: (usize, &'static str),
}

impl Diff<'_> {
    fn run(mut self) -> Vec<Finding> {
        let (o, n) = (&self.old.1.items, &self.new.1.items);
        let (mut i, mut j) = (0, 0);
        while i < o.len() || j < n.len() {
            let path = match (o.get(i), n.get(j)) {
                (Some(a), Some(b)) => a.path.as_str().min(b.path.as_str()),
                (Some(a), None) => a.path.as_str(),
                (None, Some(b)) => b.path.as_str(),
                (None, None) => unreachable!("one is left"),
            };
            let ie = i + o[i..].iter().take_while(|p| p.path == path).count();
            let je = j + n[j..].iter().take_while(|p| p.path == path).count();
            self.group(&o[i..ie], &n[j..je]);
            (i, j) = (ie, je);
        }
        self.features();
        self.macro_items();
        if self.unread.0 > 0 {
            let (n, why) = self.unread;
            let name = self.new.1.name.clone();
            let p = Pub {
                path: name,
                ns: Ns::Type,
                what: What::Derive,
            };
            let detail = format!(
                "{n} public paths do not resolve on either side ({why}): their changes are not seen"
            );
            self.push(Class::Unknown, &p, "crate", "unread", detail);
        }
        let mut out = self.out;
        out.sort();
        out.dedup();
        out
    }

    /// The items of one path: paired by namespace, a re-export of unknown namespace with what
    /// is left.
    fn group(&mut self, old: &[Pub], new: &[Pub]) {
        let mut used = vec![false; new.len()];
        let mut left = Vec::new();
        for a in old {
            match (0..new.len()).find(|&k| !used[k] && new[k].ns == a.ns) {
                Some(k) => {
                    used[k] = true;
                    self.changed(a, &new[k]);
                }
                None => left.push(a),
            }
        }
        for a in left {
            let any =
                (0..new.len()).find(|&k| !used[k] && (a.ns == Ns::Any || new[k].ns == Ns::Any));
            match any {
                Some(k) => {
                    used[k] = true;
                    self.changed(a, &new[k]);
                }
                None => self.removed(a),
            }
        }
        for (k, b) in new.iter().enumerate() {
            if !used[k] {
                self.added(b);
            }
        }
    }

    fn push(
        &mut self,
        class: Class,
        p: &Pub,
        kind: &'static str,
        rule: &'static str,
        detail: String,
    ) {
        self.out.push(Finding {
            class,
            path: p.path.clone(),
            kind,
            rule,
            detail,
        });
    }

    fn removed(&mut self, p: &Pub) {
        let kind = kind_of(self.old.0, p);
        if let What::Unknown(why) = p.what {
            let detail = format!("a re-export that does not resolve ({why}) is gone");
            return self.push(Class::Unknown, p, kind, "removed", detail);
        }
        match holder(self.old, self.new, &p.path) {
            // The holder's own finding says it.
            Holder::Gone | Holder::Changed => return,
            Holder::Other(path, what) => {
                let detail = format!("`{path}` is now {what}, which may still have it");
                return self.push(Class::Unknown, p, kind, "removed", detail);
            }
            Holder::Same => {}
        }
        if let Some(m) = self.macro_module(&p.path) {
            let detail = format!("gone, but a macro call in `{m}` may declare it");
            return self.push(Class::Unknown, p, kind, "removed", detail);
        }
        if p.ns == Ns::Impl && BLANKET.contains(&impl_trait(&p.path)) {
            let detail = "trait impl gone; a blanket impl of the standard library may give it";
            return self.push(Class::Unknown, p, kind, "removed", detail.into());
        }
        if p.ns == Ns::Impl && AUTO.contains(&impl_trait(&p.path)) {
            let detail = "auto trait impl gone; the fields may still give it";
            return self.push(Class::Unknown, p, kind, "removed", detail.into());
        }
        self.push(
            Class::Major,
            p,
            kind,
            "removed",
            "removed, renamed or hidden".to_string(),
        );
    }

    fn added(&mut self, p: &Pub) {
        let kind = kind_of(self.new.0, p);
        // An item of a new type or module: the holder's finding says it.
        if holder(self.new, self.old, &p.path) == Holder::Gone {
            return;
        }
        let parent = parent_path(&p.path);
        if p.ns == Ns::Impl && impl_trait(&p.path) == "Copy" {
            let detail = "Copy added: closures that used the value now copy it".to_string();
            return self.push(Class::Major, p, kind, "copy-added", detail);
        }
        let new_row = match p.what {
            What::Row { file, row } => Some(*self.new.0.row(file, row)),
            _ => None,
        };
        match new_row.map(|r| r.kind) {
            Some(Kind::Variant) => {
                if let Some(e) = row_at(self.old, parent, Kind::Enum)
                    && e.flags & NON_EXHAUSTIVE == 0
                {
                    let detail = "variant added to an exhaustive enum".to_string();
                    return self.push(Class::Major, p, kind, "variant-added", detail);
                }
            }
            Some(Kind::Fn | Kind::Type | Kind::Const)
                if new_row.is_some_and(|r| r.flags & DEFAULT == 0)
                    && row_at(self.old, parent, Kind::Trait).is_some() =>
            {
                let (class, why) = match sealed(self.old, parent) {
                    Sealed::No => (Class::Major, ""),
                    Sealed::Yes => (Class::Minor, " to a sealed trait"),
                    Sealed::Maybe(why) => (Class::Unknown, why),
                };
                let detail = format!("trait item without a default added{why}");
                return self.push(class, p, kind, "trait-item-added", detail);
            }
            _ => {}
        }
        self.push(Class::Minor, p, kind, "added", "added".to_string());
    }

    /// The module of the new side, at or above the item's module, where a macro call in item
    /// position may declare names.
    fn macro_module(&self, path: &str) -> Option<String> {
        let parent = parent_path(path);
        // The module that holds the item, or the module of its type for an associated item.
        [parent, parent_path(parent)]
            .into_iter()
            .find(|m| modules_at(self.new, m).any(|x| x.macros))
            .map(str::to_string)
    }

    /// A module where a macro call may declare items that are not read, and whose file
    /// changed: those items may have changed.
    fn macro_items(&mut self) {
        let (o, n) = (&self.old.1.modules, &self.new.1.modules);
        let mut paths: Vec<&str> = o
            .iter()
            .chain(n)
            .filter(|m| m.macros)
            .map(|m| m.path.as_str())
            .collect();
        paths.dedup();
        paths.sort_unstable();
        paths.dedup();
        for path in paths {
            let blobs = |at: At<'_>| {
                modules_at(at, path)
                    .map(|m| m.blob.clone())
                    .collect::<Vec<_>>()
            };
            let (a, b) = (blobs(self.old), blobs(self.new));
            if a.is_empty() || b.is_empty() || a == b {
                continue;
            }
            let p = Pub {
                path: path.to_string(),
                ns: Ns::Type,
                what: What::Derive,
            };
            let detail =
                "its file changed, and macro calls there may declare items that are not read";
            self.push(
                Class::Unknown,
                &p,
                "module",
                "macro-items",
                detail.to_string(),
            );
        }
    }

    fn changed(&mut self, a: &Pub, b: &Pub) {
        let (kind_a, kind_b) = (kind_of(self.old.0, a), kind_of(self.new.0, b));
        match (&a.what, &b.what) {
            (What::Row { file: fa, row: ra }, What::Row { file: fb, row: rb }) => {
                let (oa, ob) = (self.old.0, self.new.0);
                let (x, y) = (oa.row(*fa, *ra), ob.row(*fb, *rb));
                if x.kind != y.kind {
                    let detail = format!("{kind_a} -> {kind_b}");
                    let class = match y.kind {
                        // Uses through the alias keep working, but for literals and patterns.
                        Kind::Type => Class::Unknown,
                        _ => Class::Major,
                    };
                    return self.push(class, b, kind_b, "kind-changed", detail);
                }
                if x.kind == Kind::Impl {
                    return;
                }
                // For a trait or its items: whether users could implement it.
                let trait_ = match x.kind {
                    Kind::Trait => Some(sealed(self.old, &a.path)),
                    _ => row_at(self.old, parent_path(&a.path), Kind::Trait)
                        .map(|_| sealed(self.old, parent_path(&a.path))),
                };
                if x.kind == Kind::Trait
                    && trait_ == Some(Sealed::No)
                    && sealed(self.new, &b.path) == Sealed::Yes
                {
                    let detail = "users can no longer implement it".to_string();
                    self.push(Class::Major, b, kind_b, "trait-sealed", detail);
                }
                let found = Shapes {
                    old: (oa.surface(*fa), x),
                    new: (ob.surface(*fb), y),
                    out: Vec::new(),
                }
                .compare(trait_);
                for (class, rule, detail) in found {
                    self.push(class, b, kind_b, rule, detail);
                }
            }
            (What::Derive, What::Derive | What::Row { .. }) | (What::Row { .. }, What::Derive) => {}
            (What::External(x), What::External(y)) if x == y => {}
            (What::Unknown(why), What::Unknown(_)) => {
                if self.unread.0 == 0 {
                    self.unread.1 = why;
                }
                self.unread.0 += 1;
            }
            _ => {
                let detail = format!("{kind_a} -> {kind_b}");
                self.push(Class::Unknown, b, kind_b, "reexport-changed", detail);
            }
        }
    }

    /// Cargo features of the package: a removed one breaks users that turn it on.
    fn features(&mut self) {
        let (o, n) = (&self.old.1.features, &self.new.1.features);
        let feature = |name: &str| Pub {
            path: format!("feature {name}"),
            ns: Ns::Any,
            what: What::Derive,
        };
        for f in o.iter().filter(|f| !n.contains(f)) {
            let p = feature(f);
            self.push(
                Class::Major,
                &p,
                "feature",
                "feature-removed",
                "Cargo feature removed".into(),
            );
        }
        for f in n.iter().filter(|f| !o.contains(f)) {
            let p = feature(f);
            self.push(
                Class::Minor,
                &p,
                "feature",
                "feature-added",
                "Cargo feature added".into(),
            );
        }
    }
}

/// Traits that a blanket impl of the standard library gives from another impl: an explicit
/// impl of one may go and the type still have the trait.
const BLANKET: [&str; 9] = [
    "Into",
    "TryInto",
    "From",
    "TryFrom",
    "ToString",
    "ToOwned",
    "Borrow",
    "BorrowMut",
    "Any",
];

/// Auto traits: a type has them when its fields do, with no impl written.
const AUTO: [&str; 5] = ["Send", "Sync", "Unpin", "UnwindSafe", "RefUnwindSafe"];

/// The trait name of an impl path, `Type: Trait<..>`.
fn impl_trait(path: &str) -> &str {
    let t = path.split_once(": ").map_or("", |(_, t)| t);
    t.trim_start_matches('!')
        .split(['<', '('])
        .next()
        .unwrap_or("")
}

/// The row of kind `kind` at `path` on one side.
fn row_at(at: At, path: &str, kind: Kind) -> Option<Row> {
    items_at(at, path).find_map(|p| match p.what {
        What::Row { file, row } => Some(*at.0.row(file, row)).filter(|r| r.kind == kind),
        _ => None,
    })
}

fn modules_at<'a>(at: At<'a>, path: &str) -> impl Iterator<Item = &'a ModuleAt> + 'a {
    let modules = &at.1.modules;
    let from = modules.partition_point(|m| m.path.as_str() < path);
    let path = path.to_string();
    modules[from..].iter().take_while(move |m| m.path == path)
}

fn items_at<'a>(at: At<'a>, path: &str) -> impl Iterator<Item = &'a Pub> + 'a {
    let items = &at.1.items;
    let from = items.partition_point(|p| p.path.as_str() < path);
    let path = path.to_string();
    items[from..].iter().take_while(move |p| p.path == path)
}

/// What became of the nearest type, trait or module that holds an item.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Holder {
    Same,
    /// Not on the other side.
    Gone,
    /// Another kind of item on the other side.
    Changed,
    /// A type alias or a re-export on the other side, whose items are not listed.
    Other(String, &'static str),
}

/// The state on side `to` of the nearest holder that `path` has on side `from`.
fn holder(from: At, to: At, path: &str) -> Holder {
    let holds = |k: Kind| {
        matches!(
            k,
            Kind::Struct | Kind::Enum | Kind::Union | Kind::Trait | Kind::Mod
        )
    };
    let mut p = parent_path(path);
    while !p.is_empty() {
        let mine = items_at(from, p).find_map(|i| match i.what {
            What::Row { file, row } => Some(from.0.row(file, row).kind).filter(|&k| holds(k)),
            _ => None,
        });
        if let Some(kind) = mine {
            let theirs: Vec<&Pub> = items_at(to, p).collect();
            let row_kind = theirs.iter().find_map(|i| match i.what {
                What::Row { file, row } => Some(to.0.row(file, row).kind),
                _ => None,
            });
            return match row_kind {
                Some(k) if k == kind => Holder::Same,
                Some(Kind::Type) => Holder::Other(p.to_string(), "a type alias"),
                Some(_) => Holder::Changed,
                None if theirs.is_empty() => Holder::Gone,
                None => Holder::Other(p.to_string(), "a re-export of another crate"),
            };
        }
        p = parent_path(p);
    }
    Holder::Same
}

/// Whether users could implement the trait at `path` on one side: not if a supertrait is a
/// trait of the crate with no public path, or if an item without a default is hidden.
fn sealed(at: At, path: &str) -> Sealed {
    let (side, api) = at;
    let Some((file, row)) = items_at(at, path).find_map(|p| match p.what {
        What::Row { file, row } => Some((file, row)),
        _ => None,
    }) else {
        return Sealed::No;
    };
    let surface = side.surface(file);
    let r = &surface.rows[row as usize];
    let hidden_required = surface.children(row).any(|c| {
        let c = &surface.rows[c as usize];
        c.flags & HIDDEN != 0 && c.flags & DEFAULT == 0
    });
    if hidden_required {
        return Sealed::Yes;
    }
    let mut public: Vec<(u32, u32)> = api
        .items
        .iter()
        .filter_map(|p| match p.what {
            What::Row { file, row } => Some((file, row)),
            _ => None,
        })
        .collect();
    public.sort_unstable();
    // Whether the crate's own item definitions of `name` among `kinds` have no public path.
    let hidden = |name: &str, kinds: &[Kind]| -> Sealed {
        let world = &side.world;
        let defs = world.defs_named(name);
        let defs = defs.iter().filter(|&&id| {
            let d = world.def(id);
            d.owner == NONE && kinds.contains(&d.kind) && world.file_in_crate(id.file, api.krate)
        });
        let hidden = |id: &DefId| {
            side.row_of(*id)
                .is_none_or(|row| public.binary_search(&(id.file, row)).is_err())
        };
        let (n, h) = defs.fold((0, 0), |(n, h), id| (n + 1, h + usize::from(hidden(id))));
        match (n, h) {
            (0, _) | (_, 0) => Sealed::No,
            _ if h == n => Sealed::Yes,
            _ => Sealed::Maybe("; the trait may be sealed: a name it uses is ambiguous"),
        }
    };
    let mut verdict = Sealed::No;
    let mut weigh = |v: Sealed| match v {
        Sealed::Yes => true,
        Sealed::Maybe(_) => {
            verdict = v;
            false
        }
        Sealed::No => false,
    };
    // A supertrait with no public path.
    for atom in surface.list(r.bounds) {
        let Some(bound) = atom.strip_prefix("Self: ") else {
            continue;
        };
        let name = bound.split('<').next().unwrap_or("");
        let name = name.rsplit("::").next().unwrap_or("").trim();
        if weigh(hidden(name, &[Kind::Trait])) {
            return Sealed::Yes;
        }
    }
    // A required item whose signature names a type with no public path.
    const TYPES: [Kind; 4] = [Kind::Struct, Kind::Enum, Kind::Union, Kind::Type];
    for c in surface.children(row) {
        let c = &surface.rows[c as usize];
        if c.flags & DEFAULT != 0 || c.kind != Kind::Fn {
            continue;
        }
        let texts = surface.list(c.params).chain([surface.text(c.ty)]);
        for text in texts {
            let names = text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '$'));
            for name in names.filter(|n| n.starts_with(|ch: char| ch.is_ascii_uppercase())) {
                if weigh(hidden(name, &TYPES)) {
                    return Sealed::Yes;
                }
            }
        }
    }
    verdict
}

/// Whether a trait is sealed, so that users cannot implement it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sealed {
    No,
    Yes,
    Maybe(&'static str),
}

/// The path above the last `::` or `: `.
fn parent_path(path: &str) -> &str {
    match (path.find(": "), path.rfind("::")) {
        (Some(k), _) => &path[..k],
        (None, Some(k)) => &path[..k],
        (None, None) => "",
    }
}

/// The kind of a public path, as the output names it.
pub fn kind_of(side: &Side, p: &Pub) -> &'static str {
    match &p.what {
        What::Derive if p.path.starts_with("feature ") => "feature",
        What::Derive => "impl",
        What::External(_) => "reexport",
        What::Unknown(_) => "reexport",
        What::Row { file, row } => {
            let r = side.row(*file, *row);
            match (r.kind, r.parent != NONE) {
                (Kind::Fn, true) => "method",
                (Kind::Type, true) => "assoc type",
                (Kind::Const, true) => "assoc const",
                (k, _) => k.as_str(),
            }
        }
    }
}

/// The comparison of two rows of one public path and kind.
struct Shapes<'a> {
    old: (&'a Surface, &'a Row),
    new: (&'a Surface, &'a Row),
    out: Vec<(Class, &'static str, String)>,
}

impl Shapes<'_> {
    fn push(&mut self, class: Class, rule: &'static str, detail: String) {
        self.out.push((class, rule, detail));
    }

    /// The changes; `trait_` is set for an item of a trait.
    fn compare(mut self, trait_: Option<Sealed>) -> Vec<(Class, &'static str, String)> {
        let ((os, o), (ns, n)) = (self.old, self.new);
        let added = |f: u32| o.flags & f == 0 && n.flags & f != 0;
        let removed = |f: u32| o.flags & f != 0 && n.flags & f == 0;
        if added(MUST_USE) {
            self.push(Class::Minor, "must-use-added", "#[must_use] added".into());
        }
        if added(DEPRECATED) {
            self.push(Class::Minor, "deprecated", "#[deprecated] added".into());
        }
        self.generics();
        self.bounds(trait_);
        match o.kind {
            Kind::Fn => self.function(trait_),
            Kind::Struct | Kind::Union | Kind::Variant => self.fields(),
            Kind::Trait if o.flags & UNSAFE != n.flags & UNSAFE => self.push(
                Class::Major,
                "unsafe-changed",
                "unsafe trait changed".into(),
            ),
            Kind::Static if o.flags & MUT != n.flags & MUT => {
                self.push(Class::Major, "mut-changed", "static mut changed".into())
            }
            _ => {}
        }
        if matches!(o.kind, Kind::Struct | Kind::Enum | Kind::Union) {
            self.repr();
        }
        if o.kind == Kind::Enum {
            if added(NON_EXHAUSTIVE) {
                self.push(
                    Class::Major,
                    "non-exhaustive-added",
                    "#[non_exhaustive] added".into(),
                );
            }
            if removed(NON_EXHAUSTIVE) {
                self.push(
                    Class::Minor,
                    "non-exhaustive-removed",
                    "#[non_exhaustive] removed".into(),
                );
            }
        }
        if o.kind != Kind::Fn && os.text(o.ty) != ns.text(n.ty) {
            let (rule, what) = match o.kind {
                Kind::Variant => ("discriminant-changed", "discriminant"),
                _ => ("type-changed", "type"),
            };
            let detail = format!("{what} `{}` -> `{}`", os.text(o.ty), ns.text(n.ty));
            self.push(Class::Unknown, rule, detail);
        }
        if trait_.is_some() && o.flags & DEFAULT != 0 && n.flags & DEFAULT == 0 {
            match trait_ {
                Some(Sealed::Yes) => {}
                _ => self.push(Class::Major, "default-removed", "default removed".into()),
            }
        }
        self.out
    }

    fn function(&mut self, trait_: Option<Sealed>) {
        let ((os, o), (ns, n)) = (self.old, self.new);
        let (ro, rn) = (os.text(o.recv), ns.text(n.recv));
        if ro != rn {
            let detail = format!("receiver `{ro}` -> `{rn}`");
            match (ro, rn) {
                ("&mut self", "&self") if trait_.is_none() => {
                    self.push(Class::Minor, "receiver-changed", detail)
                }
                _ => self.push(Class::Major, "receiver-changed", detail),
            }
        }
        let (po, pn): (Vec<&str>, Vec<&str>) =
            (os.list(o.params).collect(), ns.list(n.params).collect());
        if po.len() != pn.len() {
            let detail = format!("{} parameters -> {}", po.len(), pn.len());
            self.push(Class::Major, "params-changed", detail);
        } else {
            for (k, (a, b)) in po.iter().zip(&pn).enumerate() {
                if a != b {
                    let detail = format!("parameter {} `{a}` -> `{b}`", k + 1);
                    self.push(Class::Unknown, "type-changed", detail);
                }
            }
        }
        if os.text(o.ty) != ns.text(n.ty) {
            let detail = format!("return `{}` -> `{}`", os.text(o.ty), ns.text(n.ty));
            self.push(Class::Unknown, "type-changed", detail);
        }
        let flag = |f: u32| (o.flags & f != 0, n.flags & f != 0);
        match flag(UNSAFE) {
            (false, true) => self.push(Class::Major, "unsafe-added", "now unsafe".into()),
            (true, false) if trait_.is_none() => {
                self.push(Class::Minor, "unsafe-removed", "no longer unsafe".into())
            }
            (true, false) => self.push(Class::Major, "unsafe-removed", "no longer unsafe".into()),
            _ => {}
        }
        match flag(CONST) {
            (true, false) => self.push(Class::Major, "const-removed", "no longer const".into()),
            (false, true) => self.push(Class::Minor, "const-added", "now const".into()),
            _ => {}
        }
        if flag(ASYNC).0 != flag(ASYNC).1 {
            self.push(Class::Major, "async-changed", "async changed".into());
        }
        if os.text(o.abi) != ns.text(n.abi) {
            let detail = format!("ABI `{}` -> `{}`", os.text(o.abi), ns.text(n.abi));
            self.push(Class::Major, "abi-changed", detail);
        }
    }

    /// Generic parameters: a new one without a default, or one fewer, breaks the paths that
    /// name the item with arguments.
    fn generics(&mut self) {
        let ((os, o), (ns, n)) = (self.old, self.new);
        let count = |s: &Surface, r: &Row, kind: GenKind| {
            let gens = s.run(&s.gens, r.gens).iter().filter(|g| g.kind == kind);
            let (mut req, mut all) = (0, 0);
            for g in gens {
                all += 1;
                req += usize::from(!g.default);
            }
            (req, all)
        };
        let is_fn = o.kind == Kind::Fn;
        let (lo, ln) = (
            count(os, o, GenKind::Lifetime),
            count(ns, n, GenKind::Lifetime),
        );
        if lo != ln {
            let detail = format!("{} lifetime parameters -> {}", lo.1, ln.1);
            match is_fn {
                true => self.push(Class::Unknown, "generics-changed", detail),
                false => self.push(Class::Major, "generics-changed", detail),
            }
        }
        for kind in [GenKind::Type, GenKind::Const] {
            let (a, b) = (count(os, o, kind), count(ns, n, kind));
            if a == b {
                continue;
            }
            let what = match kind {
                GenKind::Type => "type",
                _ => "const",
            };
            let detail = format!(
                "{} {what} parameters ({} required) -> {} ({} required)",
                a.1, a.0, b.1, b.0
            );
            // A function with `impl Trait` parameters takes no turbofish.
            let turbofish = !(is_fn && os.list(o.params).any(|p| p.starts_with("impl ")));
            // A type breaks only where a use must name more arguments or may name fewer.
            if !is_fn && b.0 <= a.0 && b.1 >= a.1 {
                self.push(Class::Minor, "generics-defaulted", detail);
            } else if turbofish {
                self.push(Class::Major, "generics-changed", detail);
            } else {
                self.push(Class::Unknown, "generics-changed", detail);
            }
        }
    }

    /// Bounds: a new bound breaks the users that do not meet it, a removed one is a
    /// relaxation; for a trait, a new supertrait breaks its implementations and a removed one
    /// the users that rely on it.
    fn bounds(&mut self, trait_: Option<Sealed>) {
        let ((os, o), (ns, n)) = (self.old, self.new);
        let (a, b): (Vec<&str>, Vec<&str>) =
            (os.list(o.bounds).collect(), ns.list(n.bounds).collect());
        // `T: ?Sized` takes a bound away: adding it relaxes, removing it adds `Sized`.
        let relaxes = |x: &&str| x.contains(": ?");
        let plus: Vec<&str> = b
            .iter()
            .chain(&a)
            .filter(|x| a.contains(x) != b.contains(x))
            .filter(|x| b.contains(x) != relaxes(x))
            .copied()
            .collect();
        let minus: Vec<&str> = a
            .iter()
            .chain(&b)
            .filter(|x| a.contains(x) != b.contains(x))
            .filter(|x| a.contains(x) != relaxes(x))
            .copied()
            .collect();
        if plus.is_empty() && minus.is_empty() {
            return;
        }
        let list = |v: &[&str]| {
            v.iter()
                .map(|x| format!("`{x}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        // A trait's or an associated type's own bounds, `Self: ..`.
        let own = |v: &[&str]| v.iter().all(|x| x.starts_with("Self: "));
        let sealed = match o.kind {
            Kind::Trait => trait_,
            Kind::Type if trait_.is_some() => trait_,
            _ => None,
        };
        match (sealed, plus.is_empty(), minus.is_empty()) {
            (Some(s), false, true) if own(&plus) => match s {
                Sealed::Yes => self.push(
                    Class::Minor,
                    "bound-added",
                    format!("added {}", list(&plus)),
                ),
                Sealed::No => self.push(
                    Class::Major,
                    "bound-added",
                    format!("added {}", list(&plus)),
                ),
                Sealed::Maybe(why) => self.push(
                    Class::Unknown,
                    "bound-added",
                    format!("added {}; the trait {why}", list(&plus)),
                ),
            },
            (Some(_), true, false) if own(&minus) => self.push(
                Class::Major,
                "bound-removed",
                format!("removed {}", list(&minus)),
            ),
            (None, false, true) => self.push(
                Class::Major,
                "bound-added",
                format!("added {}", list(&plus)),
            ),
            (None, true, false) => self.push(
                Class::Minor,
                "bound-removed",
                format!("removed {}", list(&minus)),
            ),
            _ => {
                let detail = format!("added {}; removed {}", list(&plus), list(&minus));
                self.push(Class::Unknown, "bounds-changed", detail);
            }
        }
    }

    fn fields(&mut self) {
        let ((os, o), (ns, n)) = (self.old, self.new);
        let visible = |f: &Field| f.public && !f.hidden;
        let (fo, fn_) = (os.run(&os.fields, o.fields), ns.run(&ns.fields, n.fields));
        let variant = o.kind == Kind::Variant;
        // A struct literal or an exhaustive pattern can name every field.
        let literal = o.kind != Kind::Union
            && o.flags & NON_EXHAUSTIVE == 0
            && (variant || fo.iter().all(visible));
        let named = |s: &Surface, f: &Field| s.text(f.name).to_string();
        let shape = |r: &Row| r.flags & (TUPLE | UNIT);
        if shape(o) != shape(n) && (literal || fo.iter().any(visible)) {
            let kind = |r: &Row| match shape(r) {
                TUPLE => "tuple",
                UNIT => "unit",
                _ => "named fields",
            };
            let detail = format!("{} -> {}", kind(o), kind(n));
            // The fields of another kind are other fields: the kind says it.
            return self.push(Class::Major, "struct-kind-changed", detail);
        }
        for f in fo.iter().filter(|f| variant || visible(f)) {
            let name = named(os, f);
            match fn_.iter().find(|g| named(ns, g) == name) {
                Some(g) if variant || visible(g) => {
                    if os.text(f.ty) != ns.text(g.ty) {
                        let detail =
                            format!("field `{name}`: `{}` -> `{}`", os.text(f.ty), ns.text(g.ty));
                        self.push(Class::Unknown, "type-changed", detail);
                    }
                }
                _ => self.push(
                    Class::Major,
                    "field-removed",
                    format!("pub field `{name}` removed or hidden"),
                ),
            }
        }
        for g in fn_ {
            let name = named(ns, g);
            if fo.iter().any(|f| named(os, f) == name) {
                continue;
            }
            match (literal, variant || visible(g)) {
                (true, _) => {
                    let detail = match variant {
                        true => format!("field `{name}` added to an exhaustive variant"),
                        false => {
                            format!("field `{name}` added to a struct that a literal can build")
                        }
                    };
                    self.push(Class::Major, "field-added", detail);
                }
                (false, true) => self.push(
                    Class::Minor,
                    "field-added",
                    format!("pub field `{name}` added"),
                ),
                (false, false) => {}
            }
        }
        if o.flags & NON_EXHAUSTIVE == 0 && n.flags & NON_EXHAUSTIVE != 0 && literal {
            self.push(
                Class::Major,
                "non-exhaustive-added",
                "#[non_exhaustive] added".into(),
            );
        }
        if o.flags & NON_EXHAUSTIVE != 0 && n.flags & NON_EXHAUSTIVE == 0 {
            self.push(
                Class::Minor,
                "non-exhaustive-removed",
                "#[non_exhaustive] removed".into(),
            );
        }
    }

    fn repr(&mut self) {
        let ((os, o), (ns, n)) = (self.old, self.new);
        let (a, b): (Vec<&str>, Vec<&str>) = (os.list(o.repr).collect(), ns.list(n.repr).collect());
        for r in a.iter().filter(|r| !b.contains(r)) {
            self.push(Class::Major, "repr-changed", format!("repr `{r}` removed"));
        }
        for r in b.iter().filter(|r| !a.contains(r)) {
            match r.starts_with("packed") || r.starts_with("align") {
                true => self.push(Class::Major, "repr-changed", format!("repr `{r}` added")),
                false => self.push(Class::Minor, "repr-changed", format!("repr `{r}` added")),
            }
        }
    }
}
