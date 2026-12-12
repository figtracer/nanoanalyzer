//! A bound on how deeply code nests, read from its tokens before it is parsed.
//!
//! The parser recurses with the nesting of the code, freeing a syntax tree recurses with its
//! depth, and building a tree takes time that grows with the square of its depth. So
//! [`outline::parse`](crate::outline::parse) refuses code whose bound is over
//! [`MAX_NESTING`], and parses the rest on a stack of a fixed size.
//!
//! The bound must not be less than the depth of the tree, up to a constant factor, for any
//! input. Depth comes from delimited groups, and from chains that are not delimited: paths,
//! binary operators, method calls, prefix operators, `else if`, closures and generic
//! arguments. So the scan keeps a stack of groups, and in each group counts the tokens of
//! the current *run*: the tokens since the last point where every construct that started in
//! the group has ended. Those points are a `;`, a `,` (except between the bars of closure
//! parameters), a `=>`, a `#` that starts an attribute, and a `}` that ends a statement or
//! item, which is a `}` followed by a token that cannot continue an expression. The bound of
//! a group is the largest, over its runs, of the run's length plus the largest bound of a
//! group inside it. A group's tokens are not counted in the run of the group around it, but
//! the group counts as one token there, so `a[0][0]` grows as `a.b.c` does.
//!
//! Three things are not delimited by brackets but still nest, or must not reset a run:
//! - `<` opens a group of its own unless it compares (after a literal, `)`, `]` or `?`, or
//!   before `=`), and `>` closes it; a `;`, `=>` or end of statement closes every such group
//!   that is still open, since those were comparisons.
//! - A `,` between the bars of closure parameters does not reset the run, since the closure
//!   goes on after the bars.
//! - The `|` between the alternatives of a match arm's pattern resets the run, since an
//!   or-pattern is flat. This holds only in the braces that follow `match <expr>`, before the
//!   arm's `if` or `=>`.
//!
//! Inside the token tree of a macro call, only groups nest, one level each: the parser does
//! not look at the tokens, so a long call adds nothing. Comments and doc comments add nothing.

use ra_ap_parser::{Edition, LexedStr, SyntaxKind, SyntaxKind::*};

/// The largest nesting bound that [`outline::parse`](crate::outline::parse) accepts. The
/// largest bound of the 123798 files of the cargo registry, reth and stateless was 770 when
/// this was set (see `docs/design.md`), so this keeps a margin of 5 over real code.
pub const MAX_NESTING: u32 = 4096;

/// The nesting bound of `text`, and the byte offset of the deepest token found.
pub fn nesting(text: &str) -> (u32, usize) {
    let lexed = LexedStr::new(Edition::Edition2024, text);
    let mut s = Scan {
        stack: vec![Group::new(Kind::Root, 0)],
        prev: [EOF; 3],
        prev_ident: [false; 3],
        prev_ends_expr: false,
        prev_binary_pipe: false,
        after_brace: false,
        attr: false,
    };
    let mut joint = false;
    for i in 0..lexed.len() {
        let raw = lexed.kind(i);
        if raw.is_trivia() || matches!(raw, OUTER_DOC_COMMENT | INNER_DOC_COMMENT) {
            joint = false;
            continue;
        }
        // The kind the parser sees: a contextual keyword such as `union` or `yeet` is one.
        let kind = match raw {
            IDENT => SyntaxKind::from_contextual_keyword(lexed.text(i), Edition::Edition2024)
                .unwrap_or(IDENT),
            k => k,
        };
        let next = (i + 1 < lexed.len()).then(|| lexed.kind(i + 1));
        s.token(kind, raw == IDENT, lexed.text_start(i), joint, next);
        joint = true;
    }
    while s.stack.len() > 1 {
        s.close();
    }
    let root = &s.stack[0];
    root.value()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Root,
    /// `(`, `[` or `{`.
    Bracket,
    /// The brackets of an attribute: their tokens nest, but the attribute is not part of a
    /// run.
    Attr,
    /// A macro call's token tree: only groups nest.
    Tokens,
    /// `<`, which may open generic arguments.
    Angle,
    /// The braces after `match <expr>`.
    Arms,
}

struct Group {
    kind: Kind,
    /// Tokens in the current run, and the offset of its last one.
    run: u32,
    run_at: usize,
    /// The largest bound of a group in the current run, and the offset of its deepest token.
    inner: u32,
    inner_at: usize,
    /// The largest bound of the runs that ended.
    best: (u32, usize),
    /// Between the bars of closure parameters.
    params: bool,
    /// In a match arm's pattern, before its `if` or `=>`.
    pattern: bool,
    /// The last keyword of the current run.
    keyword: SyntaxKind,
}

impl Group {
    fn new(kind: Kind, at: usize) -> Group {
        Group {
            kind,
            run: 0,
            run_at: at,
            inner: 0,
            inner_at: at,
            best: (0, at),
            params: false,
            pattern: kind == Kind::Arms,
            keyword: EOF,
        }
    }

    /// The bound of the current run.
    fn current(&self) -> (u32, usize) {
        let at = if self.inner > 0 {
            self.inner_at
        } else {
            self.run_at
        };
        (self.run + self.inner, at)
    }

    fn value(&self) -> (u32, usize) {
        let c = self.current();
        if c.0 > self.best.0 { c } else { self.best }
    }

    fn reset(&mut self) {
        self.best = self.value();
        self.run = 0;
        self.inner = 0;
        self.params = false;
        self.pattern = self.kind == Kind::Arms;
        self.keyword = EOF;
    }

    fn count(&mut self, at: usize) {
        if self.kind != Kind::Tokens {
            self.run += 1;
            self.run_at = at;
        }
    }
}

struct Scan {
    stack: Vec<Group>,
    /// The last three tokens, last first, and whether each was an identifier before contextual
    /// keywords were told apart.
    prev: [SyntaxKind; 3],
    prev_ident: [bool; 3],
    /// The last token can end an expression, so a `|` after it is binary.
    prev_ends_expr: bool,
    prev_binary_pipe: bool,
    /// The last token was a `}`.
    after_brace: bool,
    /// The last token was the `#` or `#!` of an attribute.
    attr: bool,
}

impl Scan {
    fn top(&mut self) -> &mut Group {
        self.stack.last_mut().expect("the root is never closed")
    }

    fn open(&mut self, kind: Kind, at: usize) {
        self.stack.push(Group::new(kind, at));
    }

    fn close(&mut self) {
        let g = self.stack.pop().expect("not the root");
        let (mut v, at) = g.value();
        let p = self.top();
        // In a token tree, a group is not a token of a run, but it still nests.
        if p.kind == Kind::Tokens {
            v += 1;
        }
        if v > p.inner {
            p.inner = v;
            p.inner_at = at;
        }
        if g.kind != Kind::Attr {
            p.count(at);
        }
        // The arms have ended the `match`: braces after them are not arms.
        if g.kind == Kind::Arms {
            p.keyword = EOF;
        }
    }

    /// Closes the `<` groups above the innermost bracket: they were comparisons.
    fn close_angles(&mut self) {
        while self.stack.len() > 1 && self.top().kind == Kind::Angle {
            self.close();
        }
    }

    /// Ends the run of the innermost bracket.
    fn end_statement(&mut self) {
        self.close_angles();
        self.top().reset();
    }

    fn token(
        &mut self,
        kind: SyntaxKind,
        ident: bool,
        at: usize,
        joint: bool,
        next: Option<SyntaxKind>,
    ) {
        let in_tokens = self.top().kind == Kind::Tokens;
        if std::mem::take(&mut self.after_brace)
            && !in_tokens
            && (kind == POUND || !(kind.is_punct() || kind == AS_KW || kind == ELSE_KW))
        {
            self.end_statement();
        }
        let attr = std::mem::take(&mut self.attr);
        let mut ends_expr = false;
        let mut binary_pipe = false;
        match kind {
            L_PAREN | L_BRACK | L_CURLY => {
                let (p, pi) = (self.prev, self.prev_ident);
                // `name!(...)`, or `macro_rules! name {...}`.
                let g = if in_tokens
                    || (p[0] == BANG && pi[1])
                    || (pi[0] && p[1] == BANG && p[2] == MACRO_RULES_KW)
                {
                    Kind::Tokens
                } else if attr && kind == L_BRACK {
                    Kind::Attr
                } else if kind == L_CURLY
                    && self.top().keyword == MATCH_KW
                    && (self.prev_ends_expr || p[0] == R_CURLY)
                {
                    Kind::Arms
                } else {
                    Kind::Bracket
                };
                self.open(g, at);
            }
            R_PAREN | R_BRACK | R_CURLY => {
                if self.stack.iter().skip(1).any(|g| g.kind != Kind::Angle) {
                    self.close_angles();
                    self.close();
                } else {
                    self.top().count(at);
                }
                ends_expr = kind != R_CURLY;
                self.after_brace = kind == R_CURLY;
            }
            _ if in_tokens => {}
            POUND => self.attr = true,
            BANG if attr => self.attr = true,
            SEMICOLON => self.end_statement(),
            COMMA => {
                let g = self.top();
                if g.params {
                    g.count(at);
                } else {
                    g.reset();
                }
            }
            // `=>`: the arm's pattern has ended.
            R_ANGLE if joint && self.prev[0] == EQ => {
                self.end_statement();
                self.top().pattern = false;
            }
            // `->`
            R_ANGLE if joint && self.prev[0] == MINUS => self.top().count(at),
            R_ANGLE => {
                if self.top().kind == Kind::Angle && next != Some(EQ) {
                    self.close();
                    ends_expr = true;
                } else {
                    self.top().count(at);
                }
            }
            L_ANGLE => {
                self.top().count(at);
                let compares = self.prev[0].is_literal()
                    || matches!(self.prev[0], R_PAREN | R_BRACK | QUESTION)
                    || next == Some(EQ);
                if !compares {
                    self.open(Kind::Angle, at);
                }
            }
            PIPE if self.top().pattern => self.top().reset(),
            PIPE => {
                let after_binary = joint && self.prev[0] == PIPE && self.prev_binary_pipe;
                let ends = self.prev_ends_expr;
                let g = self.top();
                g.count(at);
                if g.params {
                    g.params = false;
                } else if ends || after_binary {
                    binary_pipe = true;
                } else {
                    g.params = true;
                }
            }
            _ => {
                let g = self.top();
                g.count(at);
                // Keywords that cannot start a block-like expression do not hide a `match`.
                if kind.is_keyword(Edition::Edition2024)
                    && !matches!(
                        kind,
                        SELF_KW
                            | SELF_TYPE_KW
                            | SUPER_KW
                            | CRATE_KW
                            | TRUE_KW
                            | FALSE_KW
                            | AWAIT_KW
                            | AS_KW
                            | MUT_KW
                            | REF_KW
                            | DYN_KW
                    )
                {
                    g.keyword = kind;
                    if kind == IF_KW {
                        g.pattern = false;
                    }
                }
                ends_expr = kind.is_literal()
                    || matches!(
                        kind,
                        IDENT
                            | LIFETIME_IDENT
                            | QUESTION
                            | UNDERSCORE
                            | SELF_KW
                            | SELF_TYPE_KW
                            | SUPER_KW
                            | CRATE_KW
                            | TRUE_KW
                            | FALSE_KW
                            | AWAIT_KW
                    );
            }
        }
        self.prev = [kind, self.prev[0], self.prev[1]];
        self.prev_ident = [ident, self.prev_ident[0], self.prev_ident[1]];
        self.prev_ends_expr = ends_expr;
        self.prev_binary_pipe = binary_pipe;
    }
}
