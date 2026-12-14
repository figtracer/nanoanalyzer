//! Per-file facts for name resolution: a pure function of a `.rs` file's bytes, stored by blob
//! id like the outline. A record holds the file's scopes, `mod` declarations, `use` leaves,
//! definitions, impl headers, and the path and method-call sites with their enclosing item.
//! A method call carries its receiver as an [`Expr`]: what the syntax says about the value, down
//! to the declared types ([`Ty`]) and the sites that it is made of.
//!
//! Every table is a `Vec` of fixed-size rows. A name is a `u32` rank in the sorted name arena,
//! and a reference to a row is a `u32` index. `defs` and `uses` are sorted by their lookup key,
//! so the resolver finds a name with a binary search.

use std::{collections::BTreeMap, io};

use ra_ap_syntax::{
    AstNode, Direction, SourceFile, SyntaxKind, SyntaxNode, TextSize, WalkEvent,
    ast::{
        self, HasArgList, HasGenericArgs, HasGenericParams, HasName, HasTypeBounds, HasVisibility,
    },
};

use crate::{
    codec::{Reader, Writer, invalid},
    macros::Macros,
    outline::{
        EDITION, Kind, MacroUse, checked_text, line_starts, macro_use, on_parse_stack, use_leaves,
    },
};

const MAGIC: &[u8; 4] = b"NAFX";
const FORMAT: u8 = 18;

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
    /// The scope of a [`Template`].
    pub template: bool,
}

/// The items in the braces of a macro call in item position, as `cfg_unix! { fn f() {} }`,
/// read as items of a scope of their own. They are items of the module `host` only if every
/// macro of that name gives its items back in place ([`Rest::Items`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Template {
    /// The module scope that the call is in.
    pub host: u32,
    pub scope: u32,
    /// The name of the macro.
    pub name: u32,
}

/// A `mod name;` declaration, with the name of its `#[path]` file if it has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModDecl {
    pub def: u32,
    pub path: u32,
    /// The path attribute could not be read.
    pub opaque: bool,
    /// The path is that of a `cfg_attr`: the file is there under its condition only, else
    /// where a declaration without it puts it.
    pub cfg: bool,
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
    /// The [`Ty`] of a field, a const or a static, the return type of a function, the
    /// target of a type alias, or the supertraits of a trait.
    pub ty: u32,
}

/// A tuple or unit struct or variant: its name is also a value.
pub const CTOR: u8 = 1;
/// The item has a `#[cfg]` attribute.
pub const CFG: u8 = 2;
/// A function with a `self` parameter.
pub const METHOD: u8 = 4;
/// An `async fn`: a call gives a future of the return type.
pub const ASYNC: u8 = 8;
/// A method that takes `&self`. With [`MUT_SELF`], a `self` with a type other than `Self`,
/// `&Self` or `&mut Self`.
pub const REF_SELF: u8 = 16;
/// A method that takes `&mut self`. The bit of [`CTOR`], which no function has.
pub const MUT_SELF: u8 = 1;

/// How a method takes `self`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelfKind {
    Value,
    Ref,
    Mut,
    /// By another type, as `self: Pin<&mut Self>`, or in an impl for a reference to the type.
    Other,
}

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
    /// The self type of the impl is a reference, as in `impl Trait for &Type`.
    pub by_ref: bool,
    /// The impl is for some arguments of the type only, as `impl Type<u8>`: an argument of
    /// the self type is not a generic parameter of the impl, or one is there twice.
    pub narrow: bool,
    /// The [`TyKind::Param`] row of the bounds of the self type of an impl, if it is a
    /// generic parameter of the impl, as `T` in `impl<T: Bound> Trait for T`.
    pub self_bounds: u32,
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

/// What a method call's receiver is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recv {
    /// Not a method call, or a receiver that the syntax says nothing about.
    Other,
    /// Not a receiver: the site is a call read from the tokens of a macro's arguments, which
    /// the macro may use in any way.
    Tokens,
    /// The receiver, as an [`Expr`].
    Expr(u32),
    /// Not a method call: an operator, which calls the trait method that the site names if
    /// the type of its operand is not a primitive.
    Operator,
}

/// The trait method that an operator of a binary or prefix expression calls.
fn operator(token: SyntaxKind, expr: SyntaxKind) -> Option<&'static str> {
    use SyntaxKind as K;
    let prefix = expr == K::PREFIX_EXPR;
    Some(match token {
        K::MINUS if prefix => "neg",
        K::BANG if prefix => "not",
        _ if prefix => return None,
        K::EQ2 => "eq",
        K::NEQ => "ne",
        K::L_ANGLE => "lt",
        K::LTEQ => "le",
        K::R_ANGLE => "gt",
        K::GTEQ => "ge",
        K::PLUS => "add",
        K::MINUS => "sub",
        K::STAR => "mul",
        K::SLASH => "div",
        K::PERCENT => "rem",
        K::AMP => "bitand",
        K::PIPE => "bitor",
        K::CARET => "bitxor",
        K::SHL => "shl",
        K::SHR => "shr",
        K::PLUSEQ => "add_assign",
        K::MINUSEQ => "sub_assign",
        K::STAREQ => "mul_assign",
        K::SLASHEQ => "div_assign",
        K::PERCENTEQ => "rem_assign",
        K::AMPEQ => "bitand_assign",
        K::PIPEEQ => "bitor_assign",
        K::CARETEQ => "bitxor_assign",
        K::SHLEQ => "shl_assign",
        K::SHREQ => "shr_assign",
        _ => return None,
    })
}

/// A type as written. `kids` is a run of `ty_kids`, which holds [`Ty`] indices or [`NONE`]
/// for a type that has no row (a tuple, a function pointer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ty {
    pub kind: TyKind,
    pub path: PathRef,
    pub kids: Run,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Run {
    pub start: u32,
    pub len: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TyKind {
    /// A path. The kids are the type and const arguments of its last segment, in order.
    Path,
    /// `&T` or `&mut T`: one kid.
    Ref,
    /// `*const T` or `*mut T`: one kid.
    Ptr,
    /// `[T]` or `[T; N]`: one kid.
    Seq,
    /// A value of some type with these traits: `dyn A + B` or `impl A`. The kids are the
    /// paths of the traits.
    Traits,
    /// A generic parameter with bounds: as [`TyKind::Traits`] inside the item that declares
    /// it. In the type of a field or in a return type it stands for a type of the use.
    Param,
    /// The target of a type alias with parameters: the path lists their names, and the one
    /// kid is the target.
    Lambda,
}

const TY_KINDS: [TyKind; 7] = [
    TyKind::Path,
    TyKind::Ref,
    TyKind::Ptr,
    TyKind::Seq,
    TyKind::Traits,
    TyKind::Param,
    TyKind::Lambda,
];

/// A value whose type the syntax may give: the receiver of a method call, or what it is made
/// of. `a` and `b` are rows of the table that the kind names, or [`NONE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Expr {
    pub kind: ExprKind,
    pub a: u32,
    pub b: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ExprKind {
    /// `self`, where the function does not declare its type: `a` is 1 if it is `&self` or
    /// `&mut self`, else 0.
    SelfValue,
    /// `Self { .. }` or `Self(..)`.
    SelfType,
    /// A literal: a value of a type of the language.
    Literal,
    /// A value of a declared type: `a` is the [`Ty`], `b` the scope that it is written in.
    Typed,
    /// A path that is not called: `a` is its site.
    Path,
    /// `path(..)`: `a` is the site of the path, `b` the argument if there is exactly one.
    Call,
    /// `receiver.name(..)`: `a` is its site.
    Method,
    /// `Path { .. }`: `a` is the site of the path.
    Record,
    /// `a.name`: `b` is the name.
    Field,
    /// `&a`.
    Ref,
    /// `*a`.
    Deref,
    /// `a?`.
    Try,
    /// `a.await`.
    Await,
    /// An item of `a`, as `for x in a` binds it.
    Elem,
    /// What the one-field pattern `Path(x)` binds when it matches `a`: `b` is the site of the
    /// pattern's path.
    Payload,
}

const EXPR_KINDS: [ExprKind; 15] = [
    ExprKind::SelfValue,
    ExprKind::SelfType,
    ExprKind::Literal,
    ExprKind::Typed,
    ExprKind::Path,
    ExprKind::Call,
    ExprKind::Method,
    ExprKind::Record,
    ExprKind::Field,
    ExprKind::Ref,
    ExprKind::Deref,
    ExprKind::Try,
    ExprKind::Await,
    ExprKind::Elem,
    ExprKind::Payload,
];

/// What the fields of an [`Expr`] index.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Unused,
    /// 0 or 1.
    Bit,
    Expr,
    Site,
    Ty,
    Scope,
    Name,
}

impl ExprKind {
    fn slots(self) -> (Slot, Slot) {
        match self {
            ExprKind::SelfValue => (Slot::Bit, Slot::Unused),
            ExprKind::SelfType | ExprKind::Literal => (Slot::Unused, Slot::Unused),
            ExprKind::Typed => (Slot::Ty, Slot::Scope),
            ExprKind::Path | ExprKind::Method | ExprKind::Record => (Slot::Site, Slot::Unused),
            ExprKind::Call => (Slot::Site, Slot::Expr),
            ExprKind::Field => (Slot::Expr, Slot::Name),
            ExprKind::Ref | ExprKind::Deref | ExprKind::Try | ExprKind::Await | ExprKind::Elem => {
                (Slot::Expr, Slot::Unused)
            }
            ExprKind::Payload => (Slot::Expr, Slot::Site),
        }
    }
}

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
}

/// An argument of a macro call that was read as an expression. Its sites count only if every
/// macro of that name takes an expression there and writes it where the call is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guard {
    /// The sites in the argument: a run of `sites`.
    pub sites: Run,
    /// The path of the macro.
    pub name: PathRef,
    /// The place of the argument among the `count` arguments of the call.
    pub arg: u32,
    pub count: u32,
    /// The guard of the argument around the call, or [`NONE`].
    pub parent: u32,
    /// The call is among items, not in a body.
    pub items: bool,
    /// The macro is named like a standard expression macro, and the guard holds all of its
    /// arguments: it passes if the repository has no macro of that name.
    pub standard: bool,
}

/// What a rule of a `macro_rules!` does with one argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgKind {
    /// An `expr` fragment that the rule writes as code of the place of the call.
    Expr,
    /// As [`ArgKind::Expr`], beside an item at the top of the transcriber: the item is in the
    /// block of a call in a body, so the argument is code of the place only for a call
    /// among items.
    Beside,
    Other,
}

const ARG_KINDS: [ArgKind; 3] = [ArgKind::Expr, ArgKind::Beside, ArgKind::Other];

/// What follows the listed arguments of a rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rest {
    /// Nothing.
    End,
    /// Any number of arguments of this kind.
    Any(ArgKind),
    /// The matcher is not a list of fragments between commas: the rule may take any call.
    Opaque,
    /// The rule takes items, `$($i:item)*`, and writes each where the call is, with no more
    /// than attributes before it.
    Items,
}

const RESTS: [Rest; 6] = [
    Rest::End,
    Rest::Any(ArgKind::Expr),
    Rest::Any(ArgKind::Beside),
    Rest::Any(ArgKind::Other),
    Rest::Opaque,
    Rest::Items,
];

/// One rule of a `macro_rules!`: the kinds of its arguments, a run of `rule_args`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MacroRule {
    pub def: u32,
    pub args: Run,
    pub rest: Rest,
    /// The names of the items at the top of the transcriber, a run of `rule_names`: a call
    /// in a body declares them in the block of the call. [`NONE`] is a name that the call
    /// gives, or an import.
    pub names: Run,
}

/// A macro call that is a statement of a block, by the last name of its path. An item that
/// the macro declares is in scope in the whole block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct BlockCall {
    pub scope: u32,
    pub name: u32,
}

/// A place in the text that matters to the textual scope of `macro_rules!`: a definition, the
/// `mod` item of a file module (where its file's text goes) or the end of an inline module (where
/// its macros leave scope), or a macro call that may be expanded. `marks` is in text order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub kind: MarkKind,
    /// The scope that holds the definition, the `mod` item or the call.
    pub scope: u32,
    /// The definition of a `macro_rules!` or a `mod`; the bare name of a called macro.
    pub item: u32,
    /// The byte range of its node in the text that the facts were read from.
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkKind {
    Rules,
    Mod(MacroUse),
    /// A call by a name without a path: among items, as a statement, or in an expression.
    Call(CallKind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallKind {
    Items,
    Stmt,
    Expr,
}

const MARK_KINDS: [MarkKind; 7] = [
    MarkKind::Rules,
    MarkKind::Mod(MacroUse::No),
    MarkKind::Mod(MacroUse::Yes),
    MarkKind::Mod(MacroUse::Maybe),
    MarkKind::Call(CallKind::Items),
    MarkKind::Call(CallKind::Stmt),
    MarkKind::Call(CallKind::Expr),
];

/// Where the tokens of a text come from, for a text with macro calls expanded in it: runs of
/// `(offset, length, offset in the file)`, sorted. A token in no run is written by a macro's
/// transcriber and has no place in the file. `None` stands for the file's own text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Origins {
    pub runs: Vec<(u32, u32, u32)>,
}

impl Origins {
    /// The offset in the file of the byte at `at`, if it comes from the file.
    pub fn map(&self, at: u32) -> Option<u32> {
        let i = self.runs.partition_point(|r| r.0 <= at).checked_sub(1)?;
        let (start, len, from) = self.runs[i];
        (at < start + len).then(|| from + (at - start))
    }
}

/// The line and column of offset `at` of a text, given its origins and the line starts of
/// the file. A place that the file does not have is line 0, with the offset in the text as its
/// column, so that two such places stay apart.
pub fn place(origins: Option<&Origins>, line_starts: &[u32], at: u32) -> (u32, u32) {
    let at = match origins {
        None => at,
        Some(o) => match o.map(at) {
            Some(at) => at,
            None => return (0, at),
        },
    };
    let line = line_starts.partition_point(|&s| s <= at);
    (line as u32, at - line_starts[line - 1])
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
    pub types: Vec<Ty>,
    pub ty_kids: Vec<u32>,
    pub exprs: Vec<Expr>,
    /// The names after `fn` in the tokens of macro calls and macro definitions, sorted: the
    /// functions that a macro may declare.
    pub macro_fns: Vec<u32>,
    /// Sorted by the start of `sites`; a guard comes after the one around it.
    pub guards: Vec<Guard>,
    /// The rules of each `macro_rules!`, in the order of `defs`.
    pub macro_rules: Vec<MacroRule>,
    pub rule_args: Vec<ArgKind>,
    pub rule_names: Vec<u32>,
    /// Sorted by `(host, scope)`.
    pub templates: Vec<Template>,
    /// Sorted, without duplicates.
    pub block_calls: Vec<BlockCall>,
    pub marks: Vec<Mark>,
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

    pub fn kids(&self, ty: &Ty) -> &[u32] {
        &self.ty_kids[ty.kids.start as usize..(ty.kids.start + ty.kids.len) as usize]
    }

    /// The innermost guard of a site, or [`NONE`].
    pub fn guard_of(&self, site: u32) -> u32 {
        let holds = |g: &Guard| g.sites.start <= site && site - g.sites.start < g.sites.len;
        // Guards nest or are apart: the one that holds the site is the last that starts at or
        // before it, or one around that.
        let mut at = match self.guards.partition_point(|g| g.sites.start <= site) {
            0 => NONE,
            n => n as u32 - 1,
        };
        while let Some(g) = self.guards.get(at as usize) {
            if holds(g) {
                return at;
            }
            at = g.parent;
        }
        NONE
    }

    /// The templates of the module scope `host`.
    pub fn templates_of(&self, host: u32) -> &[Template] {
        let lo = self.templates.partition_point(|t| t.host < host);
        let hi = self.templates.partition_point(|t| t.host <= host);
        &self.templates[lo..hi]
    }

    /// The macro calls that are statements of the block scope `scope`.
    pub fn block_calls_of(&self, scope: u32) -> &[BlockCall] {
        let lo = self.block_calls.partition_point(|c| c.scope < scope);
        let hi = self.block_calls.partition_point(|c| c.scope <= scope);
        &self.block_calls[lo..hi]
    }

    /// The rules of the macro that the row `def` defines.
    pub fn rules_of(&self, def: u32) -> &[MacroRule] {
        let lo = self.macro_rules.partition_point(|r| r.def < def);
        let hi = self.macro_rules.partition_point(|r| r.def <= def);
        &self.macro_rules[lo..hi]
    }

    pub fn rule_args(&self, rule: &MacroRule) -> &[ArgKind] {
        &self.rule_args[rule.args.start as usize..(rule.args.start + rule.args.len) as usize]
    }

    pub fn rule_names(&self, rule: &MacroRule) -> &[u32] {
        &self.rule_names[rule.names.start as usize..(rule.names.start + rule.names.len) as usize]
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

    /// How the method `def` takes `self`.
    pub fn self_kind(&self, def: &Def) -> SelfKind {
        let by_ref = self
            .owners
            .get(def.owner as usize)
            .is_some_and(|o| o.by_ref);
        match (by_ref, def.flags & REF_SELF != 0, def.flags & MUT_SELF != 0) {
            (false, false, false) => SelfKind::Value,
            (false, true, false) => SelfKind::Ref,
            (false, false, true) => SelfKind::Mut,
            _ => SelfKind::Other,
        }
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
            let bits = [s.module, s.macros, s.path_attr, s.template];
            w.u8((0..4).map(|i| u8::from(bits[i]) << i).sum());
        }
        w.varint(self.mods.len() as u64);
        for m in &self.mods {
            w.varint(m.def.into());
            opt(&mut w, m.path);
            w.u8(u8::from(m.opaque) | u8::from(m.cfg) << 1);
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
            opt(&mut w, d.ty);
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
            let bits = [o.has_trait, o.trait_args, o.by_ref, o.narrow];
            w.u8(o.kind as u8 | (0..4).map(|i| u8::from(bits[i]) << (i + 3)).sum::<u8>());
            w.varint(o.scope.into());
            opt(&mut w, o.def);
            path(&mut w, o.self_path);
            opt(&mut w, o.self_bounds);
            path(&mut w, o.trait_path);
            w.varint(o.line.into());
        }
        w.varint(self.sites.len() as u64);
        for s in &self.sites {
            opt(&mut w, s.owner);
            w.varint(s.scope.into());
            opt(&mut w, s.within);
            let (tag, expr) = match s.recv {
                Recv::Other => (0, None),
                Recv::Tokens => (1, None),
                Recv::Expr(e) => (2, Some(e)),
                Recv::Operator => (3, None),
            };
            w.u8(s.kind as u8 | tag << 2 | s.path.flags << 5);
            w.varint(s.path.len.into());
            if let Some(e) = expr {
                w.varint(e.into());
            }
        }
        w.varint(self.types.len() as u64);
        for t in &self.types {
            w.u8(t.kind as u8);
            path(&mut w, t.path);
            w.varint(t.kids.len.into());
            for &k in self.kids(t) {
                opt(&mut w, k);
            }
        }
        w.varint(self.exprs.len() as u64);
        for e in &self.exprs {
            w.u8(e.kind as u8);
            let (a, b) = e.kind.slots();
            for (slot, v) in [(a, e.a), (b, e.b)] {
                if slot != Slot::Unused {
                    opt(&mut w, v);
                }
            }
        }
        w.varint(self.macro_fns.len() as u64);
        for &n in &self.macro_fns {
            w.varint(n.into());
        }
        w.varint(self.guards.len() as u64);
        for g in &self.guards {
            w.varint(g.sites.start.into());
            w.varint(g.sites.len.into());
            path(&mut w, g.name);
            w.varint(g.arg.into());
            w.varint(g.count.into());
            opt(&mut w, g.parent);
            w.u8(u8::from(g.items) | u8::from(g.standard) << 1);
        }
        w.varint(self.macro_rules.len() as u64);
        for r in &self.macro_rules {
            w.varint(r.def.into());
            w.u8(RESTS.iter().position(|x| *x == r.rest).expect("listed") as u8);
            w.varint(r.args.len.into());
            for k in self.rule_args(r) {
                w.u8(ARG_KINDS.iter().position(|x| x == k).expect("listed") as u8);
            }
            w.varint(r.names.len.into());
            for &n in self.rule_names(r) {
                opt(&mut w, n);
            }
        }
        w.varint(self.templates.len() as u64);
        for t in &self.templates {
            w.varint(t.host.into());
            w.varint(t.scope.into());
            w.varint(t.name.into());
        }
        w.varint(self.block_calls.len() as u64);
        for c in &self.block_calls {
            w.varint(c.scope.into());
            w.varint(c.name.into());
        }
        w.varint(self.marks.len() as u64);
        for m in &self.marks {
            w.u8(MARK_KINDS
                .iter()
                .position(|k| *k == m.kind)
                .expect("listed") as u8);
            w.varint(m.scope.into());
            w.varint(m.item.into());
            w.varint(m.start.into());
            w.varint((m.end - m.start).into());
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
                template: bits & 8 != 0,
            });
        }
        for _ in 0..r.count()? {
            let (def, path, bits) = (r.u32()?, unopt(&mut r)?, r.u8()?);
            f.mods.push(ModDecl {
                def,
                path,
                opaque: bits & 1 != 0,
                cfg: bits & 2 != 0,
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
                ty: unopt(&mut r)?,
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
                by_ref: bits & 32 != 0,
                narrow: bits & 64 != 0,
                scope: r.u32()?,
                def: unopt(&mut r)?,
                self_path: unpath(&mut r)?,
                self_bounds: unopt(&mut r)?,
                trait_path: unpath(&mut r)?,
                line: r.u32()?,
            });
        }
        for _ in 0..r.count()? {
            let (owner, scope, within, bits) = (unopt(&mut r)?, r.u32()?, unopt(&mut r)?, r.u8()?);
            let path = PathRef {
                start: next,
                len: r.u32()?,
                flags: bits >> 5,
            };
            next = next.saturating_add(path.len);
            let recv = match (bits >> 2) & 7 {
                0 => Recv::Other,
                1 => Recv::Tokens,
                2 => Recv::Expr(r.u32()?),
                3 => Recv::Operator,
                _ => return Err(invalid("unknown facts tag")),
            };
            f.sites.push(Site {
                owner,
                scope,
                within,
                kind: *pick(&SITE_KINDS, bits & 3)?,
                path,
                recv,
            });
        }
        for _ in 0..r.count()? {
            let kind = *pick(&TY_KINDS, r.u8()?)?;
            let path = unpath(&mut r)?;
            let kids = Run {
                start: f.ty_kids.len() as u32,
                len: r.count()? as u32,
            };
            for _ in 0..kids.len {
                f.ty_kids.push(unopt(&mut r)?);
            }
            f.types.push(Ty { kind, path, kids });
        }
        for _ in 0..r.count()? {
            let kind = *pick(&EXPR_KINDS, r.u8()?)?;
            let mut read = |slot: Slot| match slot {
                Slot::Unused => Ok(NONE),
                _ => unopt(&mut r),
            };
            let (a, b) = kind.slots();
            f.exprs.push(Expr {
                kind,
                a: read(a)?,
                b: read(b)?,
            });
        }
        for _ in 0..r.count()? {
            f.macro_fns.push(r.u32()?);
        }
        for _ in 0..r.count()? {
            let (start, len, name) = (r.u32()?, r.u32()?, unpath(&mut r)?);
            let (arg, count, parent, bits) = (r.u32()?, r.u32()?, unopt(&mut r)?, r.u8()?);
            f.guards.push(Guard {
                sites: Run { start, len },
                name,
                arg,
                count,
                parent,
                items: bits & 1 != 0,
                standard: bits & 2 != 0,
            });
        }
        for _ in 0..r.count()? {
            let (def, rest) = (r.u32()?, *pick(&RESTS, r.u8()?)?);
            let args = Run {
                start: f.rule_args.len() as u32,
                len: r.count()? as u32,
            };
            for _ in 0..args.len {
                f.rule_args.push(*pick(&ARG_KINDS, r.u8()?)?);
            }
            let names = Run {
                start: f.rule_names.len() as u32,
                len: r.count()? as u32,
            };
            for _ in 0..names.len {
                f.rule_names.push(unopt(&mut r)?);
            }
            f.macro_rules.push(MacroRule {
                def,
                args,
                rest,
                names,
            });
        }
        for _ in 0..r.count()? {
            f.templates.push(Template {
                host: r.u32()?,
                scope: r.u32()?,
                name: r.u32()?,
            });
        }
        for _ in 0..r.count()? {
            f.block_calls.push(BlockCall {
                scope: r.u32()?,
                name: r.u32()?,
            });
        }
        for _ in 0..r.count()? {
            let kind = *pick(&MARK_KINDS, r.u8()?)?;
            let (scope, item, start) = (r.u32()?, r.u32()?, r.u32()?);
            let end = start
                .checked_add(r.u32()?)
                .ok_or_else(|| invalid("mark out of range"))?;
            f.marks.push(Mark {
                kind,
                scope,
                item,
                start,
                end,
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
        let (sites, types) = (self.sites.len() as u32, self.types.len() as u32);
        let exprs = self.exprs.len() as u32;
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
                    && in_or_none(d.ty, types)
            })
            && self
                .uses
                .iter()
                .all(|u| u.scope < scopes && in_or_none(u.name, names) && path_ok(u.path))
            && self.owners.iter().all(|o| {
                o.scope < scopes
                    && in_or_none(o.def, defs)
                    && path_ok(o.self_path)
                    && in_or_none(o.self_bounds, types)
                    && path_ok(o.trait_path)
            })
            && self.sites.iter().all(|s| {
                in_or_none(s.owner, defs)
                    && s.scope < scopes
                    && in_or_none(s.within, owners)
                    && path_ok(s.path)
                    && match s.recv {
                        Recv::Expr(e) => e < exprs,
                        _ => true,
                    }
            })
            // A kid comes before its parent, so a walk down ends.
            && self.types.iter().enumerate().all(|(i, t)| {
                let kids = self.kids(t);
                let one = matches!(
                    t.kind,
                    TyKind::Ref | TyKind::Ptr | TyKind::Seq | TyKind::Lambda
                );
                path_ok(t.path)
                    && kids.iter().all(|&k| k == NONE || (k as usize) < i)
                    && (!one || (kids.len() == 1 && kids[0] != NONE))
            })
            && self.exprs.iter().enumerate().all(|(i, e)| {
                let fits = |slot: Slot, v: u32| match slot {
                    Slot::Unused => true,
                    Slot::Bit => v <= 1,
                    Slot::Expr => v == NONE || (v as usize) < i,
                    Slot::Site => v < sites,
                    Slot::Ty => in_or_none(v, types),
                    Slot::Scope => v < scopes,
                    Slot::Name => v < names,
                };
                let (a, b) = e.kind.slots();
                fits(a, e.a) && fits(b, e.b)
            })
            && self.macro_fns.iter().all(|&n| n < names)
            // A guard's parent comes before it, so a walk out ends.
            && self.guards.iter().enumerate().all(|(i, g)| {
                path_ok(g.name)
                    && g.name.len != 0
                    && (g.parent == NONE || (g.parent as usize) < i)
                    && g.sites.start.checked_add(g.sites.len).is_some_and(|end| end <= sites)
            })
            && self.guards.windows(2).all(|w| w[0].sites.start <= w[1].sites.start)
            && self.macro_rules.iter().all(|r| {
                r.def < defs
                    && (r.names.start.checked_add(r.names.len))
                        .is_some_and(|end| end as usize <= self.rule_names.len())
                    && r.args.start.checked_add(r.args.len)
                        .is_some_and(|end| end as usize <= self.rule_args.len())
            })
            && self.rule_names.iter().all(|&n| n == NONE || n < names)
            && self.macro_rules.windows(2).all(|w| w[0].def <= w[1].def)
            && self.templates.iter().all(|t| {
                let scope = self.scopes.get(t.scope as usize);
                t.name < names
                    && scope.is_some_and(|s| s.template && !s.module)
                    && self.scopes.get(t.host as usize).is_some_and(|s| s.module)
            })
            && self.templates.windows(2).all(|w| (w[0].host, w[0].scope) < (w[1].host, w[1].scope))
            && self.block_calls.iter().all(|c| {
                c.name < names && self.scopes.get(c.scope as usize).is_some_and(|s| !s.module)
            })
            && self.block_calls.windows(2).all(|w| w[0] < w[1])
            && self.marks.iter().all(|m| {
                m.scope < scopes
                    && match m.kind {
                        MarkKind::Call(_) => m.item < names,
                        MarkKind::Rules => m.item < defs,
                        MarkKind::Mod(_) => in_or_none(m.item, defs),
                    }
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
    parse_text_with(text, Macros::Off)
}

/// As [`parse_text`]; with `Macros::On`, with the [`Mark`]s that expansion walks.
pub fn parse_text_with(text: &str, macros: Macros) -> io::Result<Facts> {
    on_parse_stack(|| {
        let file = SourceFile::parse(text, EDITION).tree();
        of_tree(&file, None, line_starts(text), macros)
    })
}

/// The facts of a file's text with macro calls expanded in it, parsed into `file`: places are
/// those of the file, whose line starts are `line_starts`, through `origins`. Runs on the
/// caller's stack, which must be a parse stack.
pub fn of_expanded(file: &SourceFile, origins: &Origins, line_starts: &[u32]) -> Facts {
    of_tree(file, Some(origins), line_starts.to_vec(), Macros::On)
}

fn of_tree(
    file: &SourceFile,
    origins: Option<&Origins>,
    line_starts: Vec<u32>,
    macros: Macros,
) -> Facts {
    let mut x = Extract {
        marks: macros == Macros::On,
        origins,
        line_starts,
        shift: 0,
        macro_depth: 0,
        names: BTreeMap::new(),
        out: Facts::default(),
        site_segs: Vec::new(),
        scopes: vec![0],
        owners: Vec::new(),
        defs: Vec::new(),
        bound: Vec::new(),
        env: Vec::new(),
        floor: 0,
        guard: NONE,
        path_sites: Vec::new(),
        method_sites: Vec::new(),
        shared: BTreeMap::new(),
        frames: Vec::new(),
    };
    x.out.scopes.push(Scope {
        parent: NONE,
        module: true,
        macros: false,
        path_attr: false,
        template: false,
    });
    // A `#![macro_use]` of the file is a mark of no definition.
    let own = macro_use(file.syntax());
    if x.marks && own != MacroUse::No {
        x.out.marks.push(Mark {
            kind: MarkKind::Mod(own),
            scope: 0,
            item: NONE,
            start: 0,
            end: 0,
        });
    }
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
    /// The lengths of the bindings and their floor when the walk entered the node.
    env: usize,
    floor: usize,
    /// The site of a method call, whose receiver is read when the walk leaves the call.
    call: u32,
    /// The definition of an inline module, whose end is a [`Mark`].
    module: u32,
}

/// A generic parameter in scope, and the [`TyKind::Param`] row of its bounds, if it has any.
struct Generic {
    name: String,
    ty: u32,
}

/// A local binding in scope.
struct Binding {
    name: String,
    source: Source,
    /// Where the binding is written: the scope, the shift of its tree, and how many
    /// bindings were in scope before its pattern.
    scope: u32,
    shift: i64,
    limit: usize,
    /// The [`Expr`] of its value, once a receiver has asked for it.
    expr: Option<u32>,
}

#[derive(Clone)]
enum Source {
    Pat(ast::IdentPat),
    /// `self` with a declared type.
    SelfParam(ast::Type),
    /// A name in the arguments of a macro statement, which may bind it to any value.
    Macro,
}

/// Where an expression is read: the tree's shift, the scope, and the bindings that it sees.
#[derive(Clone, Copy)]
struct Cx {
    shift: i64,
    scope: u32,
    limit: usize,
    depth: u32,
}

/// How deep the value of a receiver is followed through bindings and operands.
const MAX_EXPR_DEPTH: u32 = 64;

struct Extract<'o> {
    /// Whether to read the [`Mark`]s, which only expansion walks.
    marks: bool,
    origins: Option<&'o Origins>,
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
    bound: Vec<Generic>,
    /// The local bindings in scope, innermost last. Those from `floor` on are of the
    /// innermost function, const or static.
    env: Vec<Binding>,
    floor: usize,
    /// The guard of the macro argument that the walk is in, or [`NONE`].
    guard: u32,
    /// The site of each path, by the file offset where the path starts, and of each method
    /// call, by the offset where the call ends. Both are sorted.
    path_sites: Vec<(u32, u32)>,
    method_sites: Vec<(u32, u32)>,
    /// The row of each distinct [`Expr`].
    shared: BTreeMap<Expr, u32>,
    frames: Vec<Frame>,
}

impl Extract<'_> {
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
        place(self.origins, &self.line_starts, offset)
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
        let path = ast::MacroCall::cast(call.clone()).and_then(|c| c.path());
        let name = path
            .as_ref()
            .and_then(|p| p.segment()?.name_ref())
            .map(|n| n.text().to_string());
        let text = tree.text().to_string();
        let standard = name.is_some_and(|n| EXPR_MACROS.contains(&n.as_str()));
        // Each level parses its text again: a bound keeps the work linear in the file.
        if !(standard && in_items)
            && self.macro_depth < MAX_MACRO_DEPTH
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
                self.macro_depth += 1;
                if let Some(path) = path {
                    self.guarded_args(&path, &args, in_items, standard);
                }
                self.macro_depth -= 1;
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
            if t.kind() != K::IDENT {
                continue;
            }
            let before = i.checked_sub(1).map(|j| tokens[j].kind());
            if before == Some(K::FN_KW) {
                let name = self.sym(t.text());
                self.out.macro_fns.push(name);
                continue;
            }
            if tokens.get(i + 1).is_none_or(|n| n.kind() != K::L_PAREN) {
                continue;
            }
            let kind = match before {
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
            self.site(kind, path, Recv::Tokens);
        }
    }

    /// The functions that a macro may declare where it is called: each name after `fn` in
    /// its definition, or in the tokens of a call.
    fn macro_fns(&mut self, node: &SyntaxNode) {
        use SyntaxKind as K;
        let mut after_fn = false;
        for t in node
            .descendants_with_tokens()
            .filter_map(|t| t.into_token())
        {
            match t.kind() {
                K::WHITESPACE | K::COMMENT => {}
                K::IDENT if after_fn => {
                    let name = self.sym(t.text());
                    self.out.macro_fns.push(name);
                    after_fn = false;
                }
                kind => after_fn = kind == K::FN_KW,
            }
        }
    }

    /// Reads the braces of a macro call in a module as items, in a [`Template`]. False if
    /// they are not items, or if the call is not in a module.
    fn template(&mut self, call: &SyntaxNode) -> bool {
        use SyntaxKind as K;
        let here = self.out.scopes[self.scope() as usize];
        let tree = call.children().find(|n| n.kind() == K::TOKEN_TREE);
        let name = lone_name(ast::MacroCall::cast(call.clone()).and_then(|c| c.path()));
        let (Some(tree), Some(name)) = (tree, name) else {
            return false;
        };
        let text = tree.text().to_string();
        if !(here.module || here.template)
            || self.macro_depth >= MAX_MACRO_DEPTH
            || !(text.starts_with('{') && text.ends_with('}') && text.len() >= 2)
        {
            return false;
        }
        let parse = SourceFile::parse(&text[1..text.len() - 1], EDITION);
        let root = parse.tree().syntax().clone();
        if !parse.errors().is_empty() || root.children().next().is_none() {
            return false;
        }
        // If the macro does not give the items back, it may still declare these.
        self.macro_mods(call);
        let scope = self.out.scopes.len() as u32;
        self.out.scopes.push(Scope {
            parent: self.scope(),
            module: false,
            macros: false,
            path_attr: false,
            template: true,
        });
        let template = Template {
            host: self.out.module_of(self.scope()),
            scope,
            name: self.sym(&name),
        };
        self.out.templates.push(template);
        let start: u32 = tree.text_range().start().into();
        let shift = self.shift;
        self.shift += i64::from(start) + 1;
        self.macro_depth += 1;
        self.scopes.push(scope);
        self.walk(&root);
        self.scopes.pop();
        self.macro_depth -= 1;
        self.shift = shift;
        true
    }

    /// Reads the arguments of a macro that is not a standard one as expressions, each under
    /// a [`Guard`]: the resolver takes its sites only if the macro's rules allow it.
    fn guarded_args(&mut self, path: &ast::Path, args: &SyntaxNode, items: bool, standard: bool) {
        let mut segs = Vec::new();
        let flags = self.segments(path, &mut segs);
        if flags & OPAQUE != 0 || segs.is_empty() {
            return;
        }
        let name = self.store(segs, flags, false);
        let guard = |arg: usize, count: usize| Guard {
            sites: Run::default(),
            name,
            arg: arg as u32,
            count: count as u32,
            parent: NONE,
            items,
            standard,
        };
        if standard {
            return self.guarded(guard(0, 0), args);
        }
        let args: Vec<SyntaxNode> = args.children().collect();
        for (i, arg) in args.iter().enumerate() {
            self.guarded(guard(i, args.len()), arg);
        }
    }

    /// Reads `node` under the guard `g`.
    fn guarded(&mut self, mut g: Guard, node: &SyntaxNode) {
        let (outer, env) = (self.guard, self.env.len());
        let at = self.out.guards.len();
        g.sites.start = self.out.sites.len() as u32;
        g.parent = outer;
        self.out.guards.push(g);
        self.guard = at as u32;
        self.walk(node);
        self.env.truncate(env);
        let len = self.out.sites.len() as u32 - self.out.guards[at].sites.start;
        match len {
            // No site: no guard, and none inside it.
            0 => self.out.guards.truncate(at),
            _ => self.out.guards[at].sites.len = len,
        }
        self.guard = outer;
    }

    /// The rules of a `macro_rules!`: for each, what it does with the arguments of a call.
    fn macro_rules(&mut self, def: u32, node: &SyntaxNode) {
        use SyntaxKind as K;
        let Some(body) = node.children().find(|n| n.kind() == K::TOKEN_TREE) else {
            return;
        };
        // A rule is a matcher, `=>` and a transcriber: the groups of the body, in pairs.
        let groups: Vec<SyntaxNode> = body
            .children()
            .filter(|n| n.kind() == K::TOKEN_TREE)
            .collect();
        for rule in groups.chunks(2) {
            let (matcher, transcriber) = match rule {
                [m, t] => (tokens_in(m), tokens_in(t)),
                _ => continue,
            };
            let start = self.out.rule_args.len() as u32;
            let rest = match matcher_args(&matcher) {
                _ if gives_items(&matcher, &transcriber) => Rest::Items,
                Some((args, rest)) => {
                    let beside = shadow(&transcriber) == Shadow::Items;
                    let kind = |arg: &Fragment| match (
                        arg.expr && written_in_place(&transcriber, &arg.name),
                        beside,
                    ) {
                        (true, false) => ArgKind::Expr,
                        (true, true) => ArgKind::Beside,
                        (false, _) => ArgKind::Other,
                    };
                    self.out.rule_args.extend(args.iter().map(kind));
                    match rest {
                        Some(arg) => Rest::Any(kind(&arg)),
                        None => Rest::End,
                    }
                }
                None => Rest::Opaque,
            };
            let args = Run {
                start,
                len: self.out.rule_args.len() as u32 - start,
            };
            let start = self.out.rule_names.len() as u32;
            for name in declared(&transcriber) {
                let sym = name.map_or(NONE, |n| self.sym(n));
                self.out.rule_names.push(sym);
            }
            let names = Run {
                start,
                len: self.out.rule_names.len() as u32 - start,
            };
            self.out.macro_rules.push(MacroRule {
                def,
                args,
                rest,
                names,
            });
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
                            ty: NONE,
                        });
                        self.out.mods.push(ModDecl {
                            def,
                            path: NONE,
                            opaque,
                            cfg: false,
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

    /// Adds a [`Mark`] for `node`, outside the arguments of macro calls only: those are read
    /// apart from the file's text.
    fn mark(&mut self, kind: MarkKind, item: u32, node: &SyntaxNode) {
        if !self.marks || self.shift != 0 || self.guard != NONE {
            return;
        }
        let range = node.text_range();
        self.out.marks.push(Mark {
            kind,
            scope: self.scope(),
            item,
            start: range.start().into(),
            end: range.end().into(),
        });
    }

    fn frame(&mut self, node: &SyntaxNode) -> &mut Frame {
        if self.frames.last().is_none_or(|f| f.node != *node) {
            self.frames.push(Frame {
                node: node.clone(),
                scope: false,
                owner: false,
                def: false,
                bound: self.bound.len(),
                env: self.env.len(),
                floor: self.floor,
                call: NONE,
                module: NONE,
            });
        }
        self.frames.last_mut().expect("pushed")
    }

    fn leave(&mut self, node: &SyntaxNode) {
        use SyntaxKind as K;
        // A `let` binds its names for what follows it.
        match node.kind() {
            K::LET_STMT => self.bind(ast::LetStmt::cast(node.clone()).and_then(|l| l.pat())),
            K::LET_EXPR => self.bind(ast::LetExpr::cast(node.clone()).and_then(|l| l.pat())),
            K::MACRO_CALL if statement(node) => self.bind_tokens(node),
            _ => {}
        }
        if self.frames.last().is_none_or(|f| f.node != *node) {
            return;
        }
        let f = self.frames.pop().expect("checked");
        if f.call != NONE {
            self.receiver(node, f.call);
        }
        if f.scope {
            self.scopes.pop();
        }
        if f.module != NONE {
            self.mark(MarkKind::Mod(macro_use(node)), f.module, node);
        }
        if f.owner {
            self.owners.pop();
        }
        if f.def {
            self.defs.pop();
        }
        self.bound.truncate(f.bound);
        self.env.truncate(f.env);
        self.floor = f.floor;
        // The bindings of `if let` are in scope in its first block only.
        let parent = node.parent().and_then(ast::IfExpr::cast);
        if let (Some(parent), Some(outer)) = (parent, self.frames.last())
            && parent.then_branch().is_some_and(|b| b.syntax() == node)
            && outer.node == *parent.syntax()
        {
            self.env.truncate(outer.env);
        }
    }

    /// Puts the names that a pattern binds in scope.
    fn bind(&mut self, pat: Option<ast::Pat>) {
        let Some(pat) = pat else { return };
        let (scope, shift, limit) = (self.scope(), self.shift, self.env.len());
        for p in pat.syntax().descendants().filter_map(ast::IdentPat::cast) {
            if let Some(name) = p.name() {
                self.env.push(Binding {
                    name: unraw(name.text()).to_string(),
                    source: Source::Pat(p),
                    scope,
                    shift,
                    limit,
                    expr: None,
                });
            }
        }
    }

    /// Puts the names that a macro statement may bind in scope: an argument that is a name
    /// alone (`pin!(x)` binds `x` again), the left side of an argument `pattern = value`, or
    /// every name of arguments that are not expressions. A standard macro binds none.
    fn bind_tokens(&mut self, call: &SyntaxNode) {
        use SyntaxKind as K;
        let standard = ast::MacroCall::cast(call.clone())
            .and_then(|c| c.path()?.segment()?.name_ref())
            .is_some_and(|n| EXPR_MACROS.contains(&n.text()));
        let Some(tree) = call.children().find(|n| n.kind() == K::TOKEN_TREE) else {
            return;
        };
        if standard {
            return;
        }
        let idents = |node: &SyntaxNode| -> Vec<String> {
            let tokens = node
                .descendants_with_tokens()
                .filter_map(|t| t.into_token());
            let idents = tokens.filter(|t| t.kind() == K::IDENT);
            idents.map(|t| unraw(t.text()).to_string()).collect()
        };
        let text = tree.text().to_string();
        let inner = text.get(1..text.len().saturating_sub(1)).unwrap_or("");
        let parse = SourceFile::parse(&format!("{ARGS_PREFIX}{inner});}}"), EDITION);
        let args = parse
            .tree()
            .syntax()
            .descendants()
            .find(|n| n.kind() == K::ARG_LIST);
        let names: Vec<String> = match args.filter(|_| parse.errors().is_empty()) {
            Some(args) => args
                .children()
                .flat_map(|arg| match arg.kind() {
                    K::PATH_EXPR => {
                        let path = ast::PathExpr::cast(arg).and_then(|p| p.path());
                        lone_name(path).into_iter().collect()
                    }
                    K::BIN_EXPR if arg.children_with_tokens().any(|t| t.kind() == K::EQ) => {
                        arg.first_child().map_or_else(Vec::new, |lhs| idents(&lhs))
                    }
                    _ => Vec::new(),
                })
                .collect(),
            None => idents(&tree),
        };
        let (scope, shift, limit) = (self.scope(), self.shift, self.env.len());
        for name in names {
            self.env.push(Binding {
                name,
                source: Source::Macro,
                scope,
                shift,
                limit,
                expr: None,
            });
        }
    }

    /// The innermost binding of `name` among the first `limit` in scope.
    fn bound_at(&self, name: &str, limit: usize) -> Option<usize> {
        (self.floor..limit)
            .rev()
            .find(|&i| self.env[i].name == name)
    }

    fn push_scope(&mut self, node: &SyntaxNode, module: bool, path_attr: bool) -> u32 {
        let scope = self.out.scopes.len() as u32;
        self.out.scopes.push(Scope {
            parent: self.scope(),
            module,
            macros: false,
            path_attr,
            template: false,
        });
        self.scopes.push(scope);
        self.frame(node).scope = true;
        scope
    }

    /// Adds a definition named by `name`, in the current scope or owner. Returns its
    /// provisional index.
    fn def(&mut self, kind: Kind, name: Option<SyntaxNode>, node: &SyntaxNode, owned: bool) -> u32 {
        match &name {
            Some(n) => self.def_named(kind, &n.text().to_string(), n, node, owned),
            None => self.def_named(kind, "_", node, node, owned),
        }
    }

    /// As [`Extract::def`], with the name as text and the node that gives its place.
    fn def_named(
        &mut self,
        kind: Kind,
        text: &str,
        at: &SyntaxNode,
        node: &SyntaxNode,
        owned: bool,
    ) -> u32 {
        let seg = self.seg(text, at);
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
            ty: NONE,
        });
        self.out.defs.len() as u32 - 1
    }

    /// Makes `def` the owner of the sites below `node`, and its generic parameters bound.
    fn open(&mut self, node: &SyntaxNode, def: u32) {
        self.defs.push(def);
        self.frame(node).def = true;
        self.bind_generics(node, true);
    }

    /// Binds the generic parameters of a node. With `bounds`, a parameter carries the traits
    /// of its bounds and of the node's `where` clause.
    fn bind_generics(&mut self, node: &SyntaxNode, bounds: bool) {
        let from = self.frame(node).bound;
        let Some(it) = ast::AnyHasGenericParams::cast(node.clone()) else {
            return;
        };
        let params: Vec<ast::GenericParam> = it
            .generic_param_list()
            .map_or_else(Vec::new, |l| l.generic_params().collect());
        let mut inline = Vec::new();
        for p in params {
            let (name, list) = match p {
                ast::GenericParam::TypeParam(p) => (p.name(), p.type_bound_list()),
                ast::GenericParam::ConstParam(p) => (p.name(), None),
                ast::GenericParam::LifetimeParam(_) => (None, None),
            };
            if let Some(n) = name {
                self.bound.push(Generic {
                    name: unraw(n.text()).to_string(),
                    ty: NONE,
                });
                inline.push((self.bound.len() - 1, list));
            }
        }
        if !bounds {
            return;
        }
        // Every name is bound before a bound is read: a bound can name another parameter.
        for (i, list) in inline {
            let kids = self.bounds(list);
            self.bound[i].ty = self.traits(TyKind::Param, kids);
        }
        let predicates = it.where_clause().into_iter().flat_map(|w| w.predicates());
        for pred in predicates {
            let name = match pred.ty() {
                Some(ast::Type::PathType(p)) => lone_name(p.path()),
                _ => None,
            };
            let Some(i) = name.and_then(|n| self.bound.iter().rposition(|g| g.name == n)) else {
                continue;
            };
            let mut kids = match self.bound[i].ty {
                NONE => Vec::new(),
                ty => self.out.kids(&self.out.types[ty as usize]).to_vec(),
            };
            kids.extend(self.bounds(pred.type_bound_list()));
            let ty = self.traits(TyKind::Param, kids);
            if i >= from {
                self.bound[i].ty = ty;
            } else {
                // A parameter of an outer item: the bound holds inside this one only.
                let name = self.bound[i].name.clone();
                self.bound.push(Generic { name, ty });
            }
        }
    }

    /// The rows of the traits in a list of bounds.
    fn bounds(&mut self, list: Option<ast::TypeBoundList>) -> Vec<u32> {
        let bounds = list.into_iter().flat_map(|l| l.bounds());
        let traits: Vec<ast::Type> = bounds
            .filter(|b| b.question_mark_token().is_none())
            .filter_map(|b| b.ty())
            .filter(|t| matches!(t, ast::Type::PathType(_)))
            .collect();
        traits.into_iter().map(|t| self.ty(Some(t))).collect()
    }

    /// The [`TyKind::Traits`] row of a trait's supertraits: its bounds and those of `Self` in
    /// its `where` clause.
    fn supertraits(&mut self, t: &ast::Trait) -> u32 {
        let mut kids = self.bounds(t.type_bound_list());
        for pred in t.where_clause().into_iter().flat_map(|w| w.predicates()) {
            if matches!(pred.ty(), Some(ast::Type::PathType(p)) if p.syntax().text() == "Self") {
                kids.extend(self.bounds(pred.type_bound_list()));
            }
        }
        self.traits(TyKind::Traits, kids)
    }

    fn traits(&mut self, kind: TyKind, kids: Vec<u32>) -> u32 {
        if kids.is_empty() {
            return NONE;
        }
        self.ty_row(kind, PathRef::default(), &kids)
    }

    fn ty_row(&mut self, kind: TyKind, path: PathRef, kids: &[u32]) -> u32 {
        let run = Run {
            start: self.out.ty_kids.len() as u32,
            len: kids.len() as u32,
        };
        self.out.ty_kids.extend_from_slice(kids);
        self.out.types.push(Ty {
            kind,
            path,
            kids: run,
        });
        self.out.types.len() as u32 - 1
    }

    /// The row of a type as written, or [`NONE`] for a type that has none.
    fn ty(&mut self, ty: Option<ast::Type>) -> u32 {
        let one = |x: &mut Extract, kind, inner: Option<ast::Type>| match x.ty(inner) {
            NONE => NONE,
            kid => x.ty_row(kind, PathRef::default(), &[kid]),
        };
        match ty {
            Some(ast::Type::ParenType(p)) => self.ty(p.ty()),
            Some(ast::Type::RefType(r)) => one(self, TyKind::Ref, r.ty()),
            Some(ast::Type::PtrType(r)) => one(self, TyKind::Ptr, r.ty()),
            Some(ast::Type::SliceType(s)) => one(self, TyKind::Seq, s.ty()),
            Some(ast::Type::ArrayType(a)) => one(self, TyKind::Seq, a.ty()),
            Some(ast::Type::DynTraitType(d)) => {
                let kids = self.bounds(d.type_bound_list());
                self.traits(TyKind::Traits, kids)
            }
            Some(ast::Type::ImplTraitType(d)) => {
                let kids = self.bounds(d.type_bound_list());
                self.traits(TyKind::Traits, kids)
            }
            Some(ast::Type::PathType(p)) => {
                let bounded = lone_name(p.path())
                    .and_then(|n| self.bound.iter().rfind(|g| g.name == n))
                    .map(|g| g.ty);
                if let Some(ty) = bounded.filter(|&ty| ty != NONE) {
                    return ty;
                }
                let args = p
                    .path()
                    .and_then(|p| p.segment())
                    .and_then(|s| s.generic_arg_list());
                let args: Vec<ast::GenericArg> =
                    args.map_or_else(Vec::new, |l| l.generic_args().collect());
                let mut kids = Vec::new();
                for arg in args {
                    match arg {
                        ast::GenericArg::TypeArg(t) => kids.push(self.ty(t.ty())),
                        ast::GenericArg::ConstArg(_) => kids.push(NONE),
                        _ => {}
                    }
                }
                let path = self.path_of(p.path(), false, false);
                self.ty_row(TyKind::Path, path, &kids)
            }
            _ => NONE,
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
            self_bounds: NONE,
            by_ref: false,
            narrow: false,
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
                    | SyntaxKind::TUPLE_FIELD_LIST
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
                let inline = node.children().any(|n| n.kind() == K::ITEM_LIST);
                if !inline && self.out.scopes[self.scope() as usize].template {
                    // Declared where the call is, by `macro_mods`.
                    return Descend::No;
                }
                let def = self.def(Kind::Mod, Some(name), node, false);
                // Two path attributes, as under two `cfg_attr`s, put the file in two places.
                let mut paths = attrs(node).filter_map(|a| path_attr(&a));
                let first = paths.next();
                let path = match paths.next() {
                    Some(_) => Some(PathAttr::Opaque),
                    None => first,
                };
                if inline {
                    let scope = self.push_scope(node, true, path.is_some());
                    self.out.defs[def as usize].link = scope;
                    self.frame(node).module = def;
                } else {
                    self.mark(MarkKind::Mod(macro_use(node)), def, node);
                    let (path, opaque, cfg) = match path {
                        Some(PathAttr::Plain(p)) => (self.sym_exact(&p), false, false),
                        Some(PathAttr::Cfg(p)) => (self.sym_exact(&p), false, true),
                        Some(PathAttr::Opaque) => (NONE, true, false),
                        None => (NONE, false, false),
                    };
                    self.out.mods.push(ModDecl {
                        def,
                        path,
                        opaque,
                        cfg,
                    });
                }
            }
            K::FN | K::CONST | K::STATIC => {
                let kind = match node.kind() {
                    K::FN => Kind::Fn,
                    K::CONST => Kind::Const,
                    _ => Kind::Static,
                };
                let def = self.def(kind, name(), node, self.owned(node));
                self.open(node, def);
                // The bindings of the item around are not in scope in this one.
                self.floor = self.env.len();
                let ty = match ast::Fn::cast(node.clone()) {
                    Some(f) => {
                        let params = f.param_list();
                        let receiver = params.as_ref().and_then(|p| p.self_param());
                        let flags = &mut self.out.defs[def as usize].flags;
                        *flags |= if receiver.is_some() { METHOD } else { 0 };
                        *flags |= receiver.as_ref().map_or(0, self_bits);
                        *flags |= if f.async_token().is_some() { ASYNC } else { 0 };
                        if let Some(ty) = receiver.and_then(|r| r.ty()) {
                            self.env.push(Binding {
                                name: "self".to_string(),
                                source: Source::SelfParam(ty),
                                scope: self.scope(),
                                shift: self.shift,
                                limit: self.env.len(),
                                expr: None,
                            });
                        }
                        for p in params.into_iter().flat_map(|p| p.params()) {
                            self.bind(p.pat());
                        }
                        f.ret_type().and_then(|r| r.ty())
                    }
                    None => node.children().find_map(ast::Type::cast),
                };
                self.out.defs[def as usize].ty = self.ty(ty);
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
                if let Some(t) = ast::Trait::cast(node.clone()) {
                    self.out.defs[def as usize].ty = self.supertraits(&t);
                }
                let owner = self.owner(owner, def, node);
                self.out.defs[def as usize].link = self.out.owners.len() as u32;
                self.open_owner(node, owner);
            }
            K::VARIANT => {
                if let Some(name) = name().filter(|_| self.owned(node)) {
                    let def = self.def(Kind::Variant, Some(name), node, true);
                    let record = node.children().any(|n| n.kind() == K::RECORD_FIELD_LIST);
                    self.out.defs[def as usize].flags |= if record { 0 } else { CTOR };
                    // The type of the one field of `Variant(Type)`: what its pattern binds.
                    let fields = node.children().find(|n| n.kind() == K::TUPLE_FIELD_LIST);
                    let mut fields = fields.into_iter().flat_map(|l| l.children());
                    let fields = fields.by_ref().filter_map(ast::TupleField::cast);
                    let fields: Vec<ast::TupleField> = fields.take(2).collect();
                    if let [field] = fields.as_slice() {
                        self.out.defs[def as usize].ty = self.ty(field.ty());
                    }
                }
            }
            K::RECORD_FIELD => {
                if let Some(name) = name().filter(|_| self.owned(node)) {
                    let def = self.def(Kind::Field, Some(name), node, true);
                    let ty = ast::RecordField::cast(node.clone()).and_then(|f| f.ty());
                    self.out.defs[def as usize].ty = self.ty(ty);
                }
            }
            // A field of a tuple struct is named by its place: `0`, `1`.
            K::TUPLE_FIELD if self.owned(node) => {
                let place = node.siblings(Direction::Prev).skip(1);
                let place = place.filter(|n| n.kind() == K::TUPLE_FIELD).count();
                let def = self.def_named(Kind::Field, &place.to_string(), node, node, true);
                let ty = ast::TupleField::cast(node.clone()).and_then(|f| f.ty());
                self.out.defs[def as usize].ty = self.ty(ty);
            }
            K::TYPE_ALIAS => {
                let Some(name) = name() else {
                    return Descend::No;
                };
                let def = self.def(Kind::Type, Some(name), node, self.owned(node));
                self.defs.push(def);
                self.frame(node).def = true;
                let from = self.bound.len();
                // The parameters stay names: a use of the alias gives their types.
                self.bind_generics(node, false);
                let params: Vec<Seg> = (from..self.bound.len())
                    .map(|i| {
                        let name = self.bound[i].name.clone();
                        self.seg(&name, node)
                    })
                    .collect();
                let ty = ast::TypeAlias::cast(node.clone()).and_then(|t| t.ty());
                let target = self.ty(ty);
                self.out.defs[def as usize].ty = match (params.is_empty(), target) {
                    (true, _) | (_, NONE) => target,
                    (false, _) => {
                        let params = self.store(params, 0, false);
                        self.ty_row(TyKind::Lambda, params, &[target])
                    }
                };
            }
            K::IMPL => {
                self.bind_generics(node, true);
                let mut owner = self.owner(OwnerKind::Impl, NONE, node);
                if let Some(it) = ast::Impl::cast(node.clone()) {
                    owner.has_trait = it.for_token().is_some();
                    owner.by_ref = matches!(it.self_ty(), Some(ast::Type::RefType(_)));
                    owner.narrow = self.narrow(it.self_ty());
                    owner.self_path = self.type_path(it.self_ty());
                    let param = match bare(it.self_ty()) {
                        Some(ast::Type::PathType(p)) => lone_name(p.path()),
                        _ => None,
                    };
                    owner.self_bounds = param
                        .and_then(|n| self.bound.iter().rfind(|g| g.name == n))
                        .map_or(NONE, |g| g.ty);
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
                    let def = self.def(kind, Some(name), node, false);
                    if kind == Kind::MacroRules {
                        self.macro_rules(def, node);
                        self.mark(MarkKind::Rules, def, node);
                    }
                }
                self.macro_fns(node);
                return Descend::No;
            }
            K::MACRO_CALL => {
                let in_items = node.parent().is_some_and(|p| {
                    matches!(
                        p.kind(),
                        K::SOURCE_FILE | K::ITEM_LIST | K::MACRO_ITEMS | K::EXTERN_ITEM_LIST
                    )
                });
                if let Some((kind, name)) = lone_call(node).filter(|_| self.marks) {
                    let name = self.sym(&name);
                    self.mark(MarkKind::Call(kind), name, node);
                }
                if in_items {
                    if self.template(node) {
                        return Descend::No;
                    }
                    let scope = self.scope() as usize;
                    self.out.scopes[scope].macros = true;
                    self.macro_mods(node);
                } else if statement(node) {
                    let name = ast::MacroCall::cast(node.clone())
                        .and_then(|c| c.path()?.segment()?.name_ref());
                    if let Some(name) = name {
                        let call = BlockCall {
                            scope: self.scope(),
                            name: self.sym(unraw(name.text())),
                        };
                        self.out.block_calls.push(call);
                    }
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
                self.frame(node);
                let list = node.children().find(|n| n.kind() == K::STMT_LIST);
                let (items, macros, calls) =
                    list.map_or((false, false, false), |l| block_items(&l));
                if items || macros || calls {
                    let scope = self.push_scope(node, false, false);
                    self.out.scopes[scope as usize].macros = macros;
                }
                // The pattern of a `for` is in scope in its body, not in what it iterates.
                if let Some(parent) = node.parent().and_then(ast::ForExpr::cast) {
                    self.bind(parent.pat());
                }
            }
            K::MATCH_ARM => {
                self.frame(node);
                self.bind(ast::MatchArm::cast(node.clone()).and_then(|a| a.pat()));
            }
            K::CLOSURE_EXPR => {
                self.frame(node);
                let params = ast::ClosureExpr::cast(node.clone()).and_then(|c| c.param_list());
                for p in params.into_iter().flat_map(|p| p.params()) {
                    self.bind(p.pat());
                }
            }
            // The bindings of a `let` in a condition end with the expression.
            K::IF_EXPR | K::WHILE_EXPR => {
                self.frame(node);
            }
            K::PATH if node.parent().is_none_or(|p| p.kind() != K::PATH) => self.path_site(node),
            K::METHOD_CALL_EXPR => {
                if let Some(name) =
                    ast::MethodCallExpr::cast(node.clone()).and_then(|c| c.name_ref())
                {
                    let seg = self.seg(name.text(), name.syntax());
                    let path = self.store(vec![seg], 0, true);
                    self.site(SiteKind::Method, path, Recv::Other);
                    self.frame(node).call = self.out.sites.len() as u32 - 1;
                }
            }
            K::BIN_EXPR | K::PREFIX_EXPR => {
                let mut tokens = node.children_with_tokens().filter_map(|e| e.into_token());
                let op = tokens.find_map(|t| Some((operator(t.kind(), node.kind())?, t)));
                if let Some((name, token)) = op {
                    let (line, col) = self.pos(token.text_range().start().into());
                    let name = self.sym(name);
                    let path = self.store(vec![Seg { name, line, col }], 0, true);
                    self.site(SiteKind::Method, path, Recv::Operator);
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
            let local = value && segs.len() == 1 && self.bound_at(head, self.env.len()).is_some();
            if local || self.bound.iter().any(|b| b.name == head) {
                flags |= HEAD_BOUND;
            }
        }
        self.store(segs, flags, site)
    }

    /// The path of the self type of an impl, references and parentheses aside. Empty if the
    /// type is not a path or one trait.
    fn type_path(&mut self, ty: Option<ast::Type>) -> PathRef {
        let ty = bare(ty);
        let bound = |list: Option<ast::TypeBoundList>| {
            let mut bounds = list?.bounds();
            match (bounds.next()?.ty()?, bounds.next()) {
                (ast::Type::PathType(p), None) => p.path(),
                _ => None,
            }
        };
        match ty {
            Some(ast::Type::PathType(p)) => self.path_of(p.path(), false, false),
            Some(ast::Type::DynTraitType(d)) => {
                self.path_of(bound(d.type_bound_list()), false, false)
            }
            _ => PathRef::default(),
        }
    }

    /// Whether the self type of an impl has an argument that is not a generic parameter of
    /// its own: the impl is for some arguments of the type only.
    fn narrow(&self, ty: Option<ast::Type>) -> bool {
        let Some(ast::Type::PathType(p)) = bare(ty) else {
            return false;
        };
        let args = p
            .path()
            .and_then(|p| p.segment())
            .and_then(|s| s.generic_arg_list());
        let mut seen = Vec::new();
        for arg in args.into_iter().flat_map(|l| l.generic_args()) {
            let name = match arg {
                ast::GenericArg::LifetimeArg(_) => continue,
                ast::GenericArg::TypeArg(t) => match t.ty() {
                    Some(ast::Type::PathType(p)) => lone_name(p.path()),
                    _ => None,
                },
                ast::GenericArg::ConstArg(c) => Some(c.syntax().text().to_string()),
                _ => None,
            };
            let own = name
                .as_ref()
                .is_some_and(|n| self.bound.iter().any(|b| b.name == *n) && !seen.contains(n));
            if !own {
                return true;
            }
            seen.extend(name);
        }
        false
    }

    fn site(&mut self, kind: SiteKind, path: PathRef, recv: Recv) {
        self.out.sites.push(Site {
            owner: self.defs.last().copied().unwrap_or(NONE),
            scope: self.scope(),
            within: self.owners.last().copied().unwrap_or(NONE),
            kind,
            path,
            recv,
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
        if lone_keyword(&path) {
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
            self.site(kind, path, Recv::Other);
            let at = offset(node.text_range().start(), self.shift);
            self.path_sites.push((at, self.out.sites.len() as u32 - 1));
        }
    }

    /// Reads the receiver of a method call when the walk leaves the call: the sites of the
    /// receiver are listed by then.
    fn receiver(&mut self, node: &SyntaxNode, site: u32) {
        let cx = Cx {
            shift: self.shift,
            scope: self.scope(),
            limit: self.env.len(),
            depth: 0,
        };
        let receiver = ast::MethodCallExpr::cast(node.clone()).and_then(|c| c.receiver());
        let expr = self.expr_of(receiver, cx);
        if expr != NONE {
            self.out.sites[site as usize].recv = Recv::Expr(expr);
        }
        let at = offset(node.text_range().end(), self.shift);
        self.method_sites.push((at, site));
    }

    /// The site of the path that starts at `node`, or of the method call that ends with it.
    fn site_at(&self, node: &SyntaxNode, cx: Cx) -> u32 {
        let (sites, at) = match node.kind() {
            SyntaxKind::METHOD_CALL_EXPR => (&self.method_sites, node.text_range().end()),
            _ => (&self.path_sites, node.text_range().start()),
        };
        let at = offset(at, cx.shift);
        match sites.binary_search_by_key(&at, |s| s.0) {
            Ok(i) => sites[i].1,
            Err(_) => NONE,
        }
    }

    /// The row of an [`Expr`], or [`NONE`] if a row that it needs is missing.
    fn expr(&mut self, kind: ExprKind, a: u32, b: u32) -> u32 {
        let (first, _) = kind.slots();
        if first != Slot::Unused && a == NONE {
            return NONE;
        }
        let row = Expr { kind, a, b };
        let next = self.out.exprs.len() as u32;
        let at = *self.shared.entry(row).or_insert(next);
        if at == next {
            self.out.exprs.push(row);
        }
        at
    }

    /// The value of an expression, as far as the syntax gives its type.
    fn expr_of(&mut self, e: Option<ast::Expr>, cx: Cx) -> u32 {
        let Some(e) = e else { return NONE };
        if cx.depth > MAX_EXPR_DEPTH {
            return NONE;
        }
        let cx = Cx {
            depth: cx.depth + 1,
            ..cx
        };
        match e {
            ast::Expr::ParenExpr(p) => self.expr_of(p.expr(), cx),
            ast::Expr::RefExpr(r) => {
                let a = self.expr_of(r.expr(), cx);
                self.expr(ExprKind::Ref, a, NONE)
            }
            ast::Expr::PrefixExpr(p) if p.op_kind() == Some(ast::UnaryOp::Deref) => {
                let a = self.expr_of(p.expr(), cx);
                self.expr(ExprKind::Deref, a, NONE)
            }
            ast::Expr::TryExpr(t) => {
                let a = self.expr_of(t.expr(), cx);
                self.expr(ExprKind::Try, a, NONE)
            }
            ast::Expr::AwaitExpr(w) => {
                let a = self.expr_of(w.expr(), cx);
                self.expr(ExprKind::Await, a, NONE)
            }
            ast::Expr::CastExpr(c) => {
                let ty = self.ty(c.ty());
                self.expr(ExprKind::Typed, ty, cx.scope)
            }
            ast::Expr::FieldExpr(f) => {
                let a = self.expr_of(f.expr(), cx);
                match f.name_ref() {
                    Some(n) => {
                        let name = self.sym(n.text());
                        self.expr(ExprKind::Field, a, name)
                    }
                    None => NONE,
                }
            }
            // `list[i]` is an element; `list[a..b]` is not, however the range is written.
            ast::Expr::IndexExpr(i) if self.is_number(i.index(), cx) => {
                let a = self.expr_of(i.base(), cx);
                self.expr(ExprKind::Elem, a, NONE)
            }
            ast::Expr::Literal(_) => self.expr(ExprKind::Literal, NONE, NONE),
            ast::Expr::PathExpr(p) => {
                let Some(path) = p.path() else { return NONE };
                let name = match path.segment().and_then(|s| s.kind()) {
                    Some(ast::PathSegmentKind::SelfKw) if path.qualifier().is_none() => {
                        Some("self".to_string())
                    }
                    _ => lone_name(Some(path.clone())),
                };
                match name.as_deref().map(|n| (n, self.bound_at(n, cx.limit))) {
                    Some((_, Some(i))) => self.binding(i, cx.depth),
                    Some(("self", None)) => {
                        // `&self` and `&mut self` are references; closures take the `self` of
                        // their function.
                        let by_ref = (p.syntax().ancestors())
                            .find_map(ast::Fn::cast)
                            .and_then(|f| f.param_list()?.self_param())
                            .is_some_and(|s| s.amp_token().is_some());
                        self.expr(ExprKind::SelfValue, u32::from(by_ref), NONE)
                    }
                    _ => {
                        let at = self.site_at(path.syntax(), cx);
                        self.expr(ExprKind::Path, at, NONE)
                    }
                }
            }
            ast::Expr::CallExpr(c) => {
                let Some(ast::Expr::PathExpr(callee)) = c.expr() else {
                    return NONE;
                };
                let Some(path) = callee.path() else {
                    return NONE;
                };
                if lone_keyword(&path) {
                    return self.expr(ExprKind::SelfType, NONE, NONE);
                }
                let at = self.site_at(path.syntax(), cx);
                // The argument, where the call may wrap its type: `Some(x)`, `Box::new(x)`.
                let wraps = path
                    .segment()
                    .and_then(|s| s.name_ref())
                    .is_some_and(|n| matches!(n.text(), "Some" | "Ok" | "new" | "pin"));
                let mut args = c.arg_list().into_iter().flat_map(|l| l.args());
                let arg = match (wraps && at != NONE, args.next(), args.next()) {
                    (true, Some(arg), None) => self.expr_of(Some(arg), cx),
                    _ => NONE,
                };
                self.expr(ExprKind::Call, at, arg)
            }
            ast::Expr::MethodCallExpr(m) => {
                let at = self.site_at(m.syntax(), cx);
                self.expr(ExprKind::Method, at, NONE)
            }
            ast::Expr::RecordExpr(r) => match r.path() {
                Some(p) if lone_keyword(&p) => self.expr(ExprKind::SelfType, NONE, NONE),
                Some(p) => {
                    let at = self.site_at(p.syntax(), cx);
                    self.expr(ExprKind::Record, at, NONE)
                }
                None => NONE,
            },
            // A block that is only its last expression binds no name.
            ast::Expr::BlockExpr(b)
                if b.statements().next().is_none()
                    && b.label().is_none()
                    && b.async_token().is_none()
                    && b.const_token().is_none()
                    && b.try_block_modifier().is_none() =>
            {
                self.expr_of(b.tail_expr(), cx)
            }
            _ => NONE,
        }
    }

    /// Whether an expression is a number for certain: a literal, a cast, arithmetic, or a
    /// binding of one, of a `usize`, or of the items of a range. Only a number or a range
    /// indexes a list.
    fn is_number(&self, e: Option<ast::Expr>, cx: Cx) -> bool {
        let Some(e) = e.filter(|_| cx.depth <= MAX_EXPR_DEPTH) else {
            return false;
        };
        let cx = Cx {
            depth: cx.depth + 1,
            ..cx
        };
        match e {
            ast::Expr::ParenExpr(p) => self.is_number(p.expr(), cx),
            ast::Expr::Literal(l) => matches!(l.kind(), ast::LiteralKind::IntNumber(_)),
            ast::Expr::CastExpr(_) => true,
            ast::Expr::BinExpr(b) => matches!(b.op_kind(), Some(ast::BinaryOp::ArithOp(_))),
            ast::Expr::PathExpr(p) => {
                let bound = lone_name(p.path()).and_then(|n| self.bound_at(&n, cx.limit));
                let Some(b) = bound.map(|i| &self.env[i]) else {
                    return false;
                };
                let Source::Pat(pat) = &b.source else {
                    return false;
                };
                let at = Cx {
                    shift: b.shift,
                    scope: b.scope,
                    limit: b.limit,
                    depth: cx.depth,
                };
                let usize = |ty: Option<ast::Type>| ty.map(|t| t.syntax().text() == "usize");
                let parent = pat.syntax().parent();
                match parent.as_ref().map(|p| p.kind()) {
                    Some(SyntaxKind::PARAM) => {
                        let it = parent.and_then(ast::Param::cast);
                        usize(it.and_then(|p| p.ty())) == Some(true)
                    }
                    Some(SyntaxKind::LET_STMT) => {
                        let it = parent.and_then(ast::LetStmt::cast).expect("kind");
                        usize(it.ty()).unwrap_or_else(|| self.is_number(it.initializer(), at))
                    }
                    Some(SyntaxKind::FOR_EXPR) => {
                        let it = parent.and_then(ast::ForExpr::cast);
                        matches!(it.and_then(|f| f.iterable()), Some(ast::Expr::RangeExpr(_)))
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// The value of a binding in scope.
    fn binding(&mut self, i: usize, depth: u32) -> u32 {
        if let Some(e) = self.env[i].expr {
            return e;
        }
        let b = &self.env[i];
        let cx = Cx {
            shift: b.shift,
            scope: b.scope,
            limit: b.limit,
            depth,
        };
        let e = match b.source.clone() {
            Source::Pat(p) => self.pat_value(p.syntax(), cx),
            Source::SelfParam(ty) => {
                let ty = self.ty(Some(ty));
                self.expr(ExprKind::Typed, ty, cx.scope)
            }
            Source::Macro => NONE,
        };
        self.env[i].expr = Some(e);
        e
    }

    /// The value that a pattern matches.
    fn pat_value(&mut self, pat: &SyntaxNode, cx: Cx) -> u32 {
        use SyntaxKind as K;
        let Some(parent) = pat.parent() else {
            return NONE;
        };
        if cx.depth > MAX_EXPR_DEPTH {
            return NONE;
        }
        let cx = Cx {
            depth: cx.depth + 1,
            ..cx
        };
        // A declared type, or else the value that is bound.
        let declared = |x: &mut Extract, ty: Option<ast::Type>, value: Option<ast::Expr>| match ty {
            Some(ty) => {
                let ty = x.ty(Some(ty));
                x.expr(ExprKind::Typed, ty, cx.scope)
            }
            None => x.expr_of(value, cx),
        };
        match parent.kind() {
            K::LET_STMT => {
                let it = ast::LetStmt::cast(parent).expect("kind");
                declared(self, it.ty(), it.initializer())
            }
            K::LET_EXPR => {
                let it = ast::LetExpr::cast(parent).expect("kind");
                self.expr_of(it.expr(), cx)
            }
            K::PARAM => {
                let it = ast::Param::cast(parent).expect("kind");
                declared(self, it.ty(), None)
            }
            K::MATCH_ARM => {
                let scrutinee = parent
                    .ancestors()
                    .nth(2)
                    .and_then(ast::MatchExpr::cast)
                    .and_then(|m| m.expr());
                self.expr_of(scrutinee, cx)
            }
            K::FOR_EXPR => {
                let it = ast::ForExpr::cast(parent).expect("kind");
                let a = self.expr_of(it.iterable(), cx);
                self.expr(ExprKind::Elem, a, NONE)
            }
            K::TUPLE_STRUCT_PAT => {
                let it = ast::TupleStructPat::cast(parent.clone()).expect("kind");
                let at = match (it.fields().count(), it.path()) {
                    (1, Some(path)) => self.site_at(path.syntax(), cx),
                    _ => NONE,
                };
                match at {
                    NONE => NONE,
                    at => {
                        let a = self.pat_value(&parent, cx);
                        self.expr(ExprKind::Payload, a, at)
                    }
                }
            }
            K::REF_PAT => {
                let a = self.pat_value(&parent, cx);
                self.expr(ExprKind::Deref, a, NONE)
            }
            // `name @ pattern`: the pattern matches what the name binds.
            K::PAREN_PAT | K::IDENT_PAT => self.pat_value(&parent, cx),
            K::RECORD_PAT_FIELD => {
                let name = ast::RecordPatField::cast(parent.clone())
                    .and_then(|f| f.field_name())
                    .map(|n| n.to_string());
                let whole = parent
                    .ancestors()
                    .nth(2)
                    .filter(|n| n.kind() == K::RECORD_PAT);
                match (name, whole) {
                    (Some(name), Some(whole)) => {
                        let a = self.pat_value(&whole, cx);
                        let name = self.sym(&name);
                        self.expr(ExprKind::Field, a, name)
                    }
                    _ => NONE,
                }
            }
            _ => NONE,
        }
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
        for n in &mut f.macro_fns {
            *n = sym(*n);
        }
        for t in &mut f.templates {
            t.name = sym(t.name);
        }
        f.templates.sort_by_key(|t| (t.host, t.scope));
        for c in &mut f.block_calls {
            c.name = sym(c.name);
        }
        for n in f.rule_names.iter_mut().filter(|n| **n != NONE) {
            *n = sym(*n);
        }
        f.block_calls.sort_unstable();
        f.block_calls.dedup();
        f.macro_fns.sort_unstable();
        f.macro_fns.dedup();
        for s in &mut f.sites {
            s.path.start += head;
        }
        for e in &mut f.exprs {
            if e.kind == ExprKind::Field {
                e.b = sym(e.b);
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
        for r in &mut f.macro_rules {
            r.def = moved(r.def);
        }
        // Stable: the rules of a macro keep their order.
        f.macro_rules.sort_by_key(|r| r.def);
        for o in &mut f.owners {
            o.def = moved(o.def);
        }
        for s in &mut f.sites {
            s.owner = moved(s.owner);
        }
        for m in &mut f.marks {
            m.item = match m.kind {
                MarkKind::Call(_) => sym(m.item),
                MarkKind::Rules | MarkKind::Mod(_) => moved(m.item),
            };
        }
        f.mods.sort_by_key(|m| m.def);
        f.uses.sort_by_key(|u| (u.scope, u.name));
        f
    }
}

/// The bits of [`REF_SELF`] and [`MUT_SELF`] of a `self` parameter.
fn self_bits(receiver: &ast::SelfParam) -> u8 {
    let typed = receiver.ty().map(|t| {
        let text = t.syntax().text().to_string();
        text.split_whitespace().collect::<String>()
    });
    match (typed.as_deref(), receiver.amp_token(), receiver.mut_token()) {
        (None, None, _) | (Some("Self"), ..) => 0,
        (None, Some(_), None) | (Some("&Self"), ..) => REF_SELF,
        (None, Some(_), Some(_)) | (Some("&mutSelf"), ..) => MUT_SELF,
        (Some(_), ..) => REF_SELF | MUT_SELF,
    }
}

fn unraw(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

/// A token of a macro's matcher or transcriber, or a group of them.
enum Token {
    Leaf(SyntaxKind, String),
    Group(Vec<Token>),
}

/// The tokens inside the delimiters of a token tree, without whitespace and comments.
fn tokens_in(tree: &SyntaxNode) -> Vec<Token> {
    use SyntaxKind as K;
    let all: Vec<Token> = tree
        .children_with_tokens()
        .filter(|t| !matches!(t.kind(), K::WHITESPACE | K::COMMENT))
        .map(|t| match t {
            ra_ap_syntax::NodeOrToken::Node(n) => Token::Group(tokens_in(&n)),
            ra_ap_syntax::NodeOrToken::Token(t) => Token::Leaf(t.kind(), t.text().to_string()),
        })
        .collect();
    let inner = all.len().saturating_sub(1).max(1);
    all.into_iter().take(inner).skip(1).collect()
}

/// A fragment of a matcher: `$name:kind`.
struct Fragment {
    name: String,
    expr: bool,
}

/// Reads `$name:kind` at the start of `tokens`.
fn fragment(tokens: &[Token]) -> Option<Fragment> {
    use SyntaxKind as K;
    match tokens {
        [
            Token::Leaf(K::DOLLAR, _),
            Token::Leaf(_, name),
            Token::Leaf(K::COLON, _),
            Token::Leaf(_, kind),
            ..,
        ] => Some(Fragment {
            name: name.clone(),
            expr: kind == "expr",
        }),
        _ => None,
    }
}

/// The arguments of a matcher that is a list of fragments between commas, and the fragment
/// of a repetition that ends it: `$a:expr, $($rest:tt)*`. `None` for any other matcher.
fn matcher_args(tokens: &[Token]) -> Option<(Vec<Fragment>, Option<Fragment>)> {
    use SyntaxKind as K;
    let comma = |t: Option<&Token>| matches!(t, Some(Token::Leaf(K::COMMA, _)));
    let repeats = |t: Option<&Token>| matches!(t, Some(Token::Leaf(K::STAR | K::PLUS, _)));
    let mut args = Vec::new();
    let mut rest = None;
    let mut at = 0;
    while at < tokens.len() {
        match (&tokens[at], tokens.get(at + 1)) {
            (Token::Leaf(K::COMMA, _), _) if !args.is_empty() && rest.is_none() => at += 1,
            // `$(,)?` or `$(,)*`: a comma may end the call.
            (Token::Leaf(K::DOLLAR, _), Some(Token::Group(inner)))
                if comma(inner.first()) && inner.len() == 1 =>
            {
                return (at + 3 == tokens.len()).then_some((args, rest));
            }
            // `$($x:kind),*`, `$($x:kind,)*`, `$(, $x:kind)*` and `$($x:tt)*`.
            (Token::Leaf(K::DOLLAR, _), Some(Token::Group(inner))) if rest.is_none() => {
                let lead = usize::from(comma(inner.first()));
                let fragment = fragment(&inner[lead..])?;
                let trail = usize::from(comma(inner.get(lead + 4)));
                let sep = usize::from(comma(tokens.get(at + 2)));
                let separated = lead + trail + sep == 1;
                if inner.len() != lead + 4 + trail || !(separated || !fragment.expr) {
                    return None;
                }
                if !repeats(tokens.get(at + 2 + sep)) {
                    return None;
                }
                rest = Some(fragment);
                at += 3 + sep;
            }
            (Token::Leaf(K::DOLLAR, _), _) if rest.is_none() => {
                args.push(fragment(&tokens[at..])?);
                at += 4;
                if at < tokens.len() && !comma(tokens.get(at)) {
                    // `$a:expr $(, $rest:expr)*` goes on without a comma of its own.
                    let group =
                        matches!(tokens.get(at + 1), Some(Token::Group(g)) if comma(g.first()));
                    if !group {
                        return None;
                    }
                }
            }
            _ => return None,
        }
    }
    Some((args, rest))
}

/// Whether a rule takes items, `$($i:item)*`, and writes each in place: `$( #[..] $i )*`.
fn gives_items(matcher: &[Token], transcriber: &[Token]) -> bool {
    use SyntaxKind as K;
    fn repeated(tokens: &[Token]) -> Option<&Vec<Token>> {
        match tokens {
            [
                Token::Leaf(K::DOLLAR, _),
                Token::Group(inner),
                Token::Leaf(K::STAR, _),
            ] => Some(inner),
            _ => None,
        }
    }
    let (Some(taken), Some(given)) = (repeated(matcher), repeated(transcriber)) else {
        return false;
    };
    let name = match taken.as_slice() {
        [
            Token::Leaf(K::DOLLAR, _),
            Token::Leaf(_, name),
            Token::Leaf(K::COLON, _),
            Token::Leaf(_, kind),
        ] if kind == "item" => name,
        _ => return false,
    };
    // Attributes, then the item.
    let (item, attrs) = match given.as_slice() {
        [attrs @ .., Token::Leaf(K::DOLLAR, _), Token::Leaf(_, item)] => (item, attrs),
        _ => return false,
    };
    item == name
        && attrs
            .chunks(2)
            .all(|a| matches!(a, [Token::Leaf(K::POUND, _), Token::Group(_)]))
}

/// What the keywords at one level of a transcriber may do to the names of code beside them.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Shadow {
    Nothing,
    /// An item or an import: it may take a name of the code in its block.
    Items,
    /// A module, an impl or a trait: the code inside has another scope or another `Self`.
    Scope,
}

fn shadow_of(kind: SyntaxKind, text: &str) -> Shadow {
    use SyntaxKind as K;
    match kind {
        K::MOD_KW | K::IMPL_KW | K::TRAIT_KW => Shadow::Scope,
        K::FN_KW
        | K::STRUCT_KW
        | K::ENUM_KW
        | K::TYPE_KW
        | K::CONST_KW
        | K::STATIC_KW
        | K::USE_KW
        | K::EXTERN_KW => Shadow::Items,
        _ if matches!(text, "union" | "macro_rules") => Shadow::Items,
        _ => Shadow::Nothing,
    }
}

/// The names of the items at one level of a transcriber, and of its repetitions: `None` for
/// a name of a fragment, `$name`, or an import. An impl declares no name.
fn declared(tokens: &[Token]) -> Vec<Option<&str>> {
    use SyntaxKind as K;
    let mut out = Vec::new();
    for (i, t) in tokens.iter().enumerate() {
        let after = |n: usize| tokens.get(i + n);
        let named = |n: usize| match after(n) {
            Some(Token::Leaf(K::IDENT, name)) => Some(name.as_str()),
            _ => None,
        };
        match t {
            Token::Group(inner) if i > 0 && matches!(tokens[i - 1], Token::Leaf(K::DOLLAR, _)) => {
                out.extend(declared(inner));
            }
            Token::Leaf(K::USE_KW | K::EXTERN_KW, _) => out.push(None),
            Token::Leaf(K::STATIC_KW, _) if matches!(after(1), Some(Token::Leaf(K::MUT_KW, _))) => {
                out.push(named(2));
            }
            Token::Leaf(K::IDENT, m) if m == "macro_rules" => out.push(named(2)),
            Token::Leaf(kind, text)
                if shadow_of(*kind, text) >= Shadow::Items && *kind != K::IMPL_KW =>
            {
                out.push(named(1));
            }
            _ => {}
        }
    }
    out
}

/// The strongest [`Shadow`] of a level: its tokens and those of its repetitions.
fn shadow(tokens: &[Token]) -> Shadow {
    use SyntaxKind as K;
    let one = |(i, t): (usize, &Token)| match t {
        Token::Leaf(kind, text) => shadow_of(*kind, text),
        Token::Group(inner) if i > 0 && matches!(tokens[i - 1], Token::Leaf(K::DOLLAR, _)) => {
            shadow(inner)
        }
        Token::Group(_) => Shadow::Nothing,
    };
    tokens
        .iter()
        .enumerate()
        .map(one)
        .max()
        .unwrap_or(Shadow::Nothing)
}

/// Whether a transcriber writes `$name` at least once, and each time as code of the place of
/// the call. It is not if a module, an impl or a trait of the macro is around it, if an item
/// or an import of the macro is in a block around it, or if it is in the arguments of a
/// macro other than a standard expression macro. An item at the top of the transcriber is
/// in the scope of the call: see [`ArgKind::Beside`].
fn written_in_place(transcriber: &[Token], name: &str) -> bool {
    /// Counts the uses in `uses`; false if one is not in place.
    fn scan(tokens: &[Token], name: &str, top: bool, blocked: bool, uses: &mut u32) -> bool {
        use SyntaxKind as K;
        let blocked = blocked
            || match shadow(tokens) {
                Shadow::Nothing => false,
                Shadow::Items => !top,
                Shadow::Scope => true,
            };
        let mut ok = true;
        for (i, t) in tokens.iter().enumerate() {
            let before = |n: usize| i.checked_sub(n).map(|j| &tokens[j]);
            let dollar = matches!(before(1), Some(Token::Leaf(K::DOLLAR, _)));
            match t {
                Token::Leaf(_, text) if dollar && text == name => {
                    *uses += 1;
                    ok &= !blocked;
                }
                Token::Leaf(..) => {}
                Token::Group(inner) => {
                    // `name!(..)`: only a standard expression macro keeps code as code.
                    let foreign = matches!(before(1), Some(Token::Leaf(K::BANG, _)))
                        && !matches!(
                            before(2),
                            Some(Token::Leaf(_, m)) if EXPR_MACROS.contains(&m.as_str())
                        );
                    // The group of a repetition, `$( .. )*`, is of the level around it.
                    let mut inside = 0;
                    ok &= scan(inner, name, top && dollar, blocked, &mut inside);
                    ok &= inside == 0 || !foreign;
                    *uses += inside;
                }
            }
        }
        ok
    }
    let mut uses = 0;
    scan(transcriber, name, true, false, &mut uses) && uses != 0
}

/// The offset in the file of an offset in a tree with this shift.
fn offset(at: TextSize, shift: i64) -> u32 {
    (i64::from(u32::from(at)) + shift) as u32
}

/// Whether a macro call is a statement of a block, where it may bind names for what follows.
fn statement(call: &SyntaxNode) -> bool {
    use SyntaxKind as K;
    call.ancestors()
        .skip(1)
        .find(|a| !matches!(a.kind(), K::MACRO_EXPR | K::EXPR_STMT | K::MACRO_STMTS))
        .is_some_and(|a| a.kind() == K::STMT_LIST)
}

/// A type with its references and parentheses taken off.
fn bare(mut ty: Option<ast::Type>) -> Option<ast::Type> {
    loop {
        ty = match ty {
            Some(ast::Type::RefType(r)) => r.ty(),
            Some(ast::Type::ParenType(p)) => p.ty(),
            other => return other,
        };
    }
}

/// The name of a path that is one plain segment without arguments.
/// The kind and name of a macro call whose path is a lone name, where a macro_rules! call can
/// expand: among items, as a statement, or as an expression.
pub(crate) fn lone_call(node: &SyntaxNode) -> Option<(CallKind, String)> {
    use SyntaxKind as K;
    let kind = match node.parent()?.kind() {
        K::SOURCE_FILE | K::ITEM_LIST => CallKind::Items,
        K::MACRO_EXPR if statement(node) => CallKind::Stmt,
        K::MACRO_EXPR => CallKind::Expr,
        _ => return None,
    };
    let name = lone_name(ast::MacroCall::cast(node.clone())?.path())?;
    Some((kind, name))
}

fn lone_name(path: Option<ast::Path>) -> Option<String> {
    let path = path?;
    let seg = path.segment()?;
    let plain = path.qualifier().is_none()
        && seg.coloncolon_token().is_none()
        && seg.generic_arg_list().is_none();
    match seg.kind()? {
        ast::PathSegmentKind::Name(n) if plain => Some(unraw(n.text()).to_string()),
        _ => None,
    }
}

/// Whether a path is `self` or `Self` alone.
fn lone_keyword(path: &ast::Path) -> bool {
    path.qualifier().is_none()
        && path.segment().is_some_and(|s| {
            !matches!(s.kind(), Some(ast::PathSegmentKind::Name(_)))
                && s.coloncolon_token().is_none()
        })
}

/// Whether a block declares items or imports, whether the arguments of a macro call in it
/// may declare some, and whether it has a macro call as a statement.
fn block_items(list: &SyntaxNode) -> (bool, bool, bool) {
    use SyntaxKind as K;
    let (mut items, mut macros, mut calls) = (false, false, false);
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
                // The call under the statement, past its attributes.
                let call = std::iter::successors(Some(child), |n| {
                    n.children().find(|c| c.kind() != K::ATTR)
                })
                .take(3)
                .find(|n| n.kind() == K::MACRO_CALL);
                macros |= call.as_ref().is_some_and(declares_items);
                calls |= call.is_some_and(|c| statement(&c));
            }
            _ => {}
        }
    }
    (items, macros, calls)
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
pub(crate) fn attrs(node: &SyntaxNode) -> impl Iterator<Item = String> {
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
fn path_attr(attr: &str) -> Option<PathAttr> {
    let file = |rest: &str| {
        rest.strip_prefix("path=\"")
            .and_then(|r| r.strip_suffix('"'))
            .filter(|p| !p.contains(['"', '\\']))
            .map(str::to_string)
    };
    if let Some(p) = attr
        .strip_prefix("#[")
        .and_then(|a| a.strip_suffix(']'))
        .and_then(file)
    {
        return Some(PathAttr::Plain(p));
    }
    // `#[cfg_attr(condition, path = "file")]`, with no other attribute.
    let cfg = attr
        .strip_prefix("#[cfg_attr(")
        .and_then(|a| a.strip_suffix(")]"))
        .and_then(|inner| {
            let mut depth = 0i32;
            let mut commas = inner.char_indices().filter(|&(_, c)| {
                depth += i32::from(c == '(') - i32::from(c == ')');
                c == ',' && depth == 0
            });
            let (at, _) = commas.next()?;
            commas.next().is_none().then(|| file(&inner[at + 1..]))?
        });
    match cfg {
        Some(p) => Some(PathAttr::Cfg(p)),
        None if attr.starts_with("#[path") || attr.contains("path=") => Some(PathAttr::Opaque),
        None => None,
    }
}

/// A `#[path]` attribute of a `mod` item.
enum PathAttr {
    Plain(String),
    /// Under `cfg_attr`.
    Cfg(String),
    /// One that this module does not read.
    Opaque,
}
