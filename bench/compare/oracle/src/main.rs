//! Independent item extractor for checking `nanoanalyzer item-diff`.
//!
//! Reads file paths on stdin, one per line, and prints one JSON object per file on stdout:
//! the items that `item-diff` compares (not `use`), each with kind, container, name, line, the
//! normalized signature, and hashes of the body and of the attributes; and the file-level code.
//! It parses with `syn`, not with rust-analyzer's parser, and normalizes rustfmt's layout
//! choices on the syntax tree, so it shares no code with nanoanalyzer.

use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};
use quote::ToTokens;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, Write};
use syn::visit_mut::VisitMut;

const TUPLE_OK: &[&str] = &[
    "return", "in", "match", "if", "while", "break", "yield", "else", "move", "as", "let", "for",
    "where", "dyn", "impl", "mut", "ref", "box", "const", "static", "type", "unsafe", "await",
];

/// Tokens as text, one space apart, without the trailing commas that rustfmt adds or removes.
fn norm(ts: TokenStream) -> String {
    let mut out = String::new();
    norm_into(ts, &mut out);
    out
}

fn norm_into(ts: TokenStream, out: &mut String) {
    let toks: Vec<TokenTree> = ts.into_iter().collect();
    for (i, t) in toks.iter().enumerate() {
        match t {
            TokenTree::Punct(p) if p.as_char() == ',' => {
                // A comma before the `>` of a generic list.
                if let Some(TokenTree::Punct(n)) = toks.get(i + 1) {
                    if n.as_char() == '>' {
                        continue;
                    }
                }
                out.push_str(", ");
            }
            TokenTree::Group(g) => {
                let (open, close) = match g.delimiter() {
                    Delimiter::Parenthesis => ("(", ")"),
                    Delimiter::Brace => ("{", "}"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::None => ("", ""),
                };
                let inner: Vec<TokenTree> = g.stream().into_iter().collect();
                let commas = inner
                    .iter()
                    .filter(|t| matches!(t, TokenTree::Punct(p) if p.as_char() == ','))
                    .count();
                let trailing =
                    matches!(inner.last(), Some(TokenTree::Punct(p)) if p.as_char() == ',');
                let keep = trailing
                    && g.delimiter() == Delimiter::Parenthesis
                    && commas == 1
                    && tuple_context(&toks[..i]);
                let n = if trailing && !keep {
                    inner.len() - 1
                } else {
                    inner.len()
                };
                out.push_str(open);
                out.push(' ');
                norm_into(inner[..n].iter().cloned().collect(), out);
                out.push_str(close);
                out.push(' ');
            }
            TokenTree::Punct(p) => {
                out.push(p.as_char());
                if p.spacing() == Spacing::Alone {
                    out.push(' ');
                }
            }
            other => {
                out.push_str(&other.to_string());
                out.push(' ');
            }
        }
    }
}

/// Whether a parenthesized group after these tokens is a tuple rather than arguments.
fn tuple_context(before: &[TokenTree]) -> bool {
    match before.last() {
        None => true,
        Some(TokenTree::Ident(id)) => TUPLE_OK.contains(&id.to_string().as_str()),
        Some(TokenTree::Group(g)) => g.delimiter() == Delimiter::Brace,
        Some(TokenTree::Punct(p)) => match p.as_char() {
            '!' => false,
            '>' => matches!(before.get(before.len().wrapping_sub(2)),
                Some(TokenTree::Punct(q)) if q.spacing() == Spacing::Joint
                    && (q.as_char() == '-' || q.as_char() == '=')),
            _ => true,
        },
        Some(TokenTree::Literal(_)) => true,
    }
}

fn hash(s: &str) -> String {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// rustfmt's layout choices that do not change the meaning.
struct Layout;

fn tail_expr(b: &syn::Block) -> Option<syn::Expr> {
    if b.stmts.len() != 1 {
        return None;
    }
    match &b.stmts[0] {
        syn::Stmt::Expr(e, None) => Some(e.clone()),
        syn::Stmt::Macro(m) if m.semi_token.is_none() && m.attrs.is_empty() => {
            Some(syn::Expr::Macro(syn::ExprMacro {
                attrs: vec![],
                mac: m.mac.clone(),
            }))
        }
        _ => None,
    }
}

fn unbrace(e: &syn::Expr) -> Option<syn::Expr> {
    if let syn::Expr::Block(b) = e {
        if b.attrs.is_empty() && b.label.is_none() {
            return tail_expr(&b.block);
        }
    }
    None
}

impl VisitMut for Layout {
    fn visit_arm_mut(&mut self, arm: &mut syn::Arm) {
        while let Some(e) = unbrace(&arm.body) {
            *arm.body = e;
        }
        arm.comma = None;
        syn::visit_mut::visit_arm_mut(self, arm);
    }
    fn visit_expr_closure_mut(&mut self, c: &mut syn::ExprClosure) {
        if matches!(c.output, syn::ReturnType::Default) {
            while let Some(e) = unbrace(&c.body) {
                *c.body = e;
            }
        }
        syn::visit_mut::visit_expr_closure_mut(self, c);
    }
    fn visit_block_mut(&mut self, b: &mut syn::Block) {
        if let Some(syn::Stmt::Expr(e, semi)) = b.stmts.last_mut() {
            if matches!(
                e,
                syn::Expr::Return(_) | syn::Expr::Break(_) | syn::Expr::Continue(_)
            ) {
                *semi = None;
            }
        }
        syn::visit_mut::visit_block_mut(self, b);
    }
}

fn toks<T: ToTokens>(t: &T) -> TokenStream {
    t.to_token_stream()
}

fn attrs_text(attrs: &[syn::Attribute]) -> String {
    let mut s = String::new();
    for a in attrs {
        s.push_str(&norm(toks(a)));
        s.push('\n');
    }
    s
}

fn nospace(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

struct Item {
    kind: &'static str,
    container: Vec<String>,
    name: String,
    line: usize,
    sig: String,
    body: String,
    attrs: String,
    span: Option<(usize, usize, usize, usize)>,
}

struct Top {
    label: String,
    line: usize,
    hash: String,
}

#[derive(Default)]
struct Out {
    items: Vec<Item>,
    top: Vec<Top>,
}

fn line_of<T: ToTokens>(t: &T) -> usize {
    t.to_token_stream()
        .into_iter()
        .next()
        .map_or(0, |t| t.span().start().line)
}

/// Lines and columns of the first and the last token, as proc-macro2 reports them.
fn span_of<T: ToTokens>(t: &T) -> Option<(usize, usize, usize, usize)> {
    let ts: Vec<TokenTree> = t.to_token_stream().into_iter().collect();
    let (a, b) = (ts.first()?.span().start(), ts.last()?.span().end());
    Some((a.line, a.column, b.line, b.column))
}

fn generics_sig(g: &syn::Generics) -> TokenStream {
    let mut ts = toks(g);
    if let Some(w) = &g.where_clause {
        ts.extend(toks(w));
    }
    ts
}

fn fields_parts(fields: &syn::Fields, attrs: &mut String) -> TokenStream {
    let mut f = fields.clone();
    for field in f.iter_mut() {
        attrs.push_str(&attrs_text(&field.attrs));
        field.attrs.clear();
    }
    toks(&f)
}

impl Out {
    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        kind: &'static str,
        container: &[String],
        name: String,
        line: usize,
        sig: TokenStream,
        body: TokenStream,
        attrs: String,
    ) {
        self.items.push(Item {
            kind,
            container: container.to_vec(),
            name,
            line,
            sig: norm(sig),
            body: hash(&norm(body)),
            attrs: hash(&attrs),
            span: None,
        });
    }

    fn items(&mut self, items: &[syn::Item], container: &mut Vec<String>, file_level: bool) {
        for item in items {
            self.item(item, container, file_level);
        }
    }

    fn item(&mut self, item: &syn::Item, container: &mut Vec<String>, file_level: bool) {
        let n = self.items.len();
        self.item_inner(item, container, file_level);
        if let Some(it) = self.items.get_mut(n) {
            if it.span.is_none() {
                it.span = span_of(item);
            }
        }
    }

    fn item_inner(&mut self, item: &syn::Item, container: &mut Vec<String>, file_level: bool) {
        use syn::Item as I;
        match item {
            I::Fn(f) => {
                let mut sig = toks(&f.vis);
                sig.extend(toks(&f.sig));
                self.push(
                    "fn",
                    container,
                    f.sig.ident.to_string(),
                    line_of(&f.sig),
                    sig,
                    toks(&f.block),
                    attrs_text(&f.attrs),
                );
            }
            I::Struct(s) => {
                let mut attrs = attrs_text(&s.attrs);
                let mut sig = toks(&s.vis);
                sig.extend(toks(&s.struct_token));
                sig.extend(toks(&s.ident));
                sig.extend(toks(&s.generics));
                let body = match &s.fields {
                    syn::Fields::Named(_) => {
                        if let Some(w) = &s.generics.where_clause {
                            sig.extend(toks(w));
                        }
                        fields_parts(&s.fields, &mut attrs)
                    }
                    syn::Fields::Unnamed(_) => {
                        sig.extend(fields_parts(&s.fields, &mut attrs));
                        if let Some(w) = &s.generics.where_clause {
                            sig.extend(toks(w));
                        }
                        toks(&s.semi_token)
                    }
                    syn::Fields::Unit => {
                        if let Some(w) = &s.generics.where_clause {
                            sig.extend(toks(w));
                        }
                        toks(&s.semi_token)
                    }
                };
                self.push(
                    "struct",
                    container,
                    s.ident.to_string(),
                    line_of(&s.struct_token),
                    sig,
                    body,
                    attrs,
                );
            }
            I::Union(u) => {
                let mut attrs = attrs_text(&u.attrs);
                let mut sig = toks(&u.vis);
                sig.extend(toks(&u.union_token));
                sig.extend(toks(&u.ident));
                sig.extend(generics_sig(&u.generics));
                let body = fields_parts(&syn::Fields::Named(u.fields.clone()), &mut attrs);
                self.push(
                    "union",
                    container,
                    u.ident.to_string(),
                    line_of(&u.union_token),
                    sig,
                    body,
                    attrs,
                );
            }
            I::Enum(e) => {
                let mut attrs = attrs_text(&e.attrs);
                let mut sig = toks(&e.vis);
                sig.extend(toks(&e.enum_token));
                sig.extend(toks(&e.ident));
                sig.extend(generics_sig(&e.generics));
                let mut variants = e.variants.clone();
                for v in variants.iter_mut() {
                    attrs.push_str(&attrs_text(&v.attrs));
                    v.attrs.clear();
                    for f in v.fields.iter_mut() {
                        attrs.push_str(&attrs_text(&f.attrs));
                        f.attrs.clear();
                    }
                }
                let mut body = TokenStream::new();
                syn::token::Brace::default().surround(&mut body, |t| variants.to_tokens(t));
                self.push(
                    "enum",
                    container,
                    e.ident.to_string(),
                    line_of(&e.enum_token),
                    sig,
                    body,
                    attrs,
                );
            }
            I::Type(t) => {
                let mut sig = toks(&t.vis);
                sig.extend(toks(&t.type_token));
                sig.extend(toks(&t.ident));
                sig.extend(toks(&t.generics));
                sig.extend(toks(&t.eq_token));
                sig.extend(toks(&t.ty));
                if let Some(w) = &t.generics.where_clause {
                    sig.extend(toks(w));
                }
                self.push(
                    "type",
                    container,
                    t.ident.to_string(),
                    line_of(&t.type_token),
                    sig,
                    toks(&t.semi_token),
                    attrs_text(&t.attrs),
                );
            }
            I::Const(c) => {
                let mut sig = toks(&c.vis);
                sig.extend(toks(&c.const_token));
                sig.extend(toks(&c.ident));
                sig.extend(toks(&c.generics));
                sig.extend(toks(&c.colon_token));
                sig.extend(toks(&c.ty));
                let mut body = toks(&c.eq_token);
                body.extend(toks(&c.expr));
                body.extend(toks(&c.semi_token));
                let name = c.ident.to_string();
                self.push(
                    "const",
                    container,
                    name,
                    line_of(&c.const_token),
                    sig,
                    body,
                    attrs_text(&c.attrs),
                );
            }
            I::Static(s) => {
                let mut sig = toks(&s.vis);
                sig.extend(toks(&s.static_token));
                sig.extend(toks(&s.mutability));
                sig.extend(toks(&s.ident));
                sig.extend(toks(&s.colon_token));
                sig.extend(toks(&s.ty));
                let mut body = toks(&s.eq_token);
                body.extend(toks(&s.expr));
                body.extend(toks(&s.semi_token));
                self.push(
                    "static",
                    container,
                    s.ident.to_string(),
                    line_of(&s.static_token),
                    sig,
                    body,
                    attrs_text(&s.attrs),
                );
            }
            I::Macro(m) => {
                if let Some(name) = &m.ident {
                    let mut sig = toks(&m.mac.path);
                    sig.extend(toks(&m.mac.bang_token));
                    sig.extend(toks(name));
                    let mut body = TokenStream::new();
                    let tokens = m.mac.tokens.clone();
                    match &m.mac.delimiter {
                        syn::MacroDelimiter::Paren(p) => {
                            p.surround(&mut body, |t| t.extend(tokens))
                        }
                        syn::MacroDelimiter::Brace(p) => {
                            p.surround(&mut body, |t| t.extend(tokens))
                        }
                        syn::MacroDelimiter::Bracket(p) => {
                            p.surround(&mut body, |t| t.extend(tokens))
                        }
                    }
                    body.extend(toks(&m.semi_token));
                    self.push(
                        "macro_rules",
                        container,
                        name.to_string(),
                        line_of(&m.mac.path),
                        sig,
                        body,
                        attrs_text(&m.attrs),
                    );
                } else if file_level {
                    let label = format!("{}!", nospace(&toks(&m.mac.path).to_string()));
                    self.top.push(Top {
                        label,
                        line: line_of(&m.mac.path),
                        hash: hash(&norm(toks(m))),
                    });
                }
            }
            I::Mod(m) => {
                let mut sig = toks(&m.vis);
                sig.extend(toks(&m.unsafety));
                sig.extend(toks(&m.mod_token));
                sig.extend(toks(&m.ident));
                let mut attrs = String::new();
                let mut body = TokenStream::new();
                let mut inner = Vec::new();
                for a in &m.attrs {
                    if matches!(a.style, syn::AttrStyle::Inner(_)) {
                        inner.push(a.clone());
                    }
                }
                let outer: Vec<_> = m
                    .attrs
                    .iter()
                    .filter(|a| matches!(a.style, syn::AttrStyle::Outer))
                    .cloned()
                    .collect();
                attrs.push_str(&attrs_text(&outer));
                attrs.push_str(&attrs_text(&inner));
                match &m.content {
                    Some((_, items)) => {
                        let rest: Vec<&syn::Item> = items.iter().filter(|i| !indexed(i)).collect();
                        syn::token::Brace::default().surround(&mut body, |t| {
                            for i in &rest {
                                i.to_tokens(t)
                            }
                        });
                    }
                    None => body.extend(toks(&m.semi)),
                }
                self.push(
                    "mod",
                    container,
                    m.ident.to_string(),
                    line_of(&m.mod_token),
                    sig,
                    body,
                    attrs,
                );
                if let Some((_, items)) = &m.content {
                    container.push(m.ident.to_string());
                    self.items(items, container, false);
                    container.pop();
                }
            }
            I::Impl(i) => {
                let ty = toks(&*i.self_ty).to_string();
                let (name, seg) = match &i.trait_ {
                    Some((neg, path, _)) => {
                        let neg = if neg.is_some() { "!" } else { "" };
                        let tr = toks(path).to_string();
                        (
                            format!("impl {neg}{tr} for {ty}"),
                            format!("<{ty} as {neg}{tr}>"),
                        )
                    }
                    None => (format!("impl {ty}"), ty),
                };
                let mut sig = toks(&i.defaultness);
                sig.extend(toks(&i.unsafety));
                sig.extend(toks(&i.impl_token));
                sig.extend(toks(&i.generics));
                if let Some((neg, path, f)) = &i.trait_ {
                    sig.extend(toks(neg));
                    sig.extend(toks(path));
                    sig.extend(toks(f));
                }
                sig.extend(toks(&i.self_ty));
                if let Some(w) = &i.generics.where_clause {
                    sig.extend(toks(w));
                }
                let mut body = TokenStream::new();
                syn::token::Brace::default().surround(&mut body, |t| {
                    for it in &i.items {
                        if let syn::ImplItem::Macro(_) | syn::ImplItem::Verbatim(_) = it {
                            it.to_tokens(t)
                        }
                    }
                });
                self.push(
                    "impl",
                    container,
                    name,
                    line_of(&i.impl_token),
                    sig,
                    body,
                    attrs_text(&i.attrs),
                );
                container.push(seg);
                for it in &i.items {
                    self.impl_item(it, container);
                }
                container.pop();
            }
            I::Trait(tr) => {
                let mut sig = toks(&tr.vis);
                sig.extend(toks(&tr.unsafety));
                sig.extend(toks(&tr.auto_token));
                sig.extend(toks(&tr.trait_token));
                sig.extend(toks(&tr.ident));
                sig.extend(toks(&tr.generics));
                sig.extend(toks(&tr.colon_token));
                sig.extend(toks(&tr.supertraits));
                if let Some(w) = &tr.generics.where_clause {
                    sig.extend(toks(w));
                }
                let mut body = TokenStream::new();
                syn::token::Brace::default().surround(&mut body, |t| {
                    for it in &tr.items {
                        if let syn::TraitItem::Macro(_) | syn::TraitItem::Verbatim(_) = it {
                            it.to_tokens(t)
                        }
                    }
                });
                self.push(
                    "trait",
                    container,
                    tr.ident.to_string(),
                    line_of(&tr.trait_token),
                    sig,
                    body,
                    attrs_text(&tr.attrs),
                );
                container.push(tr.ident.to_string());
                for it in &tr.items {
                    self.trait_item(it, container);
                }
                container.pop();
            }
            I::ForeignMod(fm) => {
                let header = norm(toks(&fm.abi));
                let battrs = attrs_text(&fm.attrs);
                for fi in &fm.items {
                    let n = self.items.len();
                    match fi {
                        syn::ForeignItem::Fn(f) => {
                            let mut sig = toks(&f.vis);
                            sig.extend(toks(&f.sig));
                            self.push(
                                "fn",
                                container,
                                f.sig.ident.to_string(),
                                line_of(&f.sig),
                                sig,
                                toks(&f.semi_token),
                                format!("{battrs}{}", attrs_text(&f.attrs)),
                            );
                        }
                        syn::ForeignItem::Static(s) => {
                            let mut sig = toks(&s.vis);
                            sig.extend(toks(&s.static_token));
                            sig.extend(toks(&s.mutability));
                            sig.extend(toks(&s.ident));
                            sig.extend(toks(&s.colon_token));
                            sig.extend(toks(&s.ty));
                            self.push(
                                "static",
                                container,
                                s.ident.to_string(),
                                line_of(&s.static_token),
                                sig,
                                toks(&s.semi_token),
                                format!("{battrs}{}", attrs_text(&s.attrs)),
                            );
                        }
                        syn::ForeignItem::Type(t) => {
                            let mut sig = toks(&t.vis);
                            sig.extend(toks(&t.type_token));
                            sig.extend(toks(&t.ident));
                            sig.extend(toks(&t.generics));
                            self.push(
                                "type",
                                container,
                                t.ident.to_string(),
                                line_of(&t.type_token),
                                sig,
                                toks(&t.semi_token),
                                format!("{battrs}{}", attrs_text(&t.attrs)),
                            );
                        }
                        _ => {}
                    }
                    for it in &mut self.items[n..] {
                        it.sig = format!("{header} {}", it.sig);
                        it.span = span_of(fi);
                    }
                }
                if file_level {
                    let mut sig = toks(&fm.unsafety);
                    sig.extend(toks(&fm.abi));
                    self.top.push(Top {
                        label: nospace(&sig.to_string()),
                        line: line_of(&fm.abi),
                        hash: hash(&norm(toks(fm))),
                    });
                }
            }
            I::ExternCrate(e) if file_level => {
                let mut sig = toks(&e.vis);
                sig.extend(toks(&e.extern_token));
                sig.extend(toks(&e.crate_token));
                sig.extend(toks(&e.ident));
                if let Some((a, r)) = &e.rename {
                    sig.extend(toks(a));
                    sig.extend(toks(r));
                }
                self.top.push(Top {
                    label: nospace(&sig.to_string()),
                    line: line_of(&e.extern_token),
                    hash: hash(&norm(toks(e))),
                });
            }
            _ => {}
        }
    }

    fn impl_item(&mut self, it: &syn::ImplItem, container: &mut [String]) {
        let n = self.items.len();
        self.impl_item_inner(it, container);
        if let Some(i) = self.items.get_mut(n) {
            i.span = span_of(it);
        }
    }

    fn impl_item_inner(&mut self, it: &syn::ImplItem, container: &mut [String]) {
        match it {
            syn::ImplItem::Fn(f) => {
                let mut sig = toks(&f.vis);
                sig.extend(toks(&f.defaultness));
                sig.extend(toks(&f.sig));
                self.push(
                    "fn",
                    container,
                    f.sig.ident.to_string(),
                    line_of(&f.sig),
                    sig,
                    toks(&f.block),
                    attrs_text(&f.attrs),
                );
            }
            syn::ImplItem::Const(c) => {
                let mut sig = toks(&c.vis);
                sig.extend(toks(&c.defaultness));
                sig.extend(toks(&c.const_token));
                sig.extend(toks(&c.ident));
                sig.extend(toks(&c.generics));
                sig.extend(toks(&c.colon_token));
                sig.extend(toks(&c.ty));
                let mut body = toks(&c.eq_token);
                body.extend(toks(&c.expr));
                body.extend(toks(&c.semi_token));
                self.push(
                    "const",
                    container,
                    c.ident.to_string(),
                    line_of(&c.const_token),
                    sig,
                    body,
                    attrs_text(&c.attrs),
                );
            }
            syn::ImplItem::Type(t) => {
                let mut sig = toks(&t.vis);
                sig.extend(toks(&t.defaultness));
                sig.extend(toks(&t.type_token));
                sig.extend(toks(&t.ident));
                sig.extend(toks(&t.generics));
                sig.extend(toks(&t.eq_token));
                sig.extend(toks(&t.ty));
                if let Some(w) = &t.generics.where_clause {
                    sig.extend(toks(w));
                }
                self.push(
                    "type",
                    container,
                    t.ident.to_string(),
                    line_of(&t.type_token),
                    sig,
                    toks(&t.semi_token),
                    attrs_text(&t.attrs),
                );
            }
            _ => {}
        }
    }

    fn trait_item(&mut self, it: &syn::TraitItem, container: &mut [String]) {
        let n = self.items.len();
        self.trait_item_inner(it, container);
        if let Some(i) = self.items.get_mut(n) {
            i.span = span_of(it);
        }
    }

    fn trait_item_inner(&mut self, it: &syn::TraitItem, container: &mut [String]) {
        match it {
            syn::TraitItem::Fn(f) => {
                let body = match &f.default {
                    Some(b) => toks(b),
                    None => toks(&f.semi_token),
                };
                self.push(
                    "fn",
                    container,
                    f.sig.ident.to_string(),
                    line_of(&f.sig),
                    toks(&f.sig),
                    body,
                    attrs_text(&f.attrs),
                );
            }
            syn::TraitItem::Const(c) => {
                let mut sig = toks(&c.const_token);
                sig.extend(toks(&c.ident));
                sig.extend(toks(&c.generics));
                sig.extend(toks(&c.colon_token));
                sig.extend(toks(&c.ty));
                let mut body = TokenStream::new();
                if let Some((eq, e)) = &c.default {
                    body.extend(toks(eq));
                    body.extend(toks(e));
                }
                body.extend(toks(&c.semi_token));
                self.push(
                    "const",
                    container,
                    c.ident.to_string(),
                    line_of(&c.const_token),
                    sig,
                    body,
                    attrs_text(&c.attrs),
                );
            }
            syn::TraitItem::Type(t) => {
                let mut sig = toks(&t.type_token);
                sig.extend(toks(&t.ident));
                sig.extend(toks(&t.generics));
                sig.extend(toks(&t.colon_token));
                sig.extend(toks(&t.bounds));
                if let Some((eq, ty)) = &t.default {
                    sig.extend(toks(eq));
                    sig.extend(toks(ty));
                }
                if let Some(w) = &t.generics.where_clause {
                    sig.extend(toks(w));
                }
                self.push(
                    "type",
                    container,
                    t.ident.to_string(),
                    line_of(&t.type_token),
                    sig,
                    toks(&t.semi_token),
                    attrs_text(&t.attrs),
                );
            }
            _ => {}
        }
    }
}

/// Items that `item-diff` lists on their own, so a container's body hash leaves them out.
fn indexed(i: &syn::Item) -> bool {
    use syn::Item as I;
    match i {
        I::Macro(m) => m.ident.is_some(),
        I::Fn(_)
        | I::Struct(_)
        | I::Enum(_)
        | I::Union(_)
        | I::Trait(_)
        | I::Impl(_)
        | I::Type(_)
        | I::Const(_)
        | I::Static(_)
        | I::Mod(_)
        | I::Use(_) => true,
        _ => false,
    }
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn process(path: &str) -> String {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            return format!(
                "{{\"path\":{},\"error\":{}}}",
                json_str(path),
                json_str(&e.to_string())
            )
        }
    };
    let mut file = match syn::parse_file(&src) {
        Ok(f) => f,
        Err(e) => {
            return format!(
                "{{\"path\":{},\"error\":{}}}",
                json_str(path),
                json_str(&format!(
                    "{}:{}: {e}",
                    e.span().start().line,
                    e.span().start().column
                ))
            )
        }
    };
    Layout.visit_file_mut(&mut file);
    let mut out = Out::default();
    let mut docs = String::new();
    let mut docs_line = 0;
    for a in &file.attrs {
        if a.path().is_ident("doc") && matches!(a.meta, syn::Meta::NameValue(_)) {
            if docs.is_empty() {
                docs_line = line_of(a);
            }
            docs.push_str(&norm(toks(a)));
        } else {
            out.top.push(Top {
                label: nospace(&norm(toks(a))),
                line: line_of(a),
                hash: hash(&norm(toks(a))),
            });
        }
    }
    if !docs.is_empty() {
        out.top.push(Top {
            label: "inner doc comments".into(),
            line: docs_line,
            hash: hash(&docs),
        });
    }
    out.items(&file.items, &mut Vec::new(), true);
    let mut s = format!("{{\"path\":{},\"items\":[", json_str(path));
    for (i, it) in out.items.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let cont: Vec<String> = it.container.iter().map(|c| json_str(c)).collect();
        s.push_str(&format!(
            "{{\"kind\":\"{}\",\"container\":[{}],\"name\":{},\"line\":{},\"sig\":{},\"body\":\"{}\",\"attrs\":\"{}\",\"span\":{}}}",
            it.kind,
            cont.join(","),
            json_str(&it.name),
            it.line,
            json_str(&it.sig),
            it.body,
            it.attrs,
            it.span.map_or("null".to_string(), |(a, b, c, d)| format!("[{a},{b},{c},{d}]"))
        ));
    }
    s.push_str("],\"toplevel\":[");
    for (i, t) in out.top.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"label\":{},\"line\":{},\"hash\":\"{}\"}}",
            json_str(&t.label),
            t.line,
            t.hash
        ));
    }
    s.push_str("]}");
    s
}

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let path = line.expect("stdin");
        if path.is_empty() {
            continue;
        }
        writeln!(out, "{}", process(&path)).expect("stdout");
    }
}
