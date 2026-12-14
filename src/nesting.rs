//! A bound on how deeply code nests, read from its tokens before it is parsed.
//!
//! The parser recurses with the nesting of the code, freeing a syntax tree recurses with its
//! depth, and building a tree takes time that grows with the square of its depth. So
//! [`outline::parse`](crate::outline::parse) refuses code whose bound is over
//! [`MAX_NESTING`], and parses the rest on a stack of a fixed size.
//!
//! The bound must not be less than the depth of the tree, up to a constant factor, for any
//! input, valid or not: the parser recovers from errors, and it then nests in ways that valid
//! code does not. Depth comes from groups (`()`, `[]`, `{}`, also inside the token tree of a
//! macro call, since the parser reads such a tree as code where a macro call is not allowed),
//! and from chains that no bracket delimits: paths, operators, method calls, attributes,
//! keywords, `else if`, closures and generic arguments. So the scan keeps a stack of groups,
//! and in each group counts the tokens of the current *run*. The bound of a group is the
//! largest, over its runs, of the run's length plus the largest bound of a group inside it. A
//! group's tokens are not counted in the run of the group around it, but the group counts as
//! one token there, so `a[0][0]` grows as `a.b.c` does.
//!
//! A run ends where every construct that started in the group has ended:
//! - at a `;`, a `,` or a `=>` that follows the end of an operand (a name, a literal, a
//!   lifetime, `?`, `_`, or a closing bracket other than the `]` of an attribute), except a
//!   `,` between the bars of closure parameters. After anything else, such as an operator or
//!   a keyword, the parser may still be inside a construct: it takes the token into an error
//!   node there and goes on, so the token is counted instead. After the `>` of generic
//!   arguments, a `;` or `,` ends the run unless an operator follows: if that `>` compared,
//!   the parser goes on only with an operator;
//! - at a `}` followed by `#` or by a token that cannot continue the construct the braces
//!   belong to (not punctuation, `as`, `else` or `in`), unless the `}` is in closure
//!   parameters, in the pattern of a `let` or of a `for` loop (which only a `=` of its own or
//!   `in` ends, not `..=`), or in generic arguments;
//! - at a `|` between the alternatives of a match arm's pattern, in the braces that follow
//!   `match <expr>`, while the alternative before it is one that the parser reads as a whole
//!   pattern: a name or path, a literal, a range, `_`, `&`, `ref`, `mut`, `box`, `@`, a macro
//!   call, and tuple, struct and slice groups. At anything else the parser leaves the pattern
//!   and reads the rest of the arm as an expression, so no `|` of that arm ends a run.
//!
//! A `|` opens closure parameters unless it follows the end of an operand. Between the bars, a
//! `|` closes them if it follows the end of a pattern or type, and otherwise opens the
//! parameters of a closure in the body: the parser ends parameters at a token that cannot
//! continue them, such as `move`. A `|` right after a `}` may be either an operator, after a
//! struct literal, or the start of a closure, after a block that ends a statement, so after one
//! only a `;` ends the run. `<` opens a group of its own unless it compares (after a literal,
//! `)`, `]` or `?`, or before `=`), and `>` closes it; the end of a run closes every such group
//! that is still open, since those were comparisons.
//!
//! A name, literal or lifetime right after another one is not counted: two of them in a row
//! never nest, so a macro call of many plain tokens adds nothing. A contextual keyword such as
//! `union` or `yeet` is a name here, as the parser reads it wherever a name may be. Comments
//! and doc comments add nothing.

use ra_ap_parser::{LexedStr, SyntaxKind, SyntaxKind::*};

/// The largest nesting bound that [`outline::parse`](crate::outline::parse) accepts. The
/// largest bound of the 123798 files of the cargo registry, reth and stateless is 815 (see
/// `docs/design.md`), so this keeps a margin of 5 over real code.
pub const MAX_NESTING: u32 = 4096;

/// The nesting bound of `text`, and the byte offset of the deepest token found.
pub fn nesting(text: &str) -> (u32, usize) {
    nesting_of(&crate::outline::lex(text))
}

/// [`nesting`] of tokens already lexed, so that the parser can take the same tokens.
pub fn nesting_of(lexed: &LexedStr<'_>) -> (u32, usize) {
    // Test hook, in test builds only: `NANOANALYZER_TEST_FORGE_NESTING=N` makes every bound N,
    // as if the scan missed a shape. Tests use it to check what a missed shape does.
    #[cfg(debug_assertions)]
    if let Some(n) = std::env::var("NANOANALYZER_TEST_FORGE_NESTING")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return (n, 0);
    }
    let mut s = Scan {
        stack: vec![Group::new(Kind::Root, 0)],
        brackets: 0,
        prev: EOF,
        prev_ends_expr: false,
        prev_operand: [false; 2],
        prev_atom: false,
        prev_angle: false,
        prev_binary_pipe: false,
        prev_pound: false,
        after_brace: false,
    };
    let mut joint = false;
    for i in 0..lexed.len() {
        let raw = lexed.kind(i);
        if raw.is_trivia() || matches!(raw, OUTER_DOC_COMMENT | INNER_DOC_COMMENT) {
            joint = false;
            continue;
        }
        // A contextual keyword such as `union` or `yeet` stays a name: the parser reads it as
        // one wherever a name may be, also after an operand, where a bar is an operator.
        let kind = raw;
        let next = (i + 1 < lexed.len()).then(|| lexed.kind(i + 1));
        let after = (i + 1..lexed.len())
            .map(|j| lexed.kind(j))
            .find(|k| !(k.is_trivia() || matches!(k, OUTER_DOC_COMMENT | INNER_DOC_COMMENT)));
        s.token(kind, lexed.text_start(i), joint, next, after);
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
    /// `<`, which may open generic arguments.
    Angle,
    /// The braces after `match <expr>`.
    Arms,
}

/// Where the scan is in a match arm's pattern, as the parser reads it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pat {
    /// Not in a pattern.
    Off,
    /// At the start of an arm, where a leading `|` may come.
    Init,
    /// Where an alternative must start: after a `|`, `&`, `ref`, `mut`, `box` or `@`.
    Start,
    /// After a name that may bind or start a path.
    Ident,
    /// After a path of more than one segment.
    Path,
    /// After the first `:` of a `::`.
    Colon,
    /// After a `::`.
    Sep,
    /// After a `-`, before a literal.
    Neg,
    /// After the `!` of a macro call.
    Bang,
    /// After a literal.
    Lit,
    /// After the first `.` of a range.
    Dot,
    /// After `..`, which may end the alternative.
    Range,
    /// After `..=` or `...`, before the end of the range.
    RangeEnd,
    /// After a group or `_`: the alternative is complete.
    Done,
    /// Something the parser does not read as a pattern: the rest of the arm is counted.
    Dead,
}

impl Pat {
    /// An alternative ends here, so a `|` starts the next one.
    fn complete(self) -> bool {
        matches!(
            self,
            Pat::Ident | Pat::Path | Pat::Lit | Pat::Range | Pat::Done
        )
    }

    fn starts(self) -> bool {
        matches!(self, Pat::Init | Pat::Start)
    }

    /// Where the end of a range may come.
    fn in_range(self) -> bool {
        matches!(self, Pat::Range | Pat::RangeEnd)
    }

    /// The state after `kind`, a token that is not a `|` or a bracket.
    fn step(self, kind: SyntaxKind, joint: bool) -> Pat {
        match kind {
            IDENT | SELF_KW | SELF_TYPE_KW | SUPER_KW | CRATE_KW
                if self.starts() || self.in_range() =>
            {
                Pat::Ident
            }
            IDENT | SELF_KW | SELF_TYPE_KW | SUPER_KW | CRATE_KW if self == Pat::Sep => Pat::Path,
            COLON if matches!(self, Pat::Init | Pat::Start | Pat::Ident | Pat::Path) => Pat::Colon,
            COLON if self == Pat::Colon && joint => Pat::Sep,
            k if (k.is_literal() || matches!(k, TRUE_KW | FALSE_KW))
                && (matches!(self, Pat::Init | Pat::Start | Pat::Neg) || self.in_range()) =>
            {
                Pat::Lit
            }
            MINUS if self.starts() || self.in_range() => Pat::Neg,
            DOT if matches!(
                self,
                Pat::Init | Pat::Start | Pat::Ident | Pat::Path | Pat::Lit
            ) =>
            {
                Pat::Dot
            }
            DOT if self == Pat::Dot && joint => Pat::Range,
            DOT | EQ if self == Pat::Range && joint => Pat::RangeEnd,
            UNDERSCORE if self.starts() => Pat::Done,
            AMP | MUT_KW | REF_KW | BOX_KW if self.starts() => Pat::Start,
            AT if self == Pat::Ident => Pat::Start,
            BANG if matches!(self, Pat::Ident | Pat::Path) => Pat::Bang,
            _ => Pat::Dead,
        }
    }

    /// The state once the group that `open` opens here has closed.
    fn group(self, open: SyntaxKind) -> Pat {
        let fits = match open {
            L_PAREN => matches!(
                self,
                Pat::Init | Pat::Start | Pat::Ident | Pat::Path | Pat::Bang
            ),
            L_CURLY => matches!(self, Pat::Ident | Pat::Path | Pat::Bang),
            _ => matches!(self, Pat::Init | Pat::Start | Pat::Bang),
        };
        if fits { Pat::Done } else { Pat::Dead }
    }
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
    /// A `|` followed a `}` in the current run. The parser reads that bar as an operator after
    /// a struct literal, and as the start of a closure after a block that ends a statement, so
    /// which bars open parameters is not known until the run ends, and neither a `}` nor a
    /// `,` or `=>` ends it.
    bars: bool,
    /// The brackets of an attribute: their `]` does not end an operand.
    attr: bool,
    /// Where a match arm's pattern is, in the braces of a `match`.
    pat: Pat,
    /// The last keyword of the current run.
    keyword: SyntaxKind,
    /// In the pattern of a `let` or of a `for` loop, before its `=` or `in`.
    head: bool,
    /// An `impl` is in the current run, so a `for` is that of the `impl`.
    in_impl: bool,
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
            bars: false,
            attr: false,
            pat: if kind == Kind::Arms {
                Pat::Init
            } else {
                Pat::Off
            },
            keyword: EOF,
            head: false,
            in_impl: false,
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
        self.bars = false;
        self.pat = if self.kind == Kind::Arms {
            Pat::Init
        } else {
            Pat::Off
        };
        self.keyword = EOF;
        self.head = false;
        self.in_impl = false;
    }

    fn count(&mut self, at: usize) {
        self.run += 1;
        self.run_at = at;
    }
}

struct Scan {
    stack: Vec<Group>,
    /// The groups on the stack that are brackets, not `<`. A count, since looking for one on a
    /// stack of many `<` groups at each closing bracket took time quadratic in them.
    brackets: usize,
    /// The last token.
    prev: SyntaxKind,
    /// The last token can end an expression, so a `|` after it is binary.
    prev_ends_expr: bool,
    /// The last two tokens, last first: whether each ends an operand, so that a `;`, `,` or
    /// `=>` after it ends the run.
    prev_operand: [bool; 2],
    /// The last token was a name, a literal or a lifetime.
    prev_atom: bool,
    /// The last token was a `>` that closed a `<` group.
    prev_angle: bool,
    prev_binary_pipe: bool,
    /// The last token was the `#` or `#!` of an attribute.
    prev_pound: bool,
    /// The last token was a `}`.
    after_brace: bool,
}

impl Scan {
    fn top(&mut self) -> &mut Group {
        self.stack.last_mut().expect("the root is never closed")
    }

    fn open(&mut self, kind: Kind, at: usize) {
        if kind != Kind::Angle {
            self.brackets += 1;
        }
        self.stack.push(Group::new(kind, at));
    }

    fn close(&mut self) {
        let g = self.stack.pop().expect("not the root");
        if g.kind != Kind::Angle {
            self.brackets -= 1;
        }
        let (v, at) = g.value();
        let p = self.top();
        if v > p.inner {
            p.inner = v;
            p.inner_at = at;
        }
        p.count(at);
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

    /// Reads one token. `next` is the token right after it, `after` the next one that is not
    /// trivia.
    fn token(
        &mut self,
        kind: SyntaxKind,
        at: usize,
        joint: bool,
        next: Option<SyntaxKind>,
        after: Option<SyntaxKind>,
    ) {
        if std::mem::take(&mut self.after_brace)
            && (kind == POUND || !(kind.is_punct() || matches!(kind, AS_KW | ELSE_KW | IN_KW)))
        {
            // Not between the bars of closure parameters, in generic arguments, or in the
            // pattern of a `let` or `for`: the parser goes on there after a `}`.
            let g = self.top();
            if !(g.params || g.bars || g.head || g.kind == Kind::Angle) {
                self.end_statement();
            }
        }
        // A `;` or `,` after the `>` of generic arguments ends the run too, unless an operator
        // follows. If the `>` compared instead, the parser takes the `;` into an error node as
        // the right side of the `>`, and only an operator after it goes on with the chain.
        let operand = self.prev_operand[0] || (self.prev_angle && !after.is_some_and(continues));
        let atom = matches!(kind, IDENT | LIFETIME_IDENT) || kind.is_literal();
        let mut ends_expr = false;
        let mut ends_operand = false;
        let mut binary_pipe = false;
        let mut closes_angle = false;
        // A token of a match arm's pattern.
        let pat = self.top().pat;
        if pat != Pat::Off
            && !matches!(
                kind,
                PIPE | L_PAREN | L_BRACK | L_CURLY | R_PAREN | R_BRACK | R_CURLY
            )
            && !(kind == R_ANGLE && joint && self.prev == EQ)
        {
            self.top().pat = if kind == IF_KW {
                Pat::Off
            } else {
                pat.step(kind, joint)
            };
        }
        match kind {
            L_PAREN | L_BRACK | L_CURLY => {
                let after_expr = self.prev_ends_expr || self.prev == R_CURLY;
                let top = self.top();
                if top.pat != Pat::Off {
                    top.pat = top.pat.group(kind);
                }
                let g = if kind == L_CURLY && top.keyword == MATCH_KW && after_expr {
                    Kind::Arms
                } else {
                    Kind::Bracket
                };
                self.open(g, at);
                self.top().attr = kind == L_BRACK && self.prev_pound;
            }
            R_PAREN | R_BRACK | R_CURLY => {
                let mut attr = false;
                if self.brackets > 0 {
                    self.close_angles();
                    attr = self.top().attr;
                    self.close();
                } else {
                    self.top().count(at);
                }
                ends_expr = kind != R_CURLY && !attr;
                ends_operand = !attr;
                self.after_brace = kind == R_CURLY;
            }
            SEMICOLON if operand => self.end_statement(),
            COMMA => {
                let g = self.top();
                if g.params || g.bars || !operand {
                    g.count(at);
                } else {
                    g.reset();
                }
            }
            // `=>`: the arm's pattern has ended.
            R_ANGLE if joint && self.prev == EQ => {
                if self.prev_operand[1] && !self.top().bars {
                    self.end_statement();
                } else {
                    self.top().count(at);
                }
                self.top().pat = Pat::Off;
            }
            // `->`
            R_ANGLE if joint && self.prev == MINUS => self.top().count(at),
            R_ANGLE => {
                // Generic arguments may close here, or a comparison goes on: either way, no
                // operand has ended for sure.
                if self.top().kind == Kind::Angle && next != Some(EQ) {
                    self.close();
                    closes_angle = true;
                } else {
                    self.top().count(at);
                }
            }
            L_ANGLE => {
                self.top().count(at);
                let compares = self.prev.is_literal()
                    || matches!(self.prev, R_PAREN | R_BRACK | QUESTION)
                    || next == Some(EQ);
                if !compares {
                    self.open(Kind::Angle, at);
                }
            }
            PIPE if pat != Pat::Off => {
                let g = self.top();
                if pat.complete() {
                    g.reset();
                    g.pat = Pat::Start;
                } else {
                    g.count(at);
                    g.pat = if pat == Pat::Init {
                        Pat::Start
                    } else {
                        Pat::Dead
                    };
                }
            }
            PIPE => {
                let after_binary = joint && self.prev == PIPE && self.prev_binary_pipe;
                let (ends, prev) = (self.prev_ends_expr, self.prev);
                let g = self.top();
                g.count(at);
                g.bars |= prev == R_CURLY;
                if g.params {
                    // A closing bar follows the end of a pattern or type. Any other bar opens
                    // a closure in the body of the one whose parameters the parser has ended.
                    g.params = !(ends || matches!(prev, R_CURLY | R_ANGLE | PIPE | BANG | DOT));
                } else if ends || after_binary {
                    binary_pipe = true;
                } else {
                    g.params = true;
                }
            }
            _ => {
                let repeat = atom && self.prev_atom;
                // Only a `=` of its own ends a pattern: `..=`, `==` or `=>` does not.
                let lone = !(joint && self.prev.is_punct()) && !matches!(next, Some(EQ | R_ANGLE));
                let g = self.top();
                if !repeat {
                    g.count(at);
                }
                // Keywords that cannot start a block-like expression do not hide a `match`.
                if kind.is_keyword(crate::outline::EDITION)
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
                    // `for` starts a pattern unless it is the `for` of an `impl` or binds
                    // lifetimes (`for<'a>`).
                    if kind == LET_KW || (kind == FOR_KW && !g.in_impl && after != Some(L_ANGLE)) {
                        g.head = true;
                    }
                    g.in_impl |= kind == IMPL_KW;
                    g.keyword = kind;
                }
                if kind == IN_KW || (kind == EQ && lone) {
                    g.head = false;
                }
                ends_expr = atom
                    || matches!(
                        kind,
                        QUESTION
                            | UNDERSCORE
                            | SELF_KW
                            | SELF_TYPE_KW
                            | SUPER_KW
                            | CRATE_KW
                            | TRUE_KW
                            | FALSE_KW
                            | AWAIT_KW
                    );
                ends_operand = ends_expr;
            }
        }
        self.prev_pound = kind == POUND || (kind == BANG && self.prev == POUND);
        self.prev = kind;
        self.prev_ends_expr = ends_expr;
        self.prev_operand = [ends_operand, self.prev_operand[0]];
        self.prev_atom = atom;
        self.prev_angle = closes_angle;
        self.prev_binary_pipe = binary_pipe;
    }
}

/// A token that can go on with an expression after a token that the parser took into an error
/// node: a binary, assignment or range operator, `as`, or a postfix or call.
fn continues(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        EQ | PLUS
            | MINUS
            | STAR
            | SLASH
            | PERCENT
            | CARET
            | AMP
            | PIPE
            | L_ANGLE
            | R_ANGLE
            | BANG
            | DOT
            | QUESTION
            | L_PAREN
            | L_BRACK
            | AS_KW
    )
}
