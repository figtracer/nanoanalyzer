//! Per-file outline: a pure function of a `.rs` file's bytes.

use std::io;

use ra_ap_syntax::{
    AstNode, Edition, NodeOrToken, SourceFile, SyntaxElement, SyntaxKind, SyntaxNode, TextSize,
    WalkEvent,
    ast::{self, HasAttrs, HasModuleItem, HasName},
};

use crate::codec::{Reader, Writer};

const MAGIC: &[u8; 4] = b"NAOL";
const FORMAT: u8 = 3;

/// Every file is parsed with one fixed edition, because the edition is a crate-level fact that
/// the bytes of a blob do not carry.
const EDITION: Edition = Edition::Edition2024;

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

const KINDS: [Kind; 15] = [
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

    fn from_u8(v: u8) -> io::Result<Kind> {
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
        w.varint(self.items.len() as u64);
        for it in &self.items {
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
        }
        w.varint(self.toplevel.len() as u64);
        for t in &self.toplevel {
            w.str(&t.label);
            w.varint(t.line.into());
            w.fixed(&t.hash);
        }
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
            });
        }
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
            defs,
            idents,
        })
    }
}

/// Parses a file and builds its outline. Invalid UTF-8 is replaced lossily, and the parser
/// recovers from syntax errors, so this never fails.
pub fn parse(bytes: &[u8]) -> Outline {
    let text = String::from_utf8_lossy(bytes);
    let file = SourceFile::parse(&text, EDITION).tree();
    let mut b = Builder {
        line_starts: line_starts(&text),
        out: Outline::default(),
        local: false,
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
    let lexed = ra_ap_parser::LexedStr::new(EDITION, &text);
    let mut lines = Vec::new();
    for i in 0..lexed.len() {
        if lexed.kind(i) == SyntaxKind::IDENT && lexed.text(i).trim_start_matches("r#") == ident {
            let line = line_of(&starts, lexed.text_start(i) as u32);
            if lines.last() != Some(&line) {
                lines.push(line);
            }
        }
    }
    lines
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
    let lexed = ra_ap_parser::LexedStr::new(EDITION, &text);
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
    let mut out = Vec::new();
    for j in 0..toks.len() {
        if kind(j) != IDENT || lexed.text(toks[j]).trim_start_matches("r#") != ident {
            continue;
        }
        let how = if colon2(j) {
            let mut k = j - 2;
            let mut seg = String::new();
            if k >= 1 && kind(k - 1) == R_ANGLE {
                // Walk back over a generic argument list to its `<`; `->` is not a bracket.
                let mut depth = 0i32;
                let mut m = k - 1;
                loop {
                    match kind(m) {
                        R_ANGLE if !(m >= 1 && kind(m - 1) == MINUS) => depth += 1,
                        L_ANGLE => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 || m == 0 {
                        break;
                    }
                    m -= 1;
                }
                if depth == 0 {
                    if colon2(m) {
                        seg = name(m - 3);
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

struct Builder {
    line_starts: Vec<u32>,
    out: Outline,
    /// Inside a body: items go to [`Outline::defs`], and `mod` and `use` are not recorded.
    local: bool,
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
                ast::Item::Const(it) => self.with_body(Kind::Const, &it, container),
                ast::Item::Static(it) => self.with_body(Kind::Static, &it, container),
                ast::Item::MacroRules(it) => self.named(Kind::MacroRules, &it, container),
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
                    if let Some(list) = it.item_list() {
                        container.push(name);
                        self.items(list.items(), container);
                        container.pop();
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
                    let Some(list) = it.extern_item_list() else {
                        continue;
                    };
                    for ext in list.extern_items() {
                        match ext {
                            ast::ExternItem::Fn(it) => self.named(Kind::Fn, &it, container),
                            ast::ExternItem::Static(it) => self.named(Kind::Static, &it, container),
                            ast::ExternItem::TypeAlias(it) => {
                                self.named(Kind::Type, &it, container)
                            }
                            ast::ExternItem::MacroCall(_) => {}
                        }
                    }
                }
                ast::Item::Use(_) if self.local => {}
                ast::Item::Use(it) => {
                    let Some(tree) = it.use_tree() else { continue };
                    let line =
                        self.push(Kind::Use, normalize(tree.syntax()), it.syntax(), container);
                    let mut leaves = Vec::new();
                    flatten_use(&tree, "", &mut leaves);
                    for (path, alias, glob) in leaves {
                        self.out.uses.push(UseEdge {
                            container: container.clone(),
                            path,
                            alias,
                            glob,
                            line,
                        });
                    }
                }
                ast::Item::MacroCall(_) | ast::Item::ExternCrate(_) | ast::Item::AsmExpr(_) => {}
            }
        }
    }

    fn assoc_items(&mut self, items: impl Iterator<Item = ast::AssocItem>, container: &[String]) {
        for item in items {
            match item {
                ast::AssocItem::Fn(it) => self.with_body(Kind::Fn, &it, container),
                ast::AssocItem::Const(it) => self.with_body(Kind::Const, &it, container),
                ast::AssocItem::TypeAlias(it) => self.named(Kind::Type, &it, container),
                ast::AssocItem::MacroCall(_) => {}
            }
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
        let head = node
            .children_with_tokens()
            .find(|el| !is_attr(el.kind()) && !el.kind().is_trivia())
            .map_or(node.text_range().start(), |el| el.text_range().start());
        line_of(&self.line_starts, head.into())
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
        });
        line
    }
}

/// Hashes a token sequence. A comma before a closing bracket is left out, as in
/// [`push_token`], so rustfmt's trailing commas do not change the hash.
#[derive(Default)]
struct TokenHasher {
    h: blake3::Hasher,
    comma: bool,
}

impl TokenHasher {
    fn push(&mut self, text: &str) {
        if self.comma && !matches!(text, ")" | "]" | "}") {
            self.h.update(b",\0");
        }
        self.comma = text == ",";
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

/// The item header, normalized by [`push_token`].
fn signature(node: &SyntaxNode, body: TextSize) -> String {
    let mut out = String::new();
    let mut space = false;
    for el in node.children_with_tokens() {
        if el.text_range().start() >= body {
            break;
        }
        if is_attr(el.kind()) {
            continue;
        }
        match el {
            NodeOrToken::Token(t) => {
                push_token(&mut out, &mut space, t.kind().is_trivia(), t.text())
            }
            NodeOrToken::Node(n) => {
                for t in n
                    .descendants_with_tokens()
                    .filter_map(NodeOrToken::into_token)
                {
                    push_token(&mut out, &mut space, t.kind().is_trivia(), t.text());
                }
            }
        }
    }
    out.strip_suffix(',').map(str::to_string).unwrap_or(out)
}

/// The node's tokens, normalized by [`push_token`].
fn normalize(node: &SyntaxNode) -> String {
    let mut out = String::new();
    let mut space = false;
    for t in node
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
    {
        push_token(&mut out, &mut space, t.kind().is_trivia(), t.text());
    }
    out
}

/// Appends a token so that one-line and rustfmt's multi-line layouts give the same text: a run
/// of trivia becomes one space, except after an opening bracket and before a closing bracket
/// or a comma, and a trailing comma before a closing bracket is dropped.
fn push_token(out: &mut String, space: &mut bool, trivia: bool, text: &str) {
    if trivia {
        *space = !out.is_empty();
        return;
    }
    let closing = matches!(text, ")" | "]" | "}");
    if closing && out.ends_with(',') {
        out.pop();
    }
    if *space && !closing && text != "," && !out.ends_with(['(', '[', '{']) {
        out.push(' ');
    }
    *space = false;
    out.push_str(text);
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
                h.push(t.text());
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
        NodeOrToken::Token(t) => return h.push(t.text()),
    };
    while let Some(event) = walk.next() {
        match event {
            WalkEvent::Enter(NodeOrToken::Node(n)) if is_indexed(n.kind()) => walk.skip_subtree(),
            WalkEvent::Enter(NodeOrToken::Token(t)) if !t.kind().is_trivia() => h.push(t.text()),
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

/// Flattens a use tree into `(path, alias, glob)` leaves.
fn flatten_use(tree: &ast::UseTree, prefix: &str, out: &mut Vec<(String, Option<String>, bool)>) {
    let mut path = prefix.to_string();
    if let Some(p) = tree.path() {
        let p: String = p
            .syntax()
            .descendants_with_tokens()
            .filter_map(NodeOrToken::into_token)
            .filter(|t| !t.kind().is_trivia())
            .map(|t| t.text().to_string())
            .collect();
        if !path.is_empty() {
            path.push_str("::");
        }
        path.push_str(&p);
    }
    if let Some(list) = tree.use_tree_list() {
        for t in list.use_trees() {
            flatten_use(&t, &path, out);
        }
    } else if tree.star_token().is_some() {
        out.push((path, None, true));
    } else {
        // `a::{self}` imports `a`.
        let path = path
            .strip_suffix("::self")
            .map(str::to_string)
            .unwrap_or(path);
        let alias = tree.rename().map(|r| match r.name() {
            Some(n) => n.text().to_string(),
            None => "_".to_string(),
        });
        out.push((path, alias, false));
    }
}

fn line_starts(text: &str) -> Vec<u32> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i as u32 + 1))
        .collect()
}

fn line_of(starts: &[u32], offset: u32) -> u32 {
    starts.partition_point(|&s| s <= offset) as u32
}
