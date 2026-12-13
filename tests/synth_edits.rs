//! Synthetic edits on real source files. Each case applies one edit to a seed file and
//! compares the outlines before and after: an edit that keeps the meaning must give no change,
//! and an edit that changes it must give exactly one change, of the right item and part.
//!
//! The seeds are small files of reth and stateless (`tests/data/synth/`) and this crate's own
//! sources. Edit sites are picked with a fixed pseudo-random sequence, so every run checks the
//! same cases. `SYNTH_SAMPLES` raises the number of sites per kind of edit for a longer sweep.

use std::collections::BTreeMap;

use nanoanalyzer::{
    outline::{self, Item, Kind, Outline},
    query::{self, Change},
};
use ra_ap_syntax::{
    AstNode, NodeOrToken, SourceFile, SyntaxKind, SyntaxKind::*, SyntaxNode, SyntaxToken, ast,
};

const SEEDS: &[(&str, &str)] = &[
    (
        "reth args/types.rs",
        include_str!("data/synth/reth_node_core_src_args_types.rs"),
    ),
    (
        "reth rpc-server-types/result.rs",
        include_str!("data/synth/reth_rpc_rpc-server-types_src_result.rs"),
    ),
    (
        "reth db-api/models/accounts.rs",
        include_str!("data/synth/reth_storage_db-api_src_models_accounts.rs"),
    ),
    (
        "reth transaction-pool/pool/state.rs",
        include_str!("data/synth/reth_transaction-pool_src_pool_state.rs"),
    ),
    (
        "stateless ef-tests/result.rs",
        include_str!("data/synth/stateless_ef-tests_src_result.rs"),
    ),
    (
        "stateless tries/lib.rs",
        include_str!("data/synth/stateless_tries_src_lib.rs"),
    ),
    (
        "stateless nibbles.rs",
        include_str!("data/synth/stateless_zeth-mpt_src_mpt_nibbles.rs"),
    ),
    (
        "stateless rkyv.rs",
        include_str!("data/synth/stateless_zeth-mpt_src_mpt_rkyv.rs"),
    ),
    ("src/query.rs", include_str!("../src/query.rs")),
    ("src/expand.rs", include_str!("../src/expand.rs")),
];

/// A fixed pseudo-random sequence (64-bit LCG).
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 33) % n as u64) as usize
    }

    /// Up to `k` distinct elements of `v`, in a fixed order.
    fn sample<T: Clone>(&mut self, v: &[T], k: usize) -> Vec<T> {
        let mut idx: Vec<usize> = (0..v.len()).collect();
        let mut out = Vec::new();
        while out.len() < k && !idx.is_empty() {
            let i = self.below(idx.len());
            out.push(v[idx.swap_remove(i)].clone());
        }
        out
    }
}

/// One edit: replace `len` bytes at `at` with `text`. Several splices make one edit.
type Splice = (usize, usize, String);

fn apply(src: &str, splices: &[Splice]) -> String {
    let mut splices = splices.to_vec();
    splices.sort_by_key(|s| std::cmp::Reverse(s.0));
    let mut out = src.to_string();
    for (at, len, text) in splices {
        out.replace_range(at..at + len, &text);
    }
    out
}

fn compact(c: &Change) -> String {
    match c {
        Change::Added(it) => format!("+{}", it.qualified_name()),
        Change::Removed(it) => format!("-{}", it.qualified_name()),
        Change::Changed {
            new,
            signature,
            body,
            attrs,
            ..
        } => format!("~{} s={signature} b={body} a={attrs}", new.qualified_name()),
        Change::Moved { new, .. } => format!(">{}", new.qualified_name()),
        Change::UseAdded(u) => format!("+use {}", u.path),
        Change::UseRemoved(u) => format!("-use {}", u.path),
        Change::UseChanged { new, .. } => format!("~use {}", new.path),
        Change::TopLevelAdded(t) => format!("+toplevel {}", t.label),
        Change::TopLevelRemoved(t) => format!("-toplevel {}", t.label),
        Change::TopLevelChanged { new, .. } => format!("~toplevel {}", new.label),
    }
}

fn start(n: &SyntaxNode) -> usize {
    usize::from(n.text_range().start())
}

fn end(n: &SyntaxNode) -> usize {
    usize::from(n.text_range().end())
}

fn tstart(t: &SyntaxToken) -> usize {
    usize::from(t.text_range().start())
}

/// The innermost written item whose span holds `at`.
fn owner(o: &Outline, at: usize) -> Option<&Item> {
    o.items
        .iter()
        .filter(|it| it.kind != Kind::Use && it.start as usize <= at && at < it.end as usize)
        .min_by_key(|it| it.end - it.start)
}

/// Offset of the first token after the doc comments and attributes.
fn head(n: &SyntaxNode) -> usize {
    n.children_with_tokens()
        .find(|el| !matches!(el.kind(), ATTR | COMMENT | DOC_COMMENT | WHITESPACE))
        .map_or(start(n), |el| usize::from(el.text_range().start()))
}

const INDEXED: &[SyntaxKind] = &[
    FN,
    STRUCT,
    ENUM,
    UNION,
    TRAIT,
    IMPL,
    TYPE_ALIAS,
    CONST,
    STATIC,
    MODULE,
    MACRO_RULES,
];

/// Whether `n` is inside a macro's token tree or a function body, where items are not listed.
fn hidden(n: &SyntaxNode) -> bool {
    n.ancestors()
        .skip(1)
        .any(|a| matches!(a.kind(), TOKEN_TREE | BLOCK_EXPR))
}

/// Whether `n` is inside a macro's token tree, where the syntax is unknown.
fn in_tt(n: &SyntaxNode) -> bool {
    n.ancestors().any(|a| a.kind() == TOKEN_TREE)
}

/// The names of the file's `macro_rules!`, whose calls the outline expands.
fn local_macros(file: &SyntaxNode) -> Vec<String> {
    file.descendants()
        .filter_map(ast::MacroRules::cast)
        .filter_map(|m| ast::HasName::name(&m).map(|n| n.text().to_string()))
        .collect()
}

/// A case: what the edit is, the splices, and the expected changes.
struct Case {
    what: String,
    splices: Vec<Splice>,
    want: Vec<String>,
}

fn changed(it: &Item, s: bool, b: bool, a: bool) -> Vec<String> {
    vec![format!("~{} s={s} b={b} a={a}", it.qualified_name())]
}

/// Builds the cases of one seed.
fn cases(src: &str, rng: &mut Rng, k: usize) -> Vec<Case> {
    let file = SourceFile::parse(src, nanoanalyzer::outline::EDITION).tree();
    let root = file.syntax().clone();
    let o = outline::parse(src.as_bytes()).unwrap();
    let macros = local_macros(&root);
    let tokens: Vec<SyntaxToken> = root
        .descendants_with_tokens()
        .filter_map(NodeOrToken::into_token)
        .collect();
    let nodes: Vec<SyntaxNode> = root.descendants().collect();
    let mut out = Vec::new();
    let mut keep = |what: &str, splices: Vec<Splice>| {
        out.push(Case {
            what: what.to_string(),
            splices,
            want: Vec::new(),
        })
    };

    // Kept meaning: whitespace.
    let ws: Vec<&SyntaxToken> = tokens.iter().filter(|t| t.kind() == WHITESPACE).collect();
    for t in rng.sample(&ws, k) {
        keep(
            "whitespace",
            vec![(tstart(t), t.text().len(), format!("{}\n  \t", t.text()))],
        );
    }
    // Kept meaning: a block comment, a line comment, an edited comment. They go at the end of
    // a run of whitespace: at its start they could extend a line comment before it.
    let end_of = |t: &SyntaxToken| tstart(t) + t.text().len();
    for t in rng.sample(&ws, k) {
        keep(
            "block comment",
            vec![(end_of(t), 0, "/* synth, (x,) */ ".to_string())],
        );
    }
    let nl: Vec<&SyntaxToken> = ws
        .iter()
        .copied()
        .filter(|t| t.text().contains('\n'))
        .collect();
    for t in rng.sample(&nl, k) {
        keep(
            "line comment",
            vec![(end_of(t), 0, "// synth: fn x() {}\n".to_string())],
        );
    }
    let comments: Vec<&SyntaxToken> = tokens
        .iter()
        .filter(|t| {
            t.kind() == COMMENT
                && t.text().starts_with("//")
                && !t.text().starts_with("///")
                && !t.text().starts_with("//!")
        })
        .collect();
    for t in rng.sample(&comments, k) {
        keep(
            "comment text",
            vec![(tstart(t) + t.text().len(), 0, " synth".to_string())],
        );
    }

    // Kept meaning: rustfmt's vertical layout, which adds a trailing comma, and its removal.
    let lists: Vec<&SyntaxNode> = nodes
        .iter()
        .filter(|n| {
            matches!(
                n.kind(),
                ARG_LIST
                    | PARAM_LIST
                    | GENERIC_PARAM_LIST
                    | GENERIC_ARG_LIST
                    | RECORD_FIELD_LIST
                    | TUPLE_FIELD_LIST
                    | VARIANT_LIST
                    | RECORD_EXPR_FIELD_LIST
                    | ARRAY_EXPR
                    | USE_TREE_LIST
                    | TUPLE_EXPR
                    | TUPLE_TYPE
                    | TUPLE_PAT
                    | TUPLE_STRUCT_PAT
            )
        })
        .collect();
    let mut reflows = Vec::new();
    let mut unreflows = Vec::new();
    for n in lists {
        let toks: Vec<SyntaxToken> = n
            .children_with_tokens()
            .filter_map(NodeOrToken::into_token)
            .filter(|t| !t.kind().is_trivia())
            .collect();
        let (Some(open), Some(close)) = (toks.first(), toks.last()) else {
            continue;
        };
        if !matches!(open.text(), "(" | "[" | "{" | "<")
            || !matches!(close.text(), ")" | "]" | "}" | ">")
        {
            continue;
        }
        if toks.iter().any(|t| t.kind() == SEMICOLON) {
            continue; // `[x; N]`
        }
        let commas = toks.iter().filter(|t| t.kind() == COMMA).count();
        let elems = n.children().count();
        if elems == 0 && n.kind() != PARAM_LIST {
            continue;
        }
        if n.kind() == PARAM_LIST && n.children().count() == 0 {
            continue;
        }
        let tuple = matches!(n.kind(), TUPLE_EXPR | TUPLE_TYPE | TUPLE_PAT);
        let last = close
            .prev_token()
            .into_iter()
            .flat_map(|t| std::iter::successors(Some(t), |t| t.prev_token()))
            .find(|t| !t.kind().is_trivia());
        let Some(last) = last else { continue };
        if last.kind() == COMMA {
            if !tuple || commas >= 2 {
                unreflows.push(vec![(tstart(&last), 1, String::new())]);
            }
        } else if !tuple || commas >= 1 {
            let after = tstart(&last) + last.text().len();
            reflows.push(vec![
                (tstart(open) + 1, 0, "\n    ".to_string()),
                (after, 0, ",\n".to_string()),
            ]);
        }
    }
    for s in rng.sample(&reflows, k) {
        keep("vertical layout", s);
    }
    for s in rng.sample(&unreflows, k) {
        keep("trailing comma removed", s);
    }

    // Kept meaning: rustfmt wraps a match arm or closure body in a block when it no longer
    // fits, and adds `;` after a `return`, `break` or `continue` that ends a block.
    let mut arms = Vec::new();
    for n in nodes.iter().filter(|n| n.kind() == MATCH_ARM && !in_tt(n)) {
        let Some(e) = n
            .children()
            .filter(|c| ast::Expr::can_cast(c.kind()))
            .last()
        else {
            continue;
        };
        if e.kind() == BLOCK_EXPR {
            continue;
        }
        let mut splices = vec![
            (start(&e), 0, "{\n".to_string()),
            (end(&e), 0, "\n}".to_string()),
        ];
        if let Some(comma) = n.children_with_tokens().find(|t| t.kind() == COMMA) {
            splices.push((usize::from(comma.text_range().start()), 1, String::new()));
        }
        arms.push(splices);
    }
    for s in rng.sample(&arms, k) {
        keep("match arm block", s);
    }
    // The comma after an arm whose body ends in a block is optional.
    let block_arm_commas: Vec<Vec<Splice>> = nodes
        .iter()
        .filter(|n| n.kind() == MATCH_ARM && !in_tt(n))
        .filter(|n| {
            n.children()
                .filter(|c| ast::Expr::can_cast(c.kind()))
                .last()
                .is_some_and(|e| {
                    matches!(
                        e.kind(),
                        BLOCK_EXPR | IF_EXPR | MATCH_EXPR | LOOP_EXPR | WHILE_EXPR | FOR_EXPR
                    )
                })
        })
        .map(
            |n| match n.children_with_tokens().find(|t| t.kind() == COMMA) {
                Some(c) => vec![(usize::from(c.text_range().start()), 1, String::new())],
                None => vec![(end(n), 0, ",".to_string())],
            },
        )
        .collect();
    for s in rng.sample(&block_arm_commas, k) {
        keep("block arm comma", s);
    }
    let closures: Vec<Vec<Splice>> = nodes
        .iter()
        .filter(|n| n.kind() == CLOSURE_EXPR && !in_tt(n))
        .filter(|n| !n.children().any(|c| c.kind() == RET_TYPE))
        .filter_map(|n| {
            n.children()
                .filter(|c| ast::Expr::can_cast(c.kind()))
                .last()
        })
        .filter(|e| e.kind() != BLOCK_EXPR)
        .map(|e| {
            vec![
                (start(&e), 0, "{ ".to_string()),
                (end(&e), 0, " }".to_string()),
            ]
        })
        .collect();
    for s in rng.sample(&closures, k) {
        keep("closure block", s);
    }
    let jumps: Vec<Vec<Splice>> = nodes
        .iter()
        .filter(|n| matches!(n.kind(), RETURN_EXPR | BREAK_EXPR | CONTINUE_EXPR) && !in_tt(n))
        .filter(|n| n.parent().is_some_and(|p| p.kind() == STMT_LIST))
        .map(|n| vec![(end(n), 0, ";".to_string())])
        .collect();
    for s in rng.sample(&jumps, k) {
        keep("final jump semicolon", s);
    }

    // Kept meaning: two adjacent items swap places. Macros are left alone: a `macro_rules!`
    // must come before its calls.
    let mut swaps = Vec::new();
    for n in &nodes {
        if !matches!(n.kind(), SOURCE_FILE | ITEM_LIST | ASSOC_ITEM_LIST) {
            continue;
        }
        let items: Vec<SyntaxNode> = n
            .children()
            .filter(|c| INDEXED.contains(&c.kind()) || c.kind() == USE)
            .filter(|c| c.kind() != MACRO_RULES)
            .collect();
        for w in items.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            let between = &src[end(a)..start(b)];
            if !between.trim().is_empty() {
                continue;
            }
            swaps.push(vec![(
                start(a),
                end(b) - start(a),
                format!(
                    "{}{between}{}",
                    &src[start(b)..end(b)],
                    &src[start(a)..end(a)]
                ),
            )]);
        }
    }
    for s in rng.sample(&swaps, k) {
        keep("item swap", s);
    }

    // Changed meaning. Each case names the one change it must give.
    let mut change = |what: &str, at: usize, splices: Vec<Splice>, want: Option<Vec<String>>| {
        let want = match want {
            Some(w) => w,
            None => return,
        };
        let _ = at;
        out.push(Case {
            what: what.to_string(),
            splices,
            want,
        });
    };
    let item_at = |at: usize| owner(&o, at).cloned();

    // A token of a function body.
    let body_idents: Vec<&SyntaxToken> = tokens
        .iter()
        .filter(|t| t.kind() == IDENT)
        .filter(|t| {
            t.parent_ancestors()
                .find(|a| a.kind() == BLOCK_EXPR)
                .and_then(|b| b.parent())
                .is_some_and(|p| p.kind() == FN && !hidden(&p))
        })
        .collect();
    for t in rng.sample(&body_idents, k) {
        let at = tstart(t);
        let want = item_at(at).map(|it| changed(&it, false, true, false));
        change(
            "body token",
            at,
            vec![(at + t.text().len(), 0, "_synth".into())],
            want,
        );
    }

    let item_nodes: Vec<&SyntaxNode> = nodes
        .iter()
        .filter(|n| INDEXED.contains(&n.kind()) && !hidden(n))
        .collect();

    // A parameter name.
    let params: Vec<&SyntaxNode> = nodes
        .iter()
        .filter(|n| {
            n.kind() == PARAM
                && n.parent()
                    .and_then(|p| p.parent())
                    .is_some_and(|f| f.kind() == FN && !hidden(&f))
        })
        .collect();
    for p in rng.sample(&params, k) {
        let Some(name) = p.descendants().find(|d| d.kind() == NAME) else {
            continue;
        };
        let at = end(&name);
        let want = item_at(at).map(|it| changed(&it, true, false, false));
        change("parameter name", at, vec![(at, 0, "_synth".into())], want);
    }

    // An attribute, a doc comment, a visibility.
    for n in rng.sample(&item_nodes, k) {
        let at = head(n);
        let want = item_at(at).map(|it| changed(&it, false, false, true));
        change(
            "attribute",
            at,
            vec![(at, 0, "#[allow(unused)]\n".into())],
            want,
        );
    }
    let docs: Vec<&SyntaxToken> = tokens
        .iter()
        .filter(|t| t.kind() == OUTER_DOC_COMMENT && t.text().starts_with("/// "))
        .filter(|t| {
            // The doc comment of a listed item, before its first token.
            t.parent_ancestors()
                .find(|a| INDEXED.contains(&a.kind()))
                .is_some_and(|a| !hidden(&a) && tstart(t) < head(&a))
        })
        .collect();
    for t in rng.sample(&docs, k) {
        let at = tstart(t);
        let want = item_at(at).map(|it| changed(&it, false, false, true));
        change("doc comment", at, vec![(at + 4, 0, "synth ".into())], want);
    }
    let vis_items: Vec<&SyntaxNode> = item_nodes
        .iter()
        .copied()
        .filter(|n| {
            matches!(
                n.kind(),
                FN | STRUCT | ENUM | CONST | STATIC | TYPE_ALIAS | TRAIT
            )
        })
        .filter(|n| {
            // Not in a trait or a trait impl, where items have no visibility.
            n.ancestors().skip(1).all(|a| {
                a.kind() != TRAIT
                    && !(a.kind() == IMPL
                        && ast::Impl::cast(a.clone())
                            .and_then(|i| i.trait_())
                            .is_some())
            })
        })
        .collect();
    for n in rng.sample(&vis_items, k) {
        let at = head(n);
        let want = item_at(at).map(|it| changed(&it, true, false, false));
        let splice = match n.children().find(|c| c.kind() == VISIBILITY) {
            Some(v) => {
                let len = src[end(&v)..].len() - src[end(&v)..].trim_start().len();
                (start(&v), end(&v) - start(&v) + len, String::new())
            }
            None => (at, 0, "pub ".to_string()),
        };
        change("visibility", at, vec![splice], want);
    }

    // A generic bound and a where clause.
    let type_params: Vec<&SyntaxNode> = nodes
        .iter()
        .filter(|n| n.kind() == TYPE_PARAM)
        .filter(|n| {
            n.parent()
                .and_then(|l| l.parent())
                .is_some_and(|i| INDEXED.contains(&i.kind()) && !hidden(&i))
        })
        .collect();
    for p in rng.sample(&type_params, k) {
        let at = end(p);
        let has_bound = p.children().any(|c| c.kind() == TYPE_BOUND_LIST);
        let has_default = p.children_with_tokens().any(|c| c.kind() == EQ);
        if has_default {
            continue;
        }
        let text = if has_bound { " + Send" } else { ": Send" };
        let want = item_at(start(p)).map(|it| changed(&it, true, false, false));
        change("generic bound", at, vec![(at, 0, text.into())], want);
    }
    let wheres: Vec<&SyntaxNode> = nodes
        .iter()
        .filter(|n| n.kind() == WHERE_CLAUSE)
        .filter(|n| {
            n.parent()
                .is_some_and(|i| INDEXED.contains(&i.kind()) && !hidden(&i))
        })
        .collect();
    for w in rng.sample(&wheres, k) {
        let Some(kw) = w.first_token() else { continue };
        let at = tstart(&kw) + kw.text().len();
        let want = item_at(at).map(|it| changed(&it, true, false, false));
        change("where clause", at, vec![(at, 0, " u8: Copy,".into())], want);
    }

    // A const value, a field type, a new variant.
    let consts: Vec<&SyntaxNode> = item_nodes
        .iter()
        .copied()
        .filter(|n| matches!(n.kind(), CONST | STATIC))
        .collect();
    for c in rng.sample(&consts, k) {
        let Some(semi) = c.last_token().filter(|t| t.kind() == SEMICOLON) else {
            continue;
        };
        if !c.children_with_tokens().any(|e| e.kind() == EQ) {
            continue;
        }
        let at = tstart(&semi);
        let want = item_at(at).map(|it| changed(&it, false, true, false));
        change("const value", at, vec![(at, 0, " + 0".into())], want);
    }
    let fields: Vec<&SyntaxNode> = nodes
        .iter()
        .filter(|n| matches!(n.kind(), RECORD_FIELD | TUPLE_FIELD) && !hidden(n))
        .collect();
    for f in rng.sample(&fields, k) {
        let Some(ty) = f.children().find(|c| ast::Type::can_cast(c.kind())) else {
            continue;
        };
        let at = start(&ty);
        let owner_item = item_at(at);
        // A tuple struct's fields are part of its signature; record fields are its body.
        let want = owner_item.map(|it| {
            let in_sig = f.kind() == TUPLE_FIELD && it.kind == Kind::Struct;
            changed(&it, in_sig, !in_sig, false)
        });
        change(
            "field type",
            at,
            vec![(at, end(&ty) - at, "SynthType".into())],
            want,
        );
    }
    let variant_lists: Vec<&SyntaxNode> = nodes
        .iter()
        .filter(|n| n.kind() == VARIANT_LIST && !hidden(n))
        .collect();
    for v in rng.sample(&variant_lists, k) {
        let at = start(v) + 1;
        let want = item_at(at).map(|it| changed(&it, false, true, false));
        change("variant added", at, vec![(at, 0, " Synth,".into())], want);
    }

    // Two fields or two variants swap places: the order is the layout and the discriminants.
    let mut member_swaps = Vec::new();
    for list in nodes.iter().filter(|n| {
        matches!(
            n.kind(),
            RECORD_FIELD_LIST | TUPLE_FIELD_LIST | VARIANT_LIST
        ) && !hidden(n)
    }) {
        let members: Vec<SyntaxNode> = list.children().collect();
        for w in members.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            if src[start(a)..end(a)] == src[start(b)..end(b)] {
                continue;
            }
            // Their attributes and doc comments move with them. The attribute hash covers them
            // in order, so it changes when both have some and they differ.
            let attr_text = |m: &SyntaxNode| -> String {
                m.children_with_tokens()
                    .filter(|el| matches!(el.kind(), ATTR | DOC_COMMENT))
                    .map(|el| el.to_string())
                    .collect()
            };
            let (ta, tb) = (attr_text(a), attr_text(b));
            let attrs = !ta.is_empty() && !tb.is_empty() && ta != tb;
            member_swaps.push((
                start(a),
                attrs,
                vec![
                    (
                        start(a),
                        end(a) - start(a),
                        src[start(b)..end(b)].to_string(),
                    ),
                    (
                        start(b),
                        end(b) - start(b),
                        src[start(a)..end(a)].to_string(),
                    ),
                ],
            ));
        }
    }
    for (at, attrs, splices) in rng.sample(&member_swaps, k) {
        let want = item_at(at).map(|it| {
            // A tuple struct's fields are part of its signature; record fields are its body.
            let in_sig = it.kind == Kind::Struct
                && nodes
                    .iter()
                    .any(|n| n.kind() == TUPLE_FIELD_LIST && start(n) < at && at < end(n));
            changed(&it, in_sig, !in_sig, attrs)
        });
        change("member swap", at, splices, want);
    }

    // A type in a function's parameters or return type.
    let sig_types: Vec<&SyntaxNode> = nodes
        .iter()
        .filter(|n| n.kind() == PATH_TYPE && !hidden(n))
        .filter(|n| {
            n.ancestors()
                .skip(1)
                .take_while(|a| a.kind() != FN)
                .any(|a| matches!(a.kind(), PARAM | RET_TYPE))
                && n.ancestors().skip(1).all(|a| a.kind() != BLOCK_EXPR)
        })
        .collect();
    for t in rng.sample(&sig_types, k) {
        let at = start(t);
        let want = item_at(at).map(|it| changed(&it, true, false, false));
        change(
            "signature type",
            at,
            vec![(end(t), 0, "Synth".into())],
            want,
        );
    }

    // A macro argument: a file-level call is file-level code, a call in a module is part of
    // the module body. Calls of local macros also change the items they generate, so they are
    // left out.
    let calls: Vec<&SyntaxNode> = nodes
        .iter()
        .filter(|n| n.kind() == MACRO_CALL)
        .filter(|n| {
            n.parent()
                .is_some_and(|p| matches!(p.kind(), SOURCE_FILE | ITEM_LIST))
        })
        .filter(|n| {
            ast::MacroCall::cast((*n).clone())
                .and_then(|m| m.path())
                .is_some_and(|p| !macros.contains(&p.syntax().text().to_string()))
        })
        .collect();
    for c in rng.sample(&calls, k) {
        let Some(tt) = c.children().find(|x| x.kind() == TOKEN_TREE) else {
            continue;
        };
        let at = start(&tt) + 1;
        let label = ast::MacroCall::cast(c.clone())
            .and_then(|m| m.path())
            .map(|p| p.syntax().text().to_string())
            .unwrap_or_default();
        let want = if c.parent().is_some_and(|p| p.kind() == SOURCE_FILE) {
            Some(vec![format!("~toplevel {label}!")])
        } else {
            item_at(at).map(|it| changed(&it, false, true, false))
        };
        change("macro argument", at, vec![(at, 0, "synth ".into())], want);
    }

    // A rename is a removal and an addition. Containers are left out: their items would move.
    let named: Vec<&SyntaxNode> = item_nodes
        .iter()
        .copied()
        .filter(|n| matches!(n.kind(), FN | STRUCT | ENUM | CONST | STATIC | TYPE_ALIAS))
        .collect();
    for n in rng.sample(&named, k) {
        let Some(name) = n.children().find(|c| c.kind() == NAME) else {
            continue;
        };
        let at = end(&name);
        let want = item_at(at).and_then(|it| {
            // Another item with the new name would pair with it.
            let renamed = format!("{}_synth", it.name);
            (!o.items.iter().any(|x| x.name == renamed)).then(|| {
                let q = it.qualified_name();
                vec![format!("-{q}"), format!("+{q}_synth")]
            })
        });
        change("rename", at, vec![(at, 0, "_synth".into())], want);
    }

    // Attributes of a listed item, and of its fields and variants, whose owner is that item.
    let item_attrs: Vec<&SyntaxNode> = nodes
        .iter()
        .filter(|n| n.kind() == ATTR && !n.text().to_string().starts_with("#!"))
        .filter(|n| {
            n.parent().is_some_and(|p| {
                let item = if matches!(p.kind(), RECORD_FIELD | TUPLE_FIELD | VARIANT) {
                    p.ancestors().find(|a| INDEXED.contains(&a.kind()))
                } else {
                    Some(p)
                };
                item.is_some_and(|i| INDEXED.contains(&i.kind()) && !hidden(&i))
            })
        })
        .collect();

    // Two adjacent attributes swap places. The attribute hash is ordered, and the order of
    // attribute macros and of `#[cfg]` with `#[derive]` can matter, so this is an attrs change.
    let mut attr_swaps = Vec::new();
    for n in &item_nodes {
        let attrs: Vec<SyntaxNode> = n.children().filter(|c| c.kind() == ATTR).collect();
        for w in attrs.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            let between = &src[end(a)..start(b)];
            if !between.trim().is_empty() || a.text() == b.text() {
                continue;
            }
            attr_swaps.push((
                head(n),
                vec![(
                    start(a),
                    end(b) - start(a),
                    format!("{}{between}{}", b.text(), a.text()),
                )],
            ));
        }
    }
    for (at, s) in rng.sample(&attr_swaps, k) {
        let want = item_at(at).map(|it| changed(&it, false, false, true));
        change("attribute order", at, s, want);
    }

    // An attribute moved under `#[cfg_attr]`.
    for a in rng.sample(&item_attrs, k) {
        if a.text().to_string().starts_with("#[cfg_attr") {
            continue;
        }
        let at = start(a);
        // A tuple struct's fields are part of its signature, with their attributes.
        let tuple_field = a.parent().is_some_and(|p| p.kind() == TUPLE_FIELD);
        let want =
            item_at(at).map(|it| changed(&it, tuple_field && it.kind == Kind::Struct, false, true));
        change(
            "cfg_attr",
            at,
            vec![
                (at + 2, 0, "cfg_attr(synth, ".into()),
                (end(a) - 1, 0, ")".into()),
            ],
            want,
        );
    }

    // A doc comment written as a `#[doc]` attribute. rustdoc reads both the same, but the
    // attribute hash covers tokens, so this is an attrs change (a visible over-report).
    for t in rng.sample(&docs, k) {
        let text = t.text().strip_prefix("///").unwrap_or_default();
        if text.contains(['"', '\\']) {
            continue;
        }
        let at = tstart(t);
        let want = item_at(at).map(|it| changed(&it, false, false, true));
        change(
            "doc attribute form",
            at,
            vec![(at, t.text().len(), format!("#[doc = \"{text}\"]"))],
            want,
        );
    }

    // A restricted visibility: `pub` to `pub(crate)`, `pub(crate)` to `pub(super)`.
    let restrict = |v: &SyntaxNode| -> String {
        match v.text().to_string().as_str() {
            "pub" | "pub(super)" | "pub(self)" => "pub(crate)".into(),
            _ => "pub(super)".into(),
        }
    };
    for n in rng.sample(&vis_items, k) {
        let Some(v) = n.children().find(|c| c.kind() == VISIBILITY) else {
            continue;
        };
        let at = start(&v);
        let want = item_at(at).map(|it| changed(&it, true, false, false));
        change(
            "visibility restriction",
            at,
            vec![(at, end(&v) - at, restrict(&v))],
            want,
        );
    }
    for f in rng.sample(&fields, k) {
        let Some(v) = f.children().find(|c| c.kind() == VISIBILITY) else {
            continue;
        };
        let at = start(&v);
        let want = item_at(at).map(|it| {
            let in_sig = f.kind() == TUPLE_FIELD && it.kind == Kind::Struct;
            changed(&it, in_sig, !in_sig, false)
        });
        change(
            "field visibility",
            at,
            vec![(at, end(&v) - at, restrict(&v))],
            want,
        );
    }

    // A lifetime parameter of a function renamed everywhere in the function. The meaning is
    // the same, but the signature text and the body tokens change.
    let fns: Vec<&SyntaxNode> = item_nodes
        .iter()
        .copied()
        .filter(|n| n.kind() == FN)
        .collect();
    let lifetime_fns: Vec<&SyntaxNode> = fns
        .iter()
        .copied()
        .filter(|n| {
            n.children()
                .filter(|c| c.kind() == GENERIC_PARAM_LIST)
                .any(|l| l.children().any(|p| p.kind() == LIFETIME_PARAM))
        })
        .collect();
    for n in rng.sample(&lifetime_fns, k) {
        let Some(name) = n
            .children()
            .filter(|c| c.kind() == GENERIC_PARAM_LIST)
            .flat_map(|l| l.children())
            .find(|p| p.kind() == LIFETIME_PARAM)
            .and_then(|p| {
                p.descendants_with_tokens()
                    .filter_map(NodeOrToken::into_token)
                    .find(|t| t.kind() == LIFETIME_IDENT)
            })
            .map(|t| t.text().to_string())
        else {
            continue;
        };
        let toks: Vec<SyntaxToken> = n
            .descendants_with_tokens()
            .filter_map(NodeOrToken::into_token)
            .filter(|t| t.kind() == LIFETIME_IDENT && t.text() == name)
            .collect();
        let body = n
            .children()
            .find(|c| c.kind() == BLOCK_EXPR)
            .map_or(end(n), |b| start(&b));
        let s = toks.iter().any(|t| tstart(t) < body);
        let b = toks.iter().any(|t| tstart(t) >= body);
        let at = head(n);
        let want = item_at(at).map(|it| changed(&it, s, b, false));
        let splices = toks
            .iter()
            .map(|t| (tstart(t), t.text().len(), "'synth".to_string()))
            .collect();
        change("lifetime rename", at, splices, want);
    }

    // An inherent impl split in two with the same header. Its items keep their container, and
    // the old impl pairs with the first new one, so the second one is added.
    let splits: Vec<(usize, Vec<Splice>)> = item_nodes
        .iter()
        .filter(|n| n.kind() == IMPL)
        .filter(|n| ast::Impl::cast((**n).clone()).is_some_and(|i| i.trait_().is_none()))
        .filter_map(|n| {
            let list = n.children().find(|c| c.kind() == ASSOC_ITEM_LIST)?;
            let members: Vec<SyntaxNode> = list.children().collect();
            if members.len() < 2
                || !members
                    .iter()
                    .all(|m| matches!(m.kind(), FN | CONST | TYPE_ALIAS))
            {
                return None;
            }
            let header = &src[start(n)..start(&list)];
            let cut = end(&members[members.len() / 2 - 1]);
            Some((head(n), vec![(cut, 0, format!("\n}}\n{header}{{"))]))
        })
        .collect();
    for (at, s) in rng.sample(&splits, k) {
        let want = item_at(at).map(|it| vec![format!("+{}", it.qualified_name())]);
        change("impl split", at, s, want);
    }

    // `use a::{b, c};` written as `use a::b; use a::c;`, and two such imports merged. The use
    // edges stay the same.
    let uses: Vec<&SyntaxNode> = nodes
        .iter()
        .filter(|n| n.kind() == USE && !hidden(n))
        .collect();
    let simple = |t: &SyntaxNode| {
        t.kind() == USE_TREE
            && !t.children().any(|c| c.kind() == USE_TREE_LIST)
            && !t.text().to_string().starts_with("self")
    };
    let use_splits: Vec<(usize, Vec<Splice>)> = uses
        .iter()
        .filter_map(|u| {
            let tree = u.children().find(|c| c.kind() == USE_TREE)?;
            let list = tree.children().find(|c| c.kind() == USE_TREE_LIST)?;
            let leaves: Vec<SyntaxNode> = list.children().collect();
            if leaves.len() < 2 || !leaves.iter().all(simple) {
                return None;
            }
            let head = &src[start(u)..start(&tree)];
            let prefix = &src[start(&tree)..start(&list)];
            let text: Vec<String> = leaves
                .iter()
                .map(|l| format!("{head}{prefix}{};", l.text()))
                .collect();
            Some((
                start(u),
                vec![(start(u), end(u) - start(u), text.join("\n"))],
            ))
        })
        .collect();
    for (at, s) in rng.sample(&use_splits, k) {
        change("use split", at, s, Some(Vec::new()));
    }
    let mut use_merges = Vec::new();
    for w in uses.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a.parent() != b.parent() || !src[end(a)..start(b)].trim().is_empty() {
            continue;
        }
        let (Some(ta), Some(tb)) = (
            a.children().find(|c| c.kind() == USE_TREE),
            b.children().find(|c| c.kind() == USE_TREE),
        ) else {
            continue;
        };
        if !simple(&ta) || !simple(&tb) || src[start(a)..start(&ta)] != src[start(b)..start(&tb)] {
            continue;
        }
        // With a common prefix, `use a::{b, c};`, else `use {a::b, c::d};`.
        let (pa, pb) = (ta.text().to_string(), tb.text().to_string());
        let tree = match (pa.rsplit_once("::"), pb.rsplit_once("::")) {
            (Some((qa, la)), Some((qb, lb))) if qa == qb && la != lb => {
                format!("{qa}::{{{la}, {lb}}}")
            }
            _ if pa.starts_with("::") || pb.starts_with("::") => continue,
            _ => format!("{{{pa}, {pb}}}"),
        };
        use_merges.push((
            start(a),
            vec![(
                start(a),
                end(b) - start(a),
                format!("{}{tree};", &src[start(a)..start(&ta)]),
            )],
        ));
    }
    for (at, s) in rng.sample(&use_merges, k) {
        change("use merge", at, s, Some(Vec::new()));
    }

    // An inner attribute at the start of a module, impl or trait item list (attrs), or of a
    // function body (body).
    let inner_sites: Vec<(usize, bool)> = item_nodes
        .iter()
        .filter_map(|n| {
            let list = n.children().find(|c| {
                matches!(c.kind(), ITEM_LIST | ASSOC_ITEM_LIST)
                    || (n.kind() == FN && c.kind() == BLOCK_EXPR)
            })?;
            let open = if list.kind() == BLOCK_EXPR {
                list.children()
                    .find(|c| c.kind() == STMT_LIST)?
                    .first_token()?
            } else {
                list.first_token()?
            };
            (open.kind() == L_CURLY).then(|| (tstart(&open) + 1, n.kind() == FN))
        })
        .collect();
    for (at, body) in rng.sample(&inner_sites, k) {
        let want = item_at(at).map(|it| changed(&it, false, body, !body));
        change(
            "inner attribute",
            at,
            vec![(at, 0, " #![allow(unused)] ".into())],
            want,
        );
    }

    // A function made `unsafe`.
    for n in rng.sample(&fns, k) {
        let qualified = n.children_with_tokens().any(|t| {
            matches!(
                t.kind(),
                UNSAFE_KW | CONST_KW | ASYNC_KW | ABI | SAFE_KW | GEN_KW
            )
        });
        let Some(kw) = n
            .children_with_tokens()
            .filter_map(NodeOrToken::into_token)
            .find(|t| t.kind() == FN_KW)
        else {
            continue;
        };
        if qualified {
            continue;
        }
        let at = tstart(&kw);
        let want = item_at(at).map(|it| changed(&it, true, false, false));
        change("fn qualifier", at, vec![(at, 0, "unsafe ".into())], want);
    }

    // A literal of a function body.
    let in_fn_body = |t: &SyntaxToken| {
        t.parent_ancestors()
            .find(|a| a.kind() == BLOCK_EXPR && a.parent().is_some_and(|p| p.kind() == FN))
            .and_then(|b| b.parent())
            .is_some_and(|f| !hidden(&f))
    };
    let literals: Vec<&SyntaxToken> = tokens
        .iter()
        .filter(|t| matches!(t.kind(), INT_NUMBER | STRING) && in_fn_body(t))
        .collect();
    for t in rng.sample(&literals, k) {
        let at = tstart(t);
        let splice = match t.kind() {
            INT_NUMBER => (at, 0, "1".to_string()),
            _ => match t.text().find('"') {
                Some(q) => (at + q + 1, 0, "synth".to_string()),
                None => continue,
            },
        };
        let want = item_at(at).map(|it| changed(&it, false, true, false));
        change("body literal", at, vec![splice], want);
    }

    // Two adjacent match arms or statements of a function body swap places.
    let mut body_swaps = Vec::new();
    for list in nodes.iter().filter(|n| {
        matches!(n.kind(), MATCH_ARM_LIST | STMT_LIST)
            && !in_tt(n)
            && n.ancestors()
                .find(|a| a.kind() == FN)
                .is_some_and(|f| !hidden(&f))
    }) {
        let members: Vec<SyntaxNode> = list
            .children()
            .filter(|c| matches!(c.kind(), MATCH_ARM | LET_STMT | EXPR_STMT))
            .collect();
        for w in members.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            if a.text() == b.text() || !src[end(a)..start(b)].trim().is_empty() {
                continue;
            }
            body_swaps.push((
                start(a),
                vec![
                    (start(a), end(a) - start(a), b.text().to_string()),
                    (start(b), end(b) - start(b), a.text().to_string()),
                ],
            ));
        }
    }
    for (at, s) in rng.sample(&body_swaps, k) {
        let want = item_at(at).map(|it| changed(&it, false, true, false));
        change("body swap", at, s, want);
    }

    // A parenthesized expression, type or pattern made a one-element tuple: `(x)` to `(x,)`.
    let parens: Vec<&SyntaxNode> = nodes
        .iter()
        .filter(|n| matches!(n.kind(), PAREN_EXPR | PAREN_TYPE | PAREN_PAT) && !in_tt(n))
        .filter(|n| {
            n.ancestors()
                .find(|a| a.kind() == FN)
                .is_some_and(|f| !hidden(&f))
        })
        .collect();
    for p in rng.sample(&parens, k) {
        let Some(close) = p.last_token().filter(|t| t.kind() == R_PAREN) else {
            continue;
        };
        let at = tstart(&close);
        let f = p.ancestors().find(|a| a.kind() == FN).expect("filtered");
        let in_body = f
            .children()
            .find(|c| c.kind() == BLOCK_EXPR)
            .is_some_and(|b| start(&b) <= at);
        let want = item_at(at).map(|it| changed(&it, !in_body, in_body, false));
        change("one-element tuple", at, vec![(at, 0, ",".into())], want);
    }

    // A `;` added after the tail expression of a block, or removed from a final statement that
    // is not a `return`, `break` or `continue`: the block's value changes.
    let mut semis = Vec::new();
    for list in nodes.iter().filter(|n| {
        n.kind() == STMT_LIST
            && !in_tt(n)
            && n.ancestors()
                .find(|a| a.kind() == FN)
                .is_some_and(|f| !hidden(&f))
    }) {
        let Some(last) = list
            .children_with_tokens()
            .filter(|el| !el.kind().is_trivia() && !matches!(el.kind(), L_CURLY | R_CURLY))
            .last()
            .and_then(NodeOrToken::into_node)
        else {
            continue;
        };
        if ast::Expr::can_cast(last.kind()) {
            if !matches!(last.kind(), RETURN_EXPR | BREAK_EXPR | CONTINUE_EXPR) {
                semis.push((end(&last), vec![(end(&last), 0, ";".to_string())]));
            }
        } else if last.kind() == EXPR_STMT
            && let Some(e) = last.children().next()
            && !matches!(e.kind(), RETURN_EXPR | BREAK_EXPR | CONTINUE_EXPR)
            && let Some(semi) = last.last_token().filter(|t| t.kind() == SEMICOLON)
        {
            semis.push((tstart(&semi), vec![(tstart(&semi), 1, String::new())]));
        }
    }
    for (at, s) in rng.sample(&semis, k) {
        let want = item_at(at).map(|it| changed(&it, false, true, false));
        change("tail semicolon", at, s, want);
    }
    out
}

#[test]
fn synthetic_edits_give_the_right_changes() {
    let k: usize = std::env::var("SYNTH_SAMPLES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);
    let mut rng = Rng(0x5eed);
    let mut failures = Vec::new();
    let mut counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (name, src) in SEEDS {
        let base = outline::parse(src.as_bytes()).unwrap();
        let base_errors = SourceFile::parse(src, nanoanalyzer::outline::EDITION)
            .errors()
            .len();
        for case in cases(src, &mut rng, k) {
            let edited = apply(src, &case.splices);
            let entry = counts.entry(case.what.clone()).or_default();
            // An edit that breaks the syntax tests nothing.
            if SourceFile::parse(&edited, nanoanalyzer::outline::EDITION)
                .errors()
                .len()
                > base_errors
            {
                entry.1 += 1;
                continue;
            }
            entry.0 += 1;
            let new = outline::parse(edited.as_bytes()).unwrap();
            let mut got: Vec<String> = query::diff_outlines(&base, &new)
                .iter()
                .map(compact)
                .collect();
            got.sort();
            let mut want = case.want.clone();
            want.sort();
            if got != want {
                let (at, ..) = case.splices[0];
                let line = src[..at].matches('\n').count() + 1;
                failures.push(format!(
                    "{name}:{line}: {}: want {want:?}, got {got:?}\n    splices {:?}",
                    case.what, case.splices
                ));
            }
        }
    }
    for (what, (run, skipped)) in &counts {
        eprintln!("{what}: {run} cases, {skipped} skipped for syntax errors");
    }
    let kinds = [
        "whitespace",
        "block comment",
        "line comment",
        "comment text",
        "vertical layout",
        "trailing comma removed",
        "item swap",
        "match arm block",
        "block arm comma",
        "closure block",
        "final jump semicolon",
        "body token",
        "parameter name",
        "attribute",
        "doc comment",
        "visibility",
        "generic bound",
        "where clause",
        "const value",
        "field type",
        "variant added",
        "macro argument",
        "rename",
        "member swap",
        "signature type",
        "attribute order",
        "cfg_attr",
        "doc attribute form",
        "visibility restriction",
        "field visibility",
        "lifetime rename",
        "impl split",
        "use split",
        "use merge",
        "inner attribute",
        "fn qualifier",
        "body literal",
        "body swap",
        "one-element tuple",
        "tail semicolon",
    ];
    for kind in kinds {
        assert!(
            counts.get(kind).is_some_and(|c| c.0 > 0),
            "no case of {kind}: {counts:?}"
        );
    }
    assert!(
        failures.is_empty(),
        "{}\n{}",
        failures.len(),
        failures.join("\n")
    );
}
