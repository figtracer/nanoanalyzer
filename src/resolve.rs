//! Query-time name resolution over the facts of one revision. A path at a site resolves to a
//! definition through the module tree, `use`, `pub use`, globs, `self`, `super`, `crate` and
//! the crates of the repository, or the answer is [`Outcome::Unknown`] with a reason. There is
//! no guess by name.
//!
//! A method call resolves where the syntax gives the type of its receiver: a declared type, a
//! constructor, the written return type of a call, a field, a pattern on an `Option` or a
//! `Result`, the item of a loop, or the bounds of a generic parameter. [`Type`] is that type,
//! and [`Resolver::method_on`] looks the method up as rustc does: inherent, then trait, then
//! through `Deref`.
//!
//! The world is built in three states, each a type: [`Loaded`] (files, facts, crates),
//! [`Laid`] (module tree) and [`World`] (impl index). A path walk is a state machine too: a
//! [`Step`] is where the walk stands after a segment, and [`Resolver::member`] takes a step
//! and a segment to the next step. Every table is a sorted `Vec`; a lookup is a binary search.

use std::io;

use std::cell::{Cell, OnceCell};

use crate::{
    facts::{
        ABSOLUTE, ASYNC, ArgKind, CTOR, Def, Expr, ExprKind, Facts, HEAD_BOUND, METHOD, MacroRule,
        NONE, OPAQUE, OwnerKind, PathRef, Recv, Rest, Seg, SelfKind, Site, SiteKind, Template,
        TyKind, Use, Vis,
    },
    layout::{self, DepTarget, File, Layout, resolve_path},
    macros::Expanded,
    macros::Macros,
    outline::Kind,
    source::ObjectSource,
    symtree::{Index, join},
};

/// A definition: a row of a file's `defs` table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DefId {
    pub file: u32,
    pub def: u32,
}

const NO_DEF: DefId = DefId {
    file: NONE,
    def: NONE,
};

/// Why a site has no exact answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    /// The path has a part that is not a name, such as `<T as Trait>::`.
    Opaque,
    /// The path starts at a generic parameter or a local binding.
    Bound,
    /// Two definitions or imports of the name, as under two `#[cfg]`s.
    Ambiguous,
    /// A macro call in scope may declare the name.
    Macro,
    /// The call is in the arguments of a macro that may use them in any way.
    MacroArgs,
    /// A glob import whose module is unknown may bind the name.
    Glob,
    /// A glob import of an external crate may shadow the name.
    ExternalGlob,
    /// The module has no such name: it is generated, or disabled by a `cfg`.
    NotFound,
    /// The file of a `mod` declaration was not found, or two files match.
    ModuleFile,
    /// An associated item that no inherent impl has: a trait's, or a derived one.
    TraitItem,
    /// A type alias whose target is not a plain path.
    Alias,
    /// `Self` where the self type is not a plain path.
    SelfType,
    /// A path dependency whose crate was not found.
    Dependency,
    /// The crate's manifest could not be read.
    Manifest,
    /// An edition 2015 crate.
    Edition2015,
    /// The file is in no crate's module tree.
    NoCrate,
    /// A method call whose receiver has no declared type that names a definition here.
    Method,
    /// `pub(in path)` on a name that a glob may import.
    Visibility,
    /// The file is in several crates, and the site resolves differently in them.
    Split,
    /// Imports that nest too deeply.
    Depth,
    /// The function is named as a value: what calls the value is not known.
    NotCalled,
    /// An operator: it calls the trait method only if the operand is no primitive.
    Operator,
    /// An item whose name a macro's transcriber writes: it has no place in the file.
    Written,
    /// A token of a macro call that the macro writes several times, with other answers.
    Copies,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Opaque => "qualified path",
            Reason::Bound => "generic parameter or local",
            Reason::Ambiguous => "several definitions",
            Reason::Macro => "macro in scope",
            Reason::MacroArgs => "macro arguments",
            Reason::Glob => "unknown glob import",
            Reason::ExternalGlob => "external glob import",
            Reason::NotFound => "name not found",
            Reason::ModuleFile => "module file not found",
            Reason::TraitItem => "trait or derived item",
            Reason::Alias => "type alias",
            Reason::SelfType => "self type",
            Reason::Dependency => "dependency not found",
            Reason::Manifest => "manifest not read",
            Reason::Edition2015 => "edition 2015",
            Reason::NoCrate => "file in no crate",
            Reason::Method => "method call",
            Reason::Visibility => "restricted visibility",
            Reason::Split => "differs between crates",
            Reason::Depth => "imports nest too deeply",
            Reason::NotCalled => "named as a value, not called",
            Reason::Operator => "operator",
            Reason::Written => "item written by a macro",
            Reason::Copies => "macro writes it several times",
        }
    }
}

/// The answer for one segment of a site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Exactly this definition.
    Resolved(DefId),
    /// A call through a trait object: the trait's method. [`World::dispatch`] lists the impls.
    Dispatch(DefId),
    /// The root module of a crate of the repository.
    Root(u32),
    /// A name of another crate, the standard library or the language.
    External,
    Unknown(Reason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ns {
    Type,
    Value,
}

/// Where a path walk stands after a segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Module(u32),
    /// A definition, and the module that it was found in.
    Def(DefId, u32),
    /// A function of a trait, named through the trait: which impl runs is not in the path.
    TraitFn(DefId),
    External(Ext),
    Unknown(Reason),
}

/// What a name of another crate is, as far as the type of a receiver needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ext {
    Other,
    /// The `std`, `core` or `alloc` crate, or a module of one.
    Std,
    /// Another crate, or a module of one.
    Dep,
    /// A type of the standard library that holds its first type argument.
    Wrap(Wrap),
    /// `Some`.
    Some,
    /// `Ok`.
    Ok,
}

impl Ext {
    /// A name of the standard prelude, or of a module of the standard library.
    fn std(name: &str) -> Ext {
        match name {
            "Option" => Ext::Wrap(Wrap::Option),
            "Result" => Ext::Wrap(Wrap::Result),
            "Vec" => Ext::Wrap(Wrap::Vec),
            "Box" => Ext::Wrap(Wrap::Box),
            "Rc" => Ext::Wrap(Wrap::Rc),
            "Arc" => Ext::Wrap(Wrap::Arc),
            "Pin" => Ext::Wrap(Wrap::Pin),
            "Some" => Ext::Some,
            "Ok" => Ext::Ok,
            _ => Ext::Other,
        }
    }

    /// What `name` is inside this.
    fn member(self, name: &str) -> Ext {
        match (self, Ext::std(name)) {
            (Ext::Std, Ext::Other) => Ext::Std,
            (Ext::Std, item) => item,
            // A `Result` of any crate is the standard one with the error type filled in.
            (Ext::Dep, Ext::Wrap(Wrap::Result)) => Ext::Wrap(Wrap::Result),
            (Ext::Dep, _) => Ext::Dep,
            (Ext::Wrap(Wrap::Option), Ext::Some) => Ext::Some,
            (Ext::Wrap(Wrap::Result), Ext::Ok) => Ext::Ok,
            _ => Ext::Other,
        }
    }
}

/// A type that holds one type of interest: its first type argument, or what it points to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wrap {
    Ref,
    Box,
    Rc,
    Arc,
    Pin,
    Option,
    Result,
    Vec,
    /// A slice or an array.
    Slice,
    /// An iterator of the standard library over the type.
    Iter,
    /// What a call of an `async fn` gives.
    Future,
    /// A raw pointer: it has the methods of the standard library, and `*` gives the type.
    Ptr,
}

const WRAPS: [Wrap; 12] = [
    Wrap::Ref,
    Wrap::Box,
    Wrap::Rc,
    Wrap::Arc,
    Wrap::Pin,
    Wrap::Option,
    Wrap::Result,
    Wrap::Vec,
    Wrap::Slice,
    Wrap::Iter,
    Wrap::Future,
    Wrap::Ptr,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Core {
    Unknown,
    /// A type of another crate without type arguments: it holds no type of the repository.
    Foreign,
    /// A struct, enum or union with the module of its definition, or a trait for `Self`
    /// inside it.
    Def(DefId, u32),
    /// Some type with the traits of a [`TyKind::Traits`] row, written at a place.
    Traits {
        place: Place,
        within: u32,
        ty: u32,
    },
}

/// The type of a value: a core inside wrappers. A wrapper takes four bits, the outermost the
/// lowest, so a type is a plain value and no query allocates for one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Type {
    core: Core,
    wraps: u64,
}

impl Type {
    const UNKNOWN: Type = Type::of(Core::Unknown);

    const fn of(core: Core) -> Type {
        Type { core, wraps: 0 }
    }

    /// Unknown, if the wrappers nest deeper than the bits hold.
    fn wrap(self, w: Wrap) -> Type {
        match self.wraps >> 60 {
            0 => Type {
                core: self.core,
                wraps: self.wraps << 4 | (w as u64 + 1),
            },
            _ => Type::UNKNOWN,
        }
    }

    fn peel(self) -> Option<(Wrap, Type)> {
        let inner = Type {
            core: self.core,
            wraps: self.wraps >> 4,
        };
        match self.wraps & 15 {
            0 => None,
            w => Some((WRAPS[w as usize - 1], inner)),
        }
    }

    fn unref(mut self) -> Type {
        while let Some((Wrap::Ref, inner)) = self.peel() {
            self = inner;
        }
        self
    }
}

/// The methods that a pointer of the standard library or a derive may give a type, so a
/// method of this name is not looked up in what the type dereferences to.
const POINTER_METHODS: [&str; 22] = [
    "as_mut",
    "as_ref",
    "borrow",
    "borrow_mut",
    "clone",
    "clone_from",
    "cmp",
    "deref",
    "deref_mut",
    "eq",
    "fmt",
    "get_mut",
    "get_ref",
    "hash",
    "into",
    "ne",
    "partial_cmp",
    "set",
    "to_owned",
    "to_string",
    "try_into",
    "type_id",
];

/// The methods that the standard library gives a type of the repository: each with its trait
/// and how it takes `self`. The trait is empty for a blanket impl for every type. Sorted by
/// method.
#[rustfmt::skip]
const STD_METHODS: [(&str, &str, SelfKind); 214] = {
    use SelfKind::{Mut as M, Other as O, Ref as R, Value as V};
    [
        ("add", "Add", V), ("add_assign", "AddAssign", M),
        ("advance_back_by", "DoubleEndedIterator", M), ("advance_by", "Iterator", M),
        ("all", "Iterator", M), ("any", "Iterator", M), ("array_chunks", "Iterator", V),
        ("as_mut", "AsMut", M), ("as_ref", "AsRef", R), ("bitand", "BitAnd", V),
        ("bitand_assign", "BitAndAssign", M), ("bitor", "BitOr", V), ("bitor_assign", "BitOrAssign", M),
        ("bitxor", "BitXor", V), ("bitxor_assign", "BitXorAssign", M), ("borrow", "", R),
        ("borrow", "Borrow", R), ("borrow_mut", "", M), ("borrow_mut", "BorrowMut", M),
        ("by_ref", "Iterator", M), ("by_ref", "Read", M), ("by_ref", "Write", M), ("bytes", "Read", V),
        ("call", "Fn", R), ("call_mut", "Fn", M), ("call_mut", "FnMut", M), ("call_once", "Fn", V),
        ("call_once", "FnMut", V), ("call_once", "FnOnce", V), ("cause", "Error", R),
        ("chain", "Iterator", V), ("chain", "Read", V), ("clamp", "Ord", V), ("clone", "Clone", R),
        ("clone_from", "Clone", M), ("clone_into", "Clone", R), ("clone_into", "ToOwned", R),
        ("cloned", "Iterator", V), ("cmp", "Iterator", V), ("cmp", "Ord", R), ("cmp_by", "Iterator", V),
        ("collect", "Iterator", V), ("collect_into", "Iterator", V), ("consume", "BufRead", M),
        ("copied", "Iterator", V), ("count", "Iterator", V), ("cycle", "Iterator", V),
        ("deref", "Deref", R), ("deref_mut", "DerefMut", M), ("description", "Error", R),
        ("div", "Div", V), ("div_assign", "DivAssign", M), ("drop", "Drop", M),
        ("enumerate", "Iterator", V), ("eq", "Iterator", V), ("eq", "PartialEq", R),
        ("eq_by", "Iterator", V), ("extend", "Extend", M), ("extend_one", "Extend", M),
        ("extend_reserve", "Extend", M), ("fill_buf", "BufRead", M), ("filter", "Iterator", V),
        ("filter_map", "Iterator", V), ("find", "Iterator", M), ("find_map", "Iterator", M),
        ("finish", "Hasher", R), ("flat_map", "Iterator", V), ("flatten", "Iterator", V),
        ("flush", "Write", M), ("fmt", "Debug", R), ("fmt", "Display", R), ("fold", "Iterator", V),
        ("for_each", "Iterator", V), ("fuse", "Iterator", V), ("ge", "Iterator", V),
        ("ge", "PartialOrd", R), ("gt", "Iterator", V), ("gt", "PartialOrd", R),
        ("has_data_left", "BufRead", M), ("hash", "Hash", R), ("index", "Index", R),
        ("index_mut", "IndexMut", M), ("inspect", "Iterator", V), ("intersperse", "Iterator", V),
        ("intersperse_with", "Iterator", V), ("into", "", V), ("into", "Into", V),
        ("into_future", "Future", V), ("into_future", "IntoFuture", V),
        ("into_iter", "IntoIterator", V), ("into_iter", "Iterator", V),
        ("is_empty", "ExactSizeIterator", R), ("is_partitioned", "Iterator", V),
        ("is_read_vectored", "Read", R), ("is_sorted", "Iterator", V), ("is_sorted_by", "Iterator", V),
        ("is_sorted_by_key", "Iterator", V), ("is_write_vectored", "Write", R), ("last", "Iterator", V),
        ("le", "Iterator", V), ("le", "PartialOrd", R), ("len", "ExactSizeIterator", R),
        ("lines", "BufRead", V), ("lt", "Iterator", V), ("lt", "PartialOrd", R), ("map", "Iterator", V),
        ("map_while", "Iterator", V), ("map_windows", "Iterator", V), ("max", "Iterator", V),
        ("max", "Ord", V), ("max_by", "Iterator", V), ("max_by_key", "Iterator", V),
        ("min", "Iterator", V), ("min", "Ord", V), ("min_by", "Iterator", V),
        ("min_by_key", "Iterator", V), ("mul", "Mul", V), ("mul_assign", "MulAssign", M),
        ("ne", "Iterator", V), ("ne", "PartialEq", R), ("neg", "Neg", V), ("next", "Iterator", M),
        ("next_back", "DoubleEndedIterator", M), ("next_chunk", "Iterator", M), ("not", "Not", V),
        ("nth", "Iterator", M), ("nth_back", "DoubleEndedIterator", M), ("partial_cmp", "Iterator", V),
        ("partial_cmp", "PartialOrd", R), ("partial_cmp_by", "Iterator", V),
        ("partition", "Iterator", V), ("partition_in_place", "Iterator", V),
        ("peekable", "Iterator", V), ("poll", "Future", O), ("position", "Iterator", M),
        ("product", "Iterator", V), ("provide", "Error", R), ("read", "Read", M),
        ("read_buf", "Read", M), ("read_buf_exact", "Read", M), ("read_exact", "Read", M),
        ("read_line", "BufRead", M), ("read_to_end", "Read", M), ("read_to_string", "Read", M),
        ("read_until", "BufRead", M), ("read_vectored", "Read", M), ("reduce", "Iterator", V),
        ("rem", "Rem", V), ("rem_assign", "RemAssign", M), ("rev", "Iterator", V),
        ("rewind", "Seek", M), ("rfind", "DoubleEndedIterator", M), ("rfold", "DoubleEndedIterator", V),
        ("rposition", "Iterator", M), ("scan", "Iterator", V), ("seek", "Seek", M),
        ("seek_relative", "Seek", M), ("shl", "Shl", V), ("shl_assign", "ShlAssign", M),
        ("shr", "Shr", V), ("shr_assign", "ShrAssign", M), ("size_hint", "Iterator", R),
        ("skip", "Iterator", V), ("skip_until", "BufRead", M), ("skip_while", "Iterator", V),
        ("source", "Error", R), ("split", "BufRead", V), ("step_by", "Iterator", V),
        ("stream_len", "Seek", M), ("stream_position", "Seek", M), ("sub", "Sub", V),
        ("sub_assign", "SubAssign", M), ("sum", "Iterator", V), ("take", "Iterator", V),
        ("take", "Read", V), ("take_while", "Iterator", V), ("to_owned", "Clone", R),
        ("to_owned", "ToOwned", R), ("to_string", "Display", R), ("to_string", "ToString", R),
        ("try_collect", "Iterator", M), ("try_find", "Iterator", M), ("try_fold", "Iterator", M),
        ("try_for_each", "Iterator", M), ("try_into", "", V), ("try_into", "TryInto", V),
        ("try_reduce", "Iterator", M), ("try_rfold", "DoubleEndedIterator", M), ("type_id", "", R),
        ("type_id", "Any", R), ("unzip", "Iterator", V), ("write", "Hasher", M), ("write", "Write", M),
        ("write_all", "Write", M), ("write_all_vectored", "Write", M), ("write_char", "Write", M),
        ("write_fmt", "Write", M), ("write_i128", "Hasher", M), ("write_i16", "Hasher", M),
        ("write_i32", "Hasher", M), ("write_i64", "Hasher", M), ("write_i8", "Hasher", M),
        ("write_isize", "Hasher", M), ("write_length_prefix", "Hasher", M), ("write_str", "Hasher", M),
        ("write_str", "Write", M), ("write_u128", "Hasher", M), ("write_u16", "Hasher", M),
        ("write_u32", "Hasher", M), ("write_u64", "Hasher", M), ("write_u8", "Hasher", M),
        ("write_usize", "Hasher", M), ("write_vectored", "Write", M), ("zip", "Iterator", V),
    ]
};

/// The traits of [`STD_METHODS`] that a type may have with no impl in the repository: by a
/// blanket impl or a derive.
const GIVEN_TRAITS: [&str; 8] = [
    "",
    "Clone",
    "Debug",
    "Display",
    "Hash",
    "Ord",
    "PartialEq",
    "PartialOrd",
];

/// The ways that the methods `name` of the standard library take `self`, for the traits that
/// `has` holds for: a bit for each [`SelfKind`].
fn std_selves(name: &str, has: impl Fn(&str) -> bool) -> u8 {
    let from = STD_METHODS.partition_point(|m| m.0 < name);
    let named = STD_METHODS[from..].iter().take_while(|m| m.0 == name);
    named
        .filter(|m| has(m.1))
        .fold(0, |bits, m| bits | 1 << m.2 as u8)
}

/// The traits of the standard library with no method that takes `self`.
const SELFLESS_TRAITS: [&str; 16] = [
    "Copy",
    "Default",
    "Eq",
    "From",
    "FromIterator",
    "FromStr",
    "FusedIterator",
    "Product",
    "RefUnwindSafe",
    "Send",
    "Sized",
    "Sum",
    "Sync",
    "TryFrom",
    "Unpin",
    "UnwindSafe",
];

/// The traits of the standard library that the prelude of every edition brings in scope.
const PRELUDE_TRAITS: [&str; 19] = [
    "AsMut",
    "AsRef",
    "Clone",
    "Copy",
    "Default",
    "DoubleEndedIterator",
    "Drop",
    "Eq",
    "ExactSizeIterator",
    "Extend",
    "Fn",
    "FnMut",
    "FnOnce",
    "Into",
    "IntoIterator",
    "Iterator",
    "Ord",
    "PartialEq",
    "PartialOrd",
];

/// Whether the trait `t` of the standard library is known to have no method `name`.
fn std_lacks(t: &str, name: &str) -> bool {
    let known = SELFLESS_TRAITS.contains(&t) || STD_METHODS.iter().any(|m| m.1 == t);
    known && std_selves(name, |m| m == t) == 0
}

/// How deep the type of a receiver is followed through calls, aliases and dereferences.
const MAX_TYPE_DEPTH: u32 = 64;

/// The type that a method of the standard library gives on a wrapper `w` of `inner`. It has
/// every reference that the method adds: a type never has fewer references than the value.
fn std_method(w: Wrap, inner: Type, whole: Type, name: &str) -> Type {
    use Wrap::{Iter, Option, Ref, Result, Slice, Vec};
    match (w, name) {
        (
            Option | Result,
            "unwrap" | "expect" | "unwrap_or" | "unwrap_or_else" | "unwrap_or_default"
            | "unwrap_unchecked",
        ) => inner,
        (Option, "get_or_insert" | "get_or_insert_with" | "get_or_insert_default" | "insert") => {
            inner.wrap(Ref)
        }
        (Option | Result, "as_ref" | "as_mut") => inner.wrap(Ref).wrap(w),
        (
            Option,
            "cloned" | "copied" | "take" | "clone" | "or" | "or_else" | "filter" | "replace"
            | "inspect",
        ) => whole,
        (Option, "ok_or" | "ok_or_else") => inner.wrap(Result),
        (Result, "ok") => inner.wrap(Option),
        (
            Result,
            "map_err" | "or_else" | "clone" | "cloned" | "copied" | "inspect" | "inspect_err",
        ) => whole,
        // `into_iter` of a reference to a list gives references too.
        (Option | Result | Vec | Slice, "iter" | "iter_mut" | "into_iter") => {
            inner.wrap(Ref).wrap(Iter)
        }
        (Vec, "drain") => inner.wrap(Iter),
        (Vec | Slice, "first" | "last" | "first_mut" | "last_mut") => inner.wrap(Ref).wrap(Option),
        (Vec, "pop") => inner.wrap(Option),
        (Vec, "clone") | (Vec | Slice, "to_vec") => inner.wrap(Vec),
        (Vec, "remove" | "swap_remove") => inner,
        (Vec, "as_slice" | "as_mut_slice") => inner.wrap(Slice).wrap(Ref),
        (
            Iter,
            "next" | "last" | "next_back" | "nth" | "min" | "max" | "find" | "min_by_key"
            | "max_by_key" | "min_by" | "max_by" | "reduce",
        ) => inner.wrap(Option),
        (Iter, "peek") => inner.wrap(Ref).wrap(Option),
        (
            Iter,
            "rev" | "skip" | "take" | "filter" | "peekable" | "cloned" | "copied" | "skip_while"
            | "take_while" | "step_by" | "chain" | "cycle" | "inspect" | "fuse" | "by_ref",
        ) => whole,
        _ => Type::UNKNOWN,
    }
}

/// The result of a lookup in one scope.
enum Found {
    Is(Step),
    /// Not bound here. With `shadow`, an external glob import here may bind it.
    Not {
        shadow: bool,
    },
}

/// A module of a crate: a file, or an inline module of one.
#[derive(Clone, Debug)]
pub struct Module {
    pub krate: u32,
    pub file: u32,
    pub scope: u32,
    pub parent: u32,
    /// The `mod` item. [`NO_DEF`] for a crate root.
    pub decl: DefId,
    /// Where the files of its `mod` declarations are, if that is known.
    dir: Option<String>,
}

/// How an impl for a type that is not a definition of the repository may give a method to one
/// that is, loosest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Loose {
    /// For any type: `impl<T> Trait for T`.
    Any,
    /// For any reference: `impl<T> Trait for &T`.
    Ref,
    /// For a pointer of the standard library: `impl Trait for Box<Type>`.
    Boxed,
    /// For a closure or a function: `impl<F: Fn()> Trait for F`.
    Callable,
}

/// A method of an impl for a type that is not a definition of the repository.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct LooseFn {
    name: String,
    loose: Loose,
    /// A trait of the repository that a type needs for the impl, by a bound, or [`NO_DEF`].
    needs: DefId,
    /// The trait of the impl, if it is of the repository.
    of: DefId,
}

/// An impl whose self type is a definition of the repository. `impls` is sorted by `ty`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ImplRow {
    ty: DefId,
    /// The trait of a trait impl, if it is a definition of the repository.
    trait_: DefId,
    has_trait: bool,
    file: u32,
    owner: u32,
    module: u32,
}

/// The `.rs` files of a revision with their facts, and the crates.
pub struct Loaded {
    pub files: Vec<File>,
    /// The facts of each distinct blob, then those of the files with expanded macro calls, and
    /// for each file, the index of its facts.
    pub(crate) by_blob: Vec<Facts>,
    pub(crate) blob_of: Vec<u32>,
    pub layout: Layout,
    /// The files whose macro calls were expanded, sorted ([`Laid::expand`]).
    pub expanded: Vec<Expanded>,
}

impl Loaded {
    /// Reads the tree, the manifests and the facts of every `.rs` file. Facts that are not in
    /// the store are parsed and stored.
    pub fn read<S: ObjectSource>(ix: &mut Index<S>, tree: &str) -> io::Result<Loaded> {
        ix.add_root(tree);
        let all = layout::files(&mut ix.source, tree)?;
        let layout = Layout::read(&mut ix.source, &all)?;
        let files: Vec<File> = all
            .into_iter()
            .filter(|f| f.path.ends_with(".rs"))
            .collect();
        let mut blobs: Vec<String> = files.iter().map(|f| f.blob.clone()).collect();
        blobs.sort_unstable();
        blobs.dedup();
        let by_blob = ix.facts(&blobs)?;
        let blob_of = files
            .iter()
            .map(|f| blobs.binary_search(&f.blob).expect("listed") as u32)
            .collect();
        Ok(Loaded {
            files,
            by_blob,
            blob_of,
            layout,
            expanded: Vec::new(),
        })
    }

    pub fn facts(&self, file: u32) -> &Facts {
        &self.by_blob[self.blob_of[file as usize] as usize]
    }

    /// The facts that some file reads, each once.
    fn used_facts(&self) -> impl Iterator<Item = (u32, &Facts)> {
        let mut used = self.blob_of.clone();
        used.sort_unstable();
        used.dedup();
        used.into_iter().map(|b| (b, &self.by_blob[b as usize]))
    }

    /// Builds the module tree of every crate from the `mod` declarations.
    pub fn lay(self) -> Laid {
        let mut macros: Vec<(String, u32, u32)> = Vec::new();
        for (blob, facts) in self.used_facts() {
            let defined = facts.defs.iter().enumerate();
            let defined = defined.filter(|(_, d)| matches!(d.kind, Kind::MacroRules | Kind::Macro));
            macros.extend(defined.map(|(i, d)| (facts.name(d.name).to_string(), blob, i as u32)));
        }
        macros.sort_unstable();
        let mut laid = Laid {
            macros,
            accepted: Vec::new(),
            accepted_from: Vec::new(),
            modules: Vec::new(),
            children: Vec::new(),
            by_place: Vec::new(),
            roots: vec![NONE; self.layout.crates.len()],
            loaded: self,
        };
        for facts in &laid.loaded.by_blob {
            laid.accepted_from.push(laid.accepted.len() as u32);
            let gives = |t: &Template| {
                laid.every_rule(facts.name(t.name), |_, rule| rule.rest == Rest::Items)
            };
            let accepted: Vec<bool> = facts.templates.iter().map(gives).collect();
            laid.accepted.extend(accepted);
        }
        // The crate that last took each file, so that a file is in a crate once, and the
        // module that it got there.
        let mut taken = vec![NONE; laid.loaded.files.len()];
        let mut home = vec![NONE; laid.loaded.files.len()];
        for krate in 0..laid.loaded.layout.crates.len() as u32 {
            let root = &laid.loaded.layout.crates[krate as usize].root;
            let Some(file) = layout::find(&laid.loaded.files, root) else {
                continue;
            };
            let dir = root.rsplit_once('/').map_or("", |(d, _)| d).to_string();
            laid.roots[krate as usize] = laid.modules.len() as u32;
            let mut todo = vec![(file as u32, NONE, NO_DEF, Some(dir))];
            while let Some((file, parent, decl, dir)) = todo.pop() {
                if std::mem::replace(&mut taken[file as usize], krate) == krate {
                    // A second declaration of the same module, under another `cfg`.
                    let module = home[file as usize];
                    if laid.modules[module as usize].parent == parent && parent != NONE {
                        laid.children.push((parent, decl, module));
                    }
                    continue;
                }
                home[file as usize] = laid.modules.len() as u32;
                laid.add_file(krate, file, parent, decl, dir, &mut todo);
            }
        }
        laid.children.sort_unstable();
        laid.by_place = (0..laid.modules.len() as u32).collect();
        laid.by_place.sort_unstable_by_key(|&m| {
            let m = &laid.modules[m as usize];
            (m.file, m.scope, m.krate)
        });
        laid
    }
}

/// [`Loaded`], with the module tree of every crate.
pub struct Laid {
    pub loaded: Loaded,
    /// Every macro definition: its name, blob and row, sorted.
    macros: Vec<(String, u32, u32)>,
    /// For each template of each blob, whether its macro gives its items back in place. The
    /// templates of a blob start at its `accepted_from`.
    accepted: Vec<bool>,
    accepted_from: Vec<u32>,
    pub modules: Vec<Module>,
    /// `(parent module, the mod item's def, child module)`, sorted.
    pub(crate) children: Vec<(u32, DefId, u32)>,
    /// Module indices, sorted by `(file, scope, crate)`.
    pub(crate) by_place: Vec<u32>,
    /// The root module of each crate, or [`NONE`] if its root file is missing.
    pub roots: Vec<u32>,
}

type Todo = Vec<(u32, u32, DefId, Option<String>)>;

impl Laid {
    /// Whether the repository has a `macro_rules!` named `name`, and `holds` for every rule
    /// of every one of them. Another kind of macro of that name makes it false.
    fn every_rule(&self, name: &str, holds: impl Fn(&Facts, &MacroRule) -> bool) -> bool {
        let from = self.macros.partition_point(|m| m.0.as_str() < name);
        let named = self.macros[from..].iter().take_while(|m| m.0 == name);
        let mut any = false;
        for &(_, blob, def) in named {
            let facts = &self.loaded.by_blob[blob as usize];
            let rules = facts.rules_of(def);
            if rules.is_empty() || !rules.iter().all(|r| holds(facts, r)) {
                return false;
            }
            any = true;
        }
        any
    }

    /// Whether a macro of the repository named `name` may declare an item `item` in the
    /// block of a call in a body.
    fn declares_in_block(&self, name: &str, item: &str) -> bool {
        let other = |f: &Facts, r: &MacroRule| {
            (f.rule_names(r).iter()).all(|&n| n != NONE && f.name(n) != item)
        };
        self.has_macro(name) && !self.every_rule(name, other)
    }

    /// Whether the repository has a macro named `name`.
    fn has_macro(&self, name: &str) -> bool {
        let from = self.macros.partition_point(|m| m.0.as_str() < name);
        self.macros.get(from).is_some_and(|m| m.0 == name)
    }

    /// Whether the template scope `scope` of the module scope `host` holds items of the
    /// module.
    fn accepts(&self, file: u32, host: u32, scope: u32) -> bool {
        let blob = self.loaded.blob_of[file as usize] as usize;
        let templates = &self.loaded.by_blob[blob].templates;
        match templates.binary_search_by_key(&(host, scope), |t| (t.host, t.scope)) {
            Ok(i) => self.accepted[self.accepted_from[blob] as usize + i],
            Err(_) => false,
        }
    }

    /// Whether a scope is in the braces of a macro call that may use its tokens in any way.
    fn rejected(&self, file: u32, mut scope: u32) -> bool {
        let facts = self.loaded.facts(file);
        let host = facts.module_of(scope);
        loop {
            let s = facts.scopes[scope as usize];
            if s.module {
                return false;
            }
            if s.template && !self.accepts(file, host, scope) {
                return true;
            }
            scope = s.parent;
        }
    }

    /// Adds the modules of one file of a crate, and queues the files of its `mod`
    /// declarations.
    fn add_file(
        &mut self,
        krate: u32,
        file: u32,
        parent: u32,
        decl: DefId,
        dir: Option<String>,
        todo: &mut Todo,
    ) {
        let facts = self.loaded.facts(file);
        let path = &self.loaded.files[file as usize].path;
        let file_dir = path.rsplit_once('/').map_or("", |(d, _)| d);
        // The module of each module scope of the file.
        let mut module = vec![NONE; facts.scopes.len()];
        module[0] = self.modules.len() as u32;
        self.modules.push(Module {
            krate,
            file,
            scope: 0,
            parent,
            decl,
            dir,
        });
        if parent != NONE {
            self.children.push((parent, decl, module[0]));
        }
        // Inline modules, in scope order: a parent scope comes before its children.
        let mut inline: Vec<(u32, u32)> = facts
            .defs
            .iter()
            .enumerate()
            .filter(|(_, d)| d.kind == Kind::Mod && d.link != NONE)
            .map(|(i, d)| (d.link, i as u32))
            .collect();
        inline.sort_unstable();
        for (scope, def) in inline {
            let d = &facts.defs[def as usize];
            let parent = module[facts.module_of(d.scope) as usize];
            // In a module that is not laid, or in braces that are not items for certain.
            if parent == NONE || self.rejected(file, d.scope) {
                continue;
            }
            let dir = match (
                &self.modules[parent as usize].dir,
                facts.scopes[scope as usize],
            ) {
                (Some(dir), s) if !s.path_attr => Some(join(dir, facts.name(d.name))),
                _ => None,
            };
            module[scope as usize] = self.modules.len() as u32;
            let decl = DefId { file, def };
            self.children.push((parent, decl, module[scope as usize]));
            self.modules.push(Module {
                krate,
                file,
                scope,
                parent,
                decl,
                dir,
            });
        }
        for m in &facts.mods {
            let d = &facts.defs[m.def as usize];
            let scope = facts.module_of(d.scope);
            let parent = module[scope as usize];
            if parent == NONE {
                continue;
            }
            let Some(dir) = &self.modules[parent as usize].dir else {
                continue;
            };
            let name = facts.name(d.name);
            let files = &self.loaded.files;
            let plain = || {
                let flat = join(dir, &format!("{name}.rs"));
                let nested = join(dir, &format!("{name}/mod.rs"));
                match (layout::find(files, &flat), layout::find(files, &nested)) {
                    (Some(f), None) | (None, Some(f)) => Some((f, Some(join(dir, name)))),
                    _ => None,
                }
            };
            let attr = || {
                // At the top of a file the path is relative to the file's directory; inside
                // an inline module, to the module's.
                let base = if scope == 0 { file_dir } else { dir.as_str() };
                resolve_path(base, facts.name(m.path)).and_then(|p| {
                    let dir = p.rsplit_once('/').map_or("", |(d, _)| d).to_string();
                    layout::find(files, &p).map(|f| (f, Some(dir)))
                })
            };
            let found = match (m.opaque, m.path, m.cfg) {
                (true, _, _) => continue,
                (false, NONE, _) => plain(),
                // A `cfg_attr` path: the module is where the one file that exists is.
                (false, _, true) => match (plain(), attr()) {
                    (Some(f), None) | (None, Some(f)) => Some(f),
                    _ => None,
                },
                (false, _, false) => attr(),
            };
            if let Some((f, dir)) = found {
                let decl = DefId { file, def: m.def };
                todo.push((f as u32, parent, decl, dir));
            }
        }
    }

    /// Resolves every impl header and indexes the impls by self type and by trait.
    pub fn index(self) -> World {
        let mut impls = Vec::new();
        let r = Resolver {
            laid: &self,
            impls: &[],
            trait_names: &[],
            open_methods: &[],
            loose_methods: &[],
            twins: &[],
        };
        // The names of the items of every trait and trait impl.
        let mut trait_names: Vec<String> = Vec::new();
        for (_, facts) in self.loaded.used_facts() {
            let of_trait = |d: &&Def| {
                facts.owners.get(d.owner as usize).is_some_and(|o| {
                    o.kind == OwnerKind::Trait || (o.kind == OwnerKind::Impl && o.has_trait)
                })
            };
            trait_names.extend(
                facts
                    .defs
                    .iter()
                    .filter(of_trait)
                    .map(|d| facts.name(d.name).to_string()),
            );
        }
        trait_names.sort_unstable();
        trait_names.dedup();
        let mut loose_methods: Vec<LooseFn> = Vec::new();
        for (m, module) in self.modules.iter().enumerate() {
            let facts = self.loaded.facts(module.file);
            for (o, owner) in facts.owners.iter().enumerate() {
                if owner.kind != OwnerKind::Impl || facts.module_of(owner.scope) != module.scope {
                    continue;
                }
                let rejected = self.rejected(module.file, owner.scope);
                if rejected && !owner.has_trait {
                    continue;
                }
                let place = Place {
                    module: m as u32,
                    scope: owner.scope,
                };
                let header = |path: PathRef| match r.type_of(place, NONE, path) {
                    Step::Def(id, _) => id,
                    _ => NO_DEF,
                };
                let ty = match rejected {
                    true => NO_DEF,
                    false => header(owner.self_path),
                };
                // A blanket impl, as `impl<T> Trait for T`, or one for a pointer that may hold
                // a type of the repository, as `Box<Type>`: its methods and its trait's.
                let generic = owner.self_path.flags & HEAD_BOUND != 0 && owner.self_path.len == 1;
                let (callable, needs) = r.blanket_bounds(place, owner.self_bounds);
                let loose = match r.type_of(place, NONE, owner.self_path) {
                    _ if rejected => Some(Loose::Any),
                    _ if generic && callable => Some(Loose::Callable),
                    _ if generic && !owner.by_ref => Some(Loose::Any),
                    _ if generic => Some(Loose::Ref),
                    Step::External(Ext::Wrap(Wrap::Box | Wrap::Rc | Wrap::Arc | Wrap::Pin)) => {
                        Some(Loose::Boxed)
                    }
                    _ => None,
                };
                if let Some(loose) = loose.filter(|_| owner.has_trait) {
                    let trait_ = header(owner.trait_path);
                    let names = match trait_ {
                        NO_DEF => {
                            let last = facts.segs(owner.trait_path).last();
                            let t = last.map_or("", |s| facts.name(s.name));
                            STD_METHODS
                                .iter()
                                .filter(|m| m.1 == t)
                                .map(|m| m.0)
                                .collect()
                        }
                        id => {
                            let f = self.loaded.facts(id.file);
                            fn_names(f, f.defs[id.def as usize].link)
                        }
                    };
                    // The empty name stands for the impl itself.
                    let names = names.into_iter().chain(fn_names(facts, o as u32));
                    loose_methods.extend(std::iter::once("").chain(names).map(|n| LooseFn {
                        name: n.to_string(),
                        loose,
                        needs,
                        of: trait_,
                    }));
                }
                if ty != NO_DEF {
                    impls.push(ImplRow {
                        ty,
                        trait_: header(owner.trait_path),
                        has_trait: owner.has_trait,
                        file: module.file,
                        owner: o as u32,
                        module: m as u32,
                    });
                }
            }
        }
        impls.sort_unstable_by_key(|i| (i.ty, i.file, i.owner, i.module));
        impls.dedup_by_key(|i| (i.ty, i.file, i.owner));
        // The functions that a type of another crate can have from the repository: those of
        // a trait of the repository, those of an impl for a type that is not of it, and
        // those that a macro may declare.
        let mut placed: Vec<(u32, u32)> = impls.iter().map(|i| (i.file, i.owner)).collect();
        placed.sort_unstable();
        let mut open_methods: Vec<String> = Vec::new();
        let mut twins: Vec<(u32, u32)> = Vec::new();
        for (file, &blob) in self.loaded.blob_of.iter().enumerate() {
            let facts = &self.loaded.by_blob[blob as usize];
            let open = |d: &&Def| {
                let closed = |o: u32| placed.binary_search(&(file as u32, o)).is_ok();
                d.kind == Kind::Fn
                    && facts
                        .owners
                        .get(d.owner as usize)
                        .is_some_and(|o| match o.kind {
                            OwnerKind::Trait => true,
                            OwnerKind::Impl => o.has_trait && !closed(d.owner),
                            _ => false,
                        })
            };
            let declared = facts.defs.iter().filter(open).map(|d| d.name);
            // The functions in the braces of a call that is not read as items.
            let unread = |d: &&Def| {
                d.kind == Kind::Fn
                    && !facts.templates.is_empty()
                    && self.rejected(file as u32, d.scope)
            };
            let from = twins.len();
            twins.extend(
                facts
                    .defs
                    .iter()
                    .filter(unread)
                    .map(|d| (file as u32, d.name)),
            );
            let names = declared
                .chain(facts.macro_fns.iter().copied())
                .chain(twins[from..].iter().map(|t| t.1));
            open_methods.extend(names.map(|n| facts.name(n).to_string()));
        }
        open_methods.sort_unstable();
        open_methods.dedup();
        loose_methods.sort_unstable();
        loose_methods.dedup();
        twins.sort_unstable();
        twins.dedup();

        let mut by_trait: Vec<u32> = (0..impls.len() as u32)
            .filter(|&i| impls[i as usize].trait_ != NO_DEF)
            .collect();
        by_trait.sort_unstable_by_key(|&i| impls[i as usize].trait_);
        let mut by_decl: Vec<u32> = (0..self.modules.len() as u32).collect();
        by_decl.sort_unstable_by_key(|&m| self.modules[m as usize].decl);
        World {
            laid: self,
            macros: Macros::Off,
            impls,
            by_trait,
            by_decl,
            trait_names,
            open_methods,
            loose_methods,
            twins,
            by_name: OnceCell::new(),
        }
    }
}

/// [`Laid`], with the impls of every type: the state that answers queries.
pub struct World {
    pub laid: Laid,
    /// Whether macro calls were expanded.
    pub macros: Macros,
    impls: Vec<ImplRow>,
    /// Indices of the impls of repository traits, sorted by trait.
    by_trait: Vec<u32>,
    /// Module indices, sorted by their `mod` item.
    by_decl: Vec<u32>,
    /// The names of the items of every trait and trait impl, sorted.
    trait_names: Vec<String>,
    /// The names of the functions that a type of another crate can have from the
    /// repository, sorted.
    open_methods: Vec<String>,
    /// The names of the methods of blanket impls of the repository, and of impls for a type
    /// of another crate, as `Box<Type>`, sorted.
    loose_methods: Vec<LooseFn>,
    /// `(file, name)` of each function in braces that a macro of the file may use in any
    /// way: the macro may declare the `cfg` twin of a function of that name. Sorted.
    twins: Vec<(u32, u32)>,
    /// Each definition but fields and macros, sorted by name, then by file and index: made at
    /// the first query by name.
    by_name: OnceCell<Vec<DefId>>,
}

impl World {
    pub fn build<S: ObjectSource>(ix: &mut Index<S>, tree: &str) -> io::Result<World> {
        let laid = Loaded::read(ix, tree)?.lay();
        let mut world = match ix.macros {
            Macros::Off => laid.index(),
            Macros::On => laid.expand(ix)?.index(),
        };
        world.macros = ix.macros;
        Ok(world)
    }

    pub fn files(&self) -> &[File] {
        &self.laid.loaded.files
    }

    pub fn facts(&self, file: u32) -> &Facts {
        self.laid.loaded.facts(file)
    }

    pub fn def(&self, id: DefId) -> &Def {
        &self.facts(id.file).defs[id.def as usize]
    }

    /// The outcome to show: one that names an item without a place in its file, whose name a
    /// macro's transcriber wrote, is unknown.
    pub fn placed(&self, o: Outcome) -> Outcome {
        match o {
            Outcome::Resolved(id) | Outcome::Dispatch(id) if self.def(id).line == 0 => {
                Outcome::Unknown(Reason::Written)
            }
            o => o,
        }
    }

    /// The definitions named `name` but fields and macros, by file and index.
    pub fn defs_named(&self, name: &str) -> &[DefId] {
        let name_of = |id: &DefId| self.facts(id.file).name(self.def(*id).name);
        let all = self.by_name.get_or_init(|| {
            let mut all = Vec::new();
            for file in 0..self.files().len() as u32 {
                let defs = &self.facts(file).defs;
                let named = defs.iter().enumerate().filter(|(_, d)| {
                    !matches!(d.kind, Kind::Field | Kind::MacroRules | Kind::Macro)
                });
                all.extend(named.map(|(i, _)| DefId {
                    file,
                    def: i as u32,
                }));
            }
            all.sort_by(|a, b| {
                name_of(a)
                    .cmp(name_of(b))
                    .then((a.file, a.def).cmp(&(b.file, b.def)))
            });
            all
        });
        let from = all.partition_point(|id| name_of(id) < name);
        let len = all[from..].partition_point(|id| name_of(id) == name);
        &all[from..from + len]
    }

    /// The module that a `mod` item declares, if it was found.
    pub fn module_of_decl(&self, decl: DefId) -> Option<u32> {
        let modules = &self.laid.modules;
        let at = self
            .by_decl
            .partition_point(|&m| modules[m as usize].decl < decl);
        let m = *self.by_decl.get(at)?;
        (modules[m as usize].decl == decl).then_some(m)
    }

    /// Whether crate `krate` has the file `file`.
    pub fn file_in_crate(&self, file: u32, krate: u32) -> bool {
        let laid = &self.laid;
        let file_of = |m: u32| laid.modules[m as usize].file;
        let from = laid.by_place.partition_point(|&m| file_of(m) < file);
        laid.by_place[from..]
            .iter()
            .take_while(|&&m| file_of(m) == file)
            .any(|&m| laid.modules[m as usize].krate == krate)
    }

    /// The modules that are at `(file, scope)`: one per crate that has the file.
    pub fn modules_at(&self, file: u32, scope: u32) -> impl Iterator<Item = u32> + '_ {
        let laid = &self.laid;
        let place = |m: u32| {
            let m = &laid.modules[m as usize];
            (m.file, m.scope)
        };
        let from = laid.by_place.partition_point(|&m| place(m) < (file, scope));
        laid.by_place[from..]
            .iter()
            .copied()
            .take_while(move |&m| place(m) == (file, scope))
    }

    /// The scopes whose items are items of the module scope `host` of a file: the module's,
    /// and the braces of macro calls that give their items back in place.
    pub fn item_scopes(&self, file: u32, host: u32) -> Vec<u32> {
        let facts = self.facts(file);
        let mut out = vec![host];
        let accepted = facts.templates_of(host).iter();
        let accepted = accepted.filter(|t| self.laid.accepts(file, host, t.scope));
        out.extend(accepted.map(|t| t.scope));
        out
    }

    /// The impls of a definition of the repository: `(file, owner, has a trait)`.
    pub fn impls_of(&self, ty: DefId) -> impl Iterator<Item = (u32, u32, bool)> + '_ {
        let from = self.impls.partition_point(|i| i.ty < ty);
        self.impls[from..]
            .iter()
            .take_while(move |i| i.ty == ty)
            .map(|i| (i.file, i.owner, i.has_trait))
    }

    /// The file of the module that a `mod name;` item declares, if it was found.
    pub fn module_file(&self, decl: DefId) -> Option<u32> {
        let modules = &self.laid.modules;
        let at = self
            .by_decl
            .partition_point(|&m| modules[m as usize].decl < decl);
        let m = &modules[*self.by_decl.get(at)? as usize];
        (m.decl == decl && m.scope == 0).then_some(m.file)
    }

    fn resolver(&self) -> Resolver<'_> {
        Resolver {
            laid: &self.laid,
            impls: &self.impls,
            trait_names: &self.trait_names,
            open_methods: &self.open_methods,
            loose_methods: &self.loose_methods,
            twins: &self.twins,
        }
    }

    /// The outcome of each segment of a `use` leaf's path in the type namespace, or with
    /// `value`, in the value namespace.
    pub fn use_leaf(&self, file: u32, u: &Use, value: bool, out: &mut Vec<Outcome>) {
        let at = At {
            scope: u.scope,
            within: NONE,
            kind: if value {
                SiteKind::Value
            } else {
                SiteKind::Type
            },
            path: u.path,
            import: true,
            tokens: false,
            guard: NONE,
            method: None,
        };
        self.outcomes(file, &at, out)
    }

    /// The outcome of each segment of the path of the site `index` of a file, in `out`.
    pub fn site(&self, file: u32, index: u32, out: &mut Vec<Outcome>) {
        let facts = self.facts(file);
        let site = &facts.sites[index as usize];
        if site.recv == Recv::Operator {
            out.clear();
            return out.push(Outcome::Unknown(Reason::Operator));
        }
        let at = At {
            scope: site.scope,
            within: site.within,
            kind: site.kind,
            path: site.path,
            import: false,
            tokens: site.recv == Recv::Tokens,
            guard: facts.guard_of(index),
            method: (site.kind == SiteKind::Method).then_some(site),
        };
        self.outcomes(file, &at, out)
    }

    /// A file that is in several crates gives a segment's outcome only where every crate
    /// agrees.
    fn outcomes(&self, file: u32, site: &At, out: &mut Vec<Outcome>) {
        out.clear();
        let facts = self.facts(file);
        let scope = facts.module_of(site.scope);
        let laid = &self.laid;
        if laid.rejected(file, site.scope) {
            let n = site.path.len.max(1) as usize;
            return out.resize(n, Outcome::Unknown(Reason::MacroArgs));
        }
        let from = laid.by_place.partition_point(|&m| {
            let m = &laid.modules[m as usize];
            (m.file, m.scope) < (file, scope)
        });
        let mut first = true;
        let mut one = Vec::new();
        for &m in &laid.by_place[from..] {
            let module = &laid.modules[m as usize];
            if (module.file, module.scope) != (file, scope) {
                break;
            }
            let place = Place {
                module: m,
                scope: site.scope,
            };
            one.clear();
            if laid.loaded.layout.crates[module.krate as usize].legacy {
                one.resize(
                    site.path.len as usize,
                    Outcome::Unknown(Reason::Edition2015),
                );
            } else {
                self.resolver().site(file, place, site, &mut one);
            }
            if first {
                std::mem::swap(out, &mut one);
            }
            for (a, b) in out.iter_mut().zip(&one) {
                if !first && a != b {
                    *a = Outcome::Unknown(Reason::Split);
                }
            }
            first = false;
        }
        if first {
            out.resize(site.path.len as usize, Outcome::Unknown(Reason::NoCrate));
        }
    }

    /// The impls' methods that a [`Outcome::Dispatch`] call of the trait method `method` can
    /// run: the method of that name in each impl of the trait in the repository.
    pub fn dispatch(&self, method: DefId) -> Vec<DefId> {
        let def = self.def(method);
        let facts = self.facts(method.file);
        let trait_ = DefId {
            file: method.file,
            def: facts.owners[def.owner as usize].def,
        };
        let from = self
            .by_trait
            .partition_point(|&i| self.impls[i as usize].trait_ < trait_);
        let mut out = Vec::new();
        for &i in &self.by_trait[from..] {
            let row = &self.impls[i as usize];
            if row.trait_ != trait_ {
                break;
            }
            let f = self.facts(row.file);
            let Some(sym) = f.sym(facts.name(def.name)) else {
                continue;
            };
            let found = f.defs_named(row.owner, f.owners[row.owner as usize].scope, sym);
            let first = f.def_index(found);
            out.extend((0..found.len() as u32).map(|k| DefId {
                file: row.file,
                def: first + k,
            }));
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether a definition is a function that a trait declares.
    pub fn is_trait_fn(&self, id: DefId) -> bool {
        let facts = self.facts(id.file);
        let def = &facts.defs[id.def as usize];
        def.kind == Kind::Fn
            && facts
                .owners
                .get(def.owner as usize)
                .is_some_and(|o| o.kind == OwnerKind::Trait)
    }

    /// The name of the trait, for an item of a trait impl.
    pub fn impl_trait(&self, id: DefId) -> Option<&str> {
        let facts = self.facts(id.file);
        let owner = facts
            .owners
            .get(facts.defs[id.def as usize].owner as usize)?;
        let last = facts.segs(owner.trait_path).last()?;
        Some(facts.name(last.name))
    }

    /// The path of a definition from its crate: `krate::module::Type::name`.
    pub fn path_of(&self, id: DefId) -> String {
        let facts = self.facts(id.file);
        let def = &facts.defs[id.def as usize];
        let laid = &self.laid;
        let scope = facts.module_of(def.scope);
        let at = laid.by_place.partition_point(|&m| {
            let m = &laid.modules[m as usize];
            (m.file, m.scope) < (id.file, scope)
        });
        let mut parts = vec![facts.name(def.name).to_string()];
        if def.owner != NONE {
            let owner = &facts.owners[def.owner as usize];
            parts.push(match owner.kind {
                OwnerKind::Impl => match facts.segs(owner.self_path).last() {
                    Some(s) => facts.name(s.name).to_string(),
                    None => "impl".to_string(),
                },
                _ => facts.name(facts.defs[owner.def as usize].name).to_string(),
            });
        }
        let module = laid.by_place.get(at).map(|&m| &laid.modules[m as usize]);
        let mut module = module.filter(|m| (m.file, m.scope) == (id.file, scope));
        if module.is_none() {
            parts.push(format!("<{}>", laid.loaded.files[id.file as usize].path));
        }
        while let Some(m) = module {
            parts.push(match m.decl {
                NO_DEF => laid.loaded.layout.crates[m.krate as usize].name.clone(),
                decl => {
                    let f = self.facts(decl.file);
                    f.name(f.defs[decl.def as usize].name).to_string()
                }
            });
            module = laid.modules.get(m.parent as usize);
        }
        parts.reverse();
        parts.join("::")
    }
}

/// A path to resolve: a site's, or a `use` leaf's.
struct At<'a> {
    scope: u32,
    within: u32,
    kind: SiteKind,
    path: PathRef,
    import: bool,
    /// The site is a call read from the tokens of a macro's arguments.
    tokens: bool,
    /// The guard of the macro argument that holds the site, or [`NONE`].
    guard: u32,
    method: Option<&'a Site>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Place {
    module: u32,
    scope: u32,
}

/// The lookups in progress: a lookup that meets itself again contributes nothing, which gives
/// the least fixpoint of import resolution.
#[derive(Default)]
struct Guard<'w> {
    scopes: Vec<(u32, u32, &'w str, Ns)>,
    uses: Vec<(u32, u32, Ns)>,
}

/// The most lookups that may nest: imports of imports, aliases of aliases.
const MAX_DEPTH: usize = 64;

struct Resolver<'w> {
    laid: &'w Laid,
    impls: &'w [ImplRow],
    trait_names: &'w [String],
    open_methods: &'w [String],
    loose_methods: &'w [LooseFn],
    twins: &'w [(u32, u32)],
}

impl<'w> Resolver<'w> {
    fn facts(&self, file: u32) -> &'w Facts {
        self.laid.loaded.facts(file)
    }

    fn module(&self, m: u32) -> &'w Module {
        &self.laid.modules[m as usize]
    }

    fn file_of(&self, m: u32) -> &'w Facts {
        self.facts(self.module(m).file)
    }

    /// The outcomes of a site's segments at one place.
    fn site(&self, file: u32, place: Place, site: &At, out: &mut Vec<Outcome>) {
        let facts = self.facts(file);
        if site.tokens || !self.guards_pass(place, site.guard) {
            let n = site.path.len.max(1) as usize;
            return out.resize(n, Outcome::Unknown(Reason::MacroArgs));
        }
        if let Some(call) = site.method {
            return out.push(self.call(place.module, call, 0).0);
        }
        let ns = match site.kind {
            SiteKind::Type => Ns::Type,
            _ => Ns::Value,
        };
        let mut steps = Vec::new();
        let mut guard = Guard::default();
        let import = site.import;
        let last = self.walk(
            place,
            site.within,
            facts,
            site.path,
            ns,
            import,
            &mut guard,
            &mut steps,
        );
        let n = site.path.len as usize;
        // A walk that stops early leaves the reason on the segments after it.
        let tail = match last {
            Some(step) => step,
            None => Step::Unknown(Reason::NotFound),
        };
        steps.resize(n, tail);
        // `Buf<LEN>`: a name in a generic argument is a type first, then a const.
        if site.kind == SiteKind::Type
            && n == 1
            && !site.import
            && matches!(tail, Step::External(_))
        {
            let mut value = Vec::new();
            let (place, within, path) = (place, site.within, site.path);
            let found = self.walk(
                place,
                within,
                facts,
                path,
                Ns::Value,
                false,
                &mut guard,
                &mut value,
            );
            if let Some(Step::Def(id, m)) = found
                && self.facts(id.file).defs[id.def as usize].kind == Kind::Const
            {
                steps[0] = Step::Def(id, m);
            }
        }
        // An item of a type or trait of another crate may be one of an impl in the
        // repository, as `Bytes::from` or `Debug::fmt`: unknown, if a trait item has the name.
        let segs = facts.segs(site.path);
        for k in (1..n).rev() {
            let name = facts.name(segs[k].name);
            let outside = matches!(
                (steps[k], steps[k - 1]),
                (Step::External(_), Step::External(_))
            );
            if outside
                && !site.import
                && self
                    .trait_names
                    .binary_search_by(|t| t.as_str().cmp(name))
                    .is_ok()
            {
                steps[k] = Step::Unknown(Reason::TraitItem);
            }
        }
        out.extend(steps.iter().map(|&s| self.outcome(s)));
    }

    /// Whether the macro arguments around a site are code of the place of the call: every
    /// guard from `guard` out passes.
    fn guards_pass(&self, place: Place, mut guard: u32) -> bool {
        let facts = self.file_of(place.module);
        while let Some(g) = facts.guards.get(guard as usize) {
            let segs = facts.segs(g.name);
            let name = facts.name(segs[segs.len() - 1].name);
            // A standard macro, unless the repository has a macro of its name.
            if g.standard && !self.laid.has_macro(name) {
                guard = g.parent;
                continue;
            }
            let named = match segs.len() {
                // A macro of that name that is imported from another crate is not ours.
                1 => !self.imports_external(place, segs[0].name),
                n => {
                    let prefix = PathRef {
                        len: n as u32 - 1,
                        ..g.name
                    };
                    let mut guard = Guard::default();
                    let mut steps = Vec::new();
                    matches!(
                        self.walk(
                            place,
                            NONE,
                            facts,
                            prefix,
                            Ns::Type,
                            false,
                            &mut guard,
                            &mut steps
                        ),
                        Some(Step::Module(_))
                    )
                }
            };
            if !named || !self.takes_expr(name, g.count as usize, g.arg as usize, g.items) {
                return false;
            }
            guard = g.parent;
        }
        true
    }

    /// Whether a `use` in scope at a place binds `name` to a name of another crate.
    fn imports_external(&self, place: Place, name: u32) -> bool {
        let facts = self.file_of(place.module);
        let mut scope = place.scope;
        loop {
            let uses = facts.uses_named(scope, name);
            let first = (uses.as_ptr() as usize - facts.uses.as_ptr() as usize) / size_of::<Use>();
            for (k, u) in uses.iter().enumerate() {
                let at = Place {
                    module: place.module,
                    scope,
                };
                let key = (self.module(place.module).file, (first + k) as u32, Ns::Type);
                let step = self.import(at, facts, u, key, Ns::Type, &mut Guard::default());
                if !matches!(
                    step,
                    None | Some(Step::Module(_) | Step::Unknown(Reason::Macro))
                ) {
                    return true;
                }
            }
            let s = facts.scopes[scope as usize];
            if s.module {
                return false;
            }
            scope = s.parent;
        }
    }

    /// Whether every `macro_rules!` named `name` in the repository takes argument `arg` of a
    /// call with `count` arguments as an expression of the place of the call. With `items`, the
    /// call is among items.
    fn takes_expr(&self, name: &str, count: usize, arg: usize, items: bool) -> bool {
        let fits = Cell::new(false);
        let every = self.laid.every_rule(name, |facts, rule| {
            let args = facts.rule_args(rule);
            let kind = match rule.rest {
                Rest::Opaque | Rest::Items => return false,
                // The rule does not take a call of that many arguments.
                Rest::End if args.len() != count => return true,
                Rest::Any(_) if args.len() > count => return true,
                Rest::End => args.get(arg).copied(),
                Rest::Any(k) => Some(args.get(arg).copied().unwrap_or(k)),
            };
            fits.set(true);
            kind == Some(ArgKind::Expr) || (items && kind == Some(ArgKind::Beside))
        });
        every && fits.get()
    }

    fn outcome(&self, step: Step) -> Outcome {
        match step {
            Step::Def(id, _) => Outcome::Resolved(id),
            Step::TraitFn(id) => Outcome::Dispatch(id),
            Step::Module(m) => match self.module(m).decl {
                NO_DEF => Outcome::Root(self.module(m).krate),
                decl => Outcome::Resolved(decl),
            },
            Step::External(_) => Outcome::External,
            Step::Unknown(r) => Outcome::Unknown(r),
        }
    }

    /// Walks a path from a place. Pushes the step after each segment, and returns the last
    /// one, or `None` if the last segment names nothing in `ns`. With `import`, the path is
    /// a `use` leaf: its last segment names only what the importing module can see, because
    /// an import takes a name in each namespace where it is visible.
    #[allow(clippy::too_many_arguments)]
    fn walk(
        &self,
        place: Place,
        within: u32,
        facts: &'w Facts,
        path: PathRef,
        ns: Ns,
        import: bool,
        guard: &mut Guard<'w>,
        steps: &mut Vec<Step>,
    ) -> Option<Step> {
        let segs = facts.segs(path);
        let fail = |steps: &mut Vec<Step>, reason| {
            steps.push(Step::Unknown(reason));
            Some(Step::Unknown(reason))
        };
        if path.flags & OPAQUE != 0 || segs.is_empty() {
            return fail(steps, Reason::Opaque);
        }
        if path.flags & HEAD_BOUND != 0 {
            return fail(steps, Reason::Bound);
        }
        if guard.scopes.len() + guard.uses.len() > MAX_DEPTH {
            return fail(steps, Reason::Depth);
        }
        let seg_ns = |i: usize| if i + 1 == segs.len() { ns } else { Ns::Type };
        let name = |s: &Seg| facts.name(s.name);
        let mut step = self.head(
            place,
            within,
            name(&segs[0]),
            path.flags & ABSOLUTE != 0,
            seg_ns(0),
            guard,
        )?;
        steps.push(step);
        for (i, seg) in segs.iter().enumerate().skip(1) {
            let via = (import && i + 1 == segs.len()).then_some(place.module);
            step = match self.member(step, name(seg), seg_ns(i), via, guard) {
                Found::Is(s) => s,
                Found::Not { shadow: true } => Step::External(Ext::Other),
                Found::Not { shadow: false } if i + 1 == segs.len() => return None,
                Found::Not { shadow: false } => Step::Unknown(Reason::NotFound),
            };
            steps.push(step);
        }
        Some(step)
    }

    /// The step of a path's first segment.
    fn head(
        &self,
        place: Place,
        within: u32,
        name: &'w str,
        absolute: bool,
        ns: Ns,
        guard: &mut Guard<'w>,
    ) -> Option<Step> {
        let module = self.module(place.module);
        if absolute {
            // `::name` is a crate.
            return (ns == Ns::Type).then(|| self.extern_crate(module.krate, name, false));
        }
        Some(match name {
            "crate" => self.root(module.krate),
            "self" => Step::Module(place.module),
            "super" => self.parent(place.module),
            "Self" => self.self_type(place, within),
            _ => self.in_scopes(place, name, ns, guard),
        })
    }

    fn root(&self, krate: u32) -> Step {
        match self.laid.roots[krate as usize] {
            NONE => Step::Unknown(Reason::ModuleFile),
            m => Step::Module(m),
        }
    }

    fn parent(&self, m: u32) -> Step {
        match self.module(m).parent {
            NONE => Step::Unknown(Reason::NotFound),
            p => Step::Module(p),
        }
    }

    /// What `Self` names in the owner `within`.
    fn self_type(&self, place: Place, within: u32) -> Step {
        if within == NONE {
            return Step::Unknown(Reason::SelfType);
        }
        let file = self.module(place.module).file;
        let owner = &self.facts(file).owners[within as usize];
        match owner.kind {
            OwnerKind::Impl => {
                let at = Place {
                    module: place.module,
                    scope: owner.scope,
                };
                self.type_of(at, NONE, owner.self_path)
            }
            _ => Step::Def(
                DefId {
                    file,
                    def: owner.def,
                },
                place.module,
            ),
        }
    }

    /// The definition that a type's path names at a place, aliases followed.
    fn type_of(&self, place: Place, within: u32, path: PathRef) -> Step {
        if path.len == 0 {
            return Step::Unknown(Reason::SelfType);
        }
        let facts = self.file_of(place.module);
        let mut guard = Guard::default();
        let step = self.walk(
            place,
            within,
            facts,
            path,
            Ns::Type,
            false,
            &mut guard,
            &mut Vec::new(),
        );
        self.unalias(step.unwrap_or(Step::Unknown(Reason::NotFound)), &mut guard)
    }

    /// Follows type aliases to the type that they name.
    fn unalias(&self, mut step: Step, guard: &mut Guard<'w>) -> Step {
        for _ in 0..MAX_DEPTH {
            let Step::Def(id, home) = step else {
                return step;
            };
            let facts = self.facts(id.file);
            let def = &facts.defs[id.def as usize];
            if def.kind != Kind::Type {
                return step;
            }
            let target = match facts.types.get(def.ty as usize) {
                Some(t) if t.kind == TyKind::Lambda => &facts.types[facts.kids(t)[0] as usize],
                Some(t) => t,
                None => return Step::Unknown(Reason::Alias),
            };
            if def.owner != NONE || target.kind != TyKind::Path {
                return Step::Unknown(Reason::Alias);
            }
            let at = Place {
                module: home,
                scope: def.scope,
            };
            step = self
                .walk(
                    at,
                    NONE,
                    facts,
                    target.path,
                    Ns::Type,
                    false,
                    guard,
                    &mut Vec::new(),
                )
                .unwrap_or(Step::Unknown(Reason::NotFound));
        }
        Step::Unknown(Reason::Depth)
    }

    /// A name of the extern prelude of a crate. With `shadow`, an external glob import may
    /// bind the name first.
    fn extern_crate(&self, krate: u32, name: &str, shadow: bool) -> Step {
        let layout = &self.laid.loaded.layout;
        match layout.dep(krate, name) {
            Some(DepTarget::Crate(_)) if shadow => Step::Unknown(Reason::ExternalGlob),
            Some(DepTarget::Crate(c)) => self.root(c),
            Some(DepTarget::External) => Step::External(Ext::Dep),
            Some(DepTarget::Unknown) => Step::Unknown(Reason::Dependency),
            None if layout.crates[krate as usize].opaque => Step::Unknown(Reason::Manifest),
            // The standard library, the prelude or the language.
            None => Step::External(match name {
                _ if shadow => Ext::Other,
                "std" | "core" | "alloc" => Ext::Std,
                _ => Ext::std(name),
            }),
        }
    }

    /// A lexical lookup: the scopes from the place out to its module, then the extern prelude.
    fn in_scopes(&self, place: Place, name: &'w str, ns: Ns, guard: &mut Guard<'w>) -> Step {
        let facts = self.file_of(place.module);
        let mut scope = place.scope;
        let mut shadowed = false;
        loop {
            let s = facts.scopes[scope as usize];
            // The items of a template are items of its module: looked up there.
            let found = match s.template {
                true => Found::Not { shadow: false },
                false => self.in_scope(place.module, scope, name, ns, None, guard),
            };
            match found {
                Found::Is(Step::Def(..) | Step::Module(_)) if shadowed => {
                    return Step::Unknown(Reason::ExternalGlob);
                }
                Found::Is(step) => return step,
                Found::Not { shadow } => shadowed |= shadow,
            }
            if s.module {
                break;
            }
            scope = s.parent;
        }
        let krate = self.module(place.module).krate;
        match ns {
            Ns::Type => self.extern_crate(krate, name, shadowed),
            Ns::Value if shadowed => Step::External(Ext::Other),
            Ns::Value => Step::External(Ext::std(name)),
        }
    }

    /// The step of `name` as a member of what `step` names.
    fn member(
        &self,
        step: Step,
        name: &'w str,
        ns: Ns,
        via: Option<u32>,
        guard: &mut Guard<'w>,
    ) -> Found {
        match step {
            Step::Module(m) if name == "super" => Found::Is(self.parent(m)),
            Step::Module(m) => {
                let scope = self.module(m).scope;
                self.in_scope(m, scope, name, ns, via, guard)
            }
            Step::Def(..) => Found::Is(self.assoc(step, name, ns, guard)),
            Step::TraitFn(_) => Found::Is(Step::Unknown(Reason::NotFound)),
            Step::External(e) => Found::Is(Step::External(e.member(name))),
            Step::Unknown(_) => Found::Is(step),
        }
    }

    /// An associated item or a variant of a type or trait.
    fn assoc(&self, step: Step, name: &str, ns: Ns, guard: &mut Guard<'w>) -> Step {
        let (id, home) = match self.unalias(step, guard) {
            Step::Def(id, home) => (id, home),
            other => return other,
        };
        let facts = self.facts(id.file);
        let def = &facts.defs[id.def as usize];
        let held = |owner: u32| {
            let sym = facts.sym(name)?;
            let found = facts.defs_named(owner, facts.owners[owner as usize].scope, sym);
            Some((facts.def_index(found), found.len()))
        };
        let one = |found: Option<(u32, usize)>| match found {
            Some((def, 1)) => Some(Step::Def(DefId { file: id.file, def }, home)),
            Some((_, n)) if n > 1 => Some(Step::Unknown(Reason::Ambiguous)),
            _ => None,
        };
        match def.kind {
            Kind::Trait => match one(held(def.link)) {
                Some(Step::Def(item, _)) if facts.defs[item.def as usize].kind == Kind::Fn => {
                    Step::TraitFn(item)
                }
                Some(step) => step,
                None => Step::Unknown(Reason::TraitItem),
            },
            Kind::Enum | Kind::Struct | Kind::Union => {
                let variant = match def.kind {
                    Kind::Enum => one(held(def.link)),
                    _ => None,
                };
                variant.unwrap_or_else(|| {
                    self.impl_item(id, name, ns, None)
                        .unwrap_or(Step::Unknown(Reason::TraitItem))
                })
            }
            _ => Step::Unknown(Reason::NotFound),
        }
    }

    /// The item `name` of the impls of a type: of its inherent impls, else of its trait
    /// impls. With `method`, only functions that take `self` (or only those that do not).
    /// An impl of a trait with generic arguments does not count: a macro can write another
    /// impl of that trait for the type. An associated type of a trait impl is named by the
    /// trait's declaration of it. `None` if no impl has the item.
    fn impl_item(&self, ty: DefId, name: &str, ns: Ns, method: Option<bool>) -> Option<Step> {
        // Whether a match is in an impl for some arguments of the type only.
        let mut narrow = false;
        // The matches in inherent impls, and those in trait impls; and the ways that the
        // matches of each take `self`, a bit for each [`SelfKind`].
        let mut found: [(Option<Step>, usize); 2] = [(None, 0), (None, 0)];
        let mut selves = [0u8; 2];
        // Whether a match takes a reference to a reference of the type: no step gives it.
        let mut beyond = false;
        for row in self.impls_of(ty) {
            let facts = self.facts(row.file);
            let owner = &facts.owners[row.owner as usize];
            // A path names the items of the type, not those of a reference to it.
            if owner.by_ref && method.is_none() {
                continue;
            }
            // An empty run is a subslice of `defs` too, for `def_index`.
            let own = facts.sym(name).map_or(&facts.defs[..0], |sym| {
                facts.defs_named(row.owner, owner.scope, sym)
            });
            // A trait impl without the item has the default of its trait.
            let (file, defs) = match (own, row.trait_) {
                ([], t) if row.has_trait && t != NO_DEF && ns == Ns::Value => {
                    let tf = self.facts(t.file);
                    let td = &tf.defs[t.def as usize];
                    let named = tf
                        .sym(name)
                        .map(|sym| tf.defs_named(td.link, td.scope, sym));
                    (t.file, named.unwrap_or(&tf.defs[..0]))
                }
                _ => (row.file, own),
            };
            let df = self.facts(file);
            let first = df.def_index(defs);
            for (k, d) in defs.iter().enumerate() {
                let fits = match (ns, d.kind) {
                    (Ns::Value, Kind::Fn) => method.is_none_or(|m| m == (d.flags & METHOD != 0)),
                    (Ns::Value, Kind::Const) => method.is_none(),
                    (Ns::Type, Kind::Type) => true,
                    _ => false,
                };
                if !fits {
                    continue;
                }
                let id = DefId {
                    file,
                    def: first + k as u32,
                };
                let home = if file == row.file { row.module } else { NONE };
                let step = match (row.has_trait, d.kind) {
                    (true, _) if owner.trait_args => Step::Unknown(Reason::TraitItem),
                    (true, Kind::Type) => self.trait_type(row.trait_, name),
                    _ => Step::Def(id, home),
                };
                let slot = &mut found[usize::from(row.has_trait)];
                *slot = (Some(step), slot.1 + 1);
                let takes = through(owner.by_ref, df.self_kind(d));
                beyond |= owner.by_ref && takes == SelfKind::Other;
                selves[usize::from(row.has_trait)] |= 1 << takes as u8;
                narrow |= owner.narrow;
            }
        }
        // The type at the use may have other arguments: then it has the item of another
        // impl, or of what it dereferences to.
        if beyond
            || narrow && (found[0].1 + found[1].1 > 1 || self.deref_impls(ty).next().is_some())
        {
            return Some(Step::Unknown(Reason::Ambiguous));
        }
        // rustc tries the receiver by value, by `&`, then by `&mut`, and at each step the
        // inherent methods first: the inherent one is taken for certain only if the trait's
        // takes `self` the same way. A path has no such steps.
        let same_step = selves[0] == selves[1] && selves[0] != 1 << SelfKind::Other as u8;
        match found {
            [(Some(step), 1), (None, _)] | [(None, _), (Some(step), 1)] => Some(step),
            [(Some(step), 1), _] if method.is_none() || same_step => Some(step),
            [(None, _), (None, _)] => None,
            _ => Some(Step::Unknown(Reason::Ambiguous)),
        }
    }

    /// The declaration of the associated type `name` in a trait of the repository.
    fn trait_type(&self, trait_: DefId, name: &str) -> Step {
        if trait_ == NO_DEF {
            return Step::Unknown(Reason::TraitItem);
        }
        let facts = self.facts(trait_.file);
        let def = &facts.defs[trait_.def as usize];
        let found = match facts.sym(name) {
            Some(sym) if def.kind == Kind::Trait => facts.defs_named(def.link, def.scope, sym),
            _ => &[],
        };
        match found {
            [d] if d.kind == Kind::Type => Step::Def(
                DefId {
                    file: trait_.file,
                    def: facts.def_index(found),
                },
                NONE,
            ),
            _ => Step::Unknown(Reason::TraitItem),
        }
    }

    /// The lookup of a name in one scope of a module's file: its items, then its named
    /// imports, then its globs. With `via`, the lookup is a glob import from that module, and
    /// only names that it can see count.
    fn in_scope(
        &self,
        m: u32,
        scope: u32,
        name: &'w str,
        ns: Ns,
        via: Option<u32>,
        guard: &mut Guard<'w>,
    ) -> Found {
        let key = (m, scope, name, ns);
        if guard.scopes.contains(&key) {
            return Found::Not { shadow: false };
        }
        if guard.scopes.len() + guard.uses.len() > MAX_DEPTH {
            return Found::Is(Step::Unknown(Reason::Depth));
        }
        guard.scopes.push(key);
        let found = self.in_scope_once(m, scope, name, ns, via, guard);
        guard.scopes.pop();
        found
    }

    fn in_scope_once(
        &self,
        m: u32,
        scope: u32,
        name: &'w str,
        ns: Ns,
        via: Option<u32>,
        guard: &mut Guard<'w>,
    ) -> Found {
        let module = self.module(m);
        let facts = self.facts(module.file);
        let visible = |vis: Vis| match via {
            Some(from) => self.visible(vis, m, from),
            None => Some(true),
        };
        // The scope, and for a module the braces of the macro calls that hold items of it.
        let hosted = match facts.scopes[scope as usize].module {
            true => facts.templates_of(scope),
            false => &[],
        };
        let laid = self.laid;
        let accepted = |t: &&Template| !laid.rejected(module.file, t.scope);
        // A macro call that is not read as items may declare any name: in the module, or in
        // the braces of a call that is.
        let hidden = facts.scopes[scope as usize].macros
            || hosted.iter().any(|t| {
                laid.rejected(module.file, t.scope) || facts.scopes[t.scope as usize].macros
            })
            || (facts.block_calls_of(scope).iter())
                .any(|c| laid.declares_in_block(facts.name(c.name), name));
        let members =
            || std::iter::once(scope).chain(hosted.iter().filter(accepted).map(|t| t.scope));
        let mut bound: Option<Step> = None;
        if let Some(sym) = facts.sym(name) {
            // The braces of a call that is not read as items name it: the macro may declare
            // it there, as the `cfg` twin of an item that is read.
            let unread = hosted
                .iter()
                .filter(|t| laid.rejected(module.file, t.scope));
            let twin = |t: &Template| {
                !facts.defs_named(NONE, t.scope, sym).is_empty()
                    || !facts.uses_named(t.scope, sym).is_empty()
            };
            if unread.into_iter().any(twin) {
                return Found::Is(Step::Unknown(Reason::Macro));
            }
            for scope in members() {
                let defs = facts.defs_named(NONE, scope, sym);
                let first = facts.def_index(defs);
                for (k, d) in defs.iter().enumerate() {
                    let fits = match ns {
                        Ns::Type => matches!(
                            d.kind,
                            Kind::Mod
                                | Kind::Struct
                                | Kind::Enum
                                | Kind::Union
                                | Kind::Trait
                                | Kind::Type
                        ),
                        Ns::Value => {
                            matches!(d.kind, Kind::Fn | Kind::Const | Kind::Static)
                                || (d.kind == Kind::Struct && d.flags & CTOR != 0)
                        }
                    };
                    if !fits {
                        continue;
                    }
                    let id = DefId {
                        file: module.file,
                        def: first + k as u32,
                    };
                    match visible(d.vis) {
                        Some(false) => {}
                        None => merge(&mut bound, Step::Unknown(Reason::Visibility)),
                        Some(true) if d.kind == Kind::Mod => merge(&mut bound, self.child(m, id)),
                        Some(true) => merge(&mut bound, Step::Def(id, m)),
                    }
                }
            }
            // An item hides no import of the braces of another call: the two are `cfg` twins.
            // A module does: `mod name; pub use name::name;` imports a function, and to ask
            // what that import names as a type would ask for the module again.
            let imports = match bound {
                None => true,
                Some(Step::Module(_)) => false,
                Some(_) => !hosted.is_empty(),
            };
            for scope in members() {
                if imports {
                    let uses = facts.uses_named(scope, sym);
                    let first =
                        (uses.as_ptr() as usize - facts.uses.as_ptr() as usize) / size_of::<Use>();
                    for (k, u) in uses.iter().enumerate() {
                        if visible(u.vis) == Some(false) {
                            continue;
                        }
                        let at = Place { module: m, scope };
                        let key = (module.file, (first + k) as u32, ns);
                        if let Some(step) = self.import(at, facts, u, key, ns, guard) {
                            let step = match visible(u.vis) {
                                None => Step::Unknown(Reason::Visibility),
                                _ => step,
                            };
                            merge(&mut bound, step);
                        }
                    }
                }
            }
        }
        if let Some(step) = bound {
            return Found::Is(step);
        }
        if hidden {
            return Found::Is(Step::Unknown(Reason::Macro));
        }
        // Globs. A name that one glob gives for certain is the answer; where two give
        // different items, a use of the name does not compile.
        let (mut given, mut unknown, mut shadow): (Option<Step>, Option<Reason>, bool) =
            (None, None, false);
        for scope in members() {
            let globs = facts.uses_named(scope, NONE);
            let first = (globs.as_ptr() as usize - facts.uses.as_ptr() as usize) / size_of::<Use>();
            for (k, u) in globs.iter().enumerate() {
                if visible(u.vis) != Some(true) {
                    continue;
                }
                let at = Place { module: m, scope };
                let key = (module.file, (first + k) as u32, Ns::Type);
                // A glob whose own path is being resolved gives it no name: the least fixpoint.
                if guard.uses.contains(&key) {
                    continue;
                }
                let found = match self.import(at, facts, u, key, Ns::Type, guard) {
                    Some(Step::Module(g)) => {
                        let s = self.module(g).scope;
                        self.in_scope(g, s, name, ns, Some(m), guard)
                    }
                    Some(Step::Def(id, home)) => match self.variant(id, home, name) {
                        Some(step) => Found::Is(step),
                        None => Found::Not { shadow: false },
                    },
                    Some(Step::External(_)) => Found::Not { shadow: true },
                    Some(Step::TraitFn(_)) => Found::Not { shadow: false },
                    Some(Step::Unknown(r)) => Found::Is(Step::Unknown(r)),
                    None => Found::Is(Step::Unknown(Reason::Glob)),
                };
                match found {
                    Found::Is(Step::Unknown(r)) => unknown = Some(unknown.unwrap_or(r)),
                    Found::Is(step) => merge(&mut given, step),
                    Found::Not { shadow: s } => shadow |= s,
                }
            }
        }
        match (given, unknown) {
            (Some(step), _) => Found::Is(step),
            // The unknown glob may bind the name: `Glob`, whatever stopped the lookup there.
            (None, Some(_)) => Found::Is(Step::Unknown(Reason::Glob)),
            (None, None) => Found::Not { shadow },
        }
    }

    /// The variant `name` of an enum, for a glob import of the enum.
    fn variant(&self, id: DefId, home: u32, name: &str) -> Option<Step> {
        let facts = self.facts(id.file);
        let def = &facts.defs[id.def as usize];
        if def.kind != Kind::Enum {
            return None;
        }
        let found = facts.defs_named(def.link, def.scope, facts.sym(name)?);
        match found.len() {
            0 => None,
            1 => Some(Step::Def(
                DefId {
                    file: id.file,
                    def: facts.def_index(found),
                },
                home,
            )),
            _ => Some(Step::Unknown(Reason::Ambiguous)),
        }
    }

    /// What a `use` leaf names in `ns`. `None` if it names nothing there, or if this import
    /// is already being resolved.
    fn import(
        &self,
        at: Place,
        facts: &'w Facts,
        u: &Use,
        key: (u32, u32, Ns),
        ns: Ns,
        guard: &mut Guard<'w>,
    ) -> Option<Step> {
        if guard.uses.contains(&key) {
            return None;
        }
        guard.uses.push(key);
        let step = self.walk(at, NONE, facts, u.path, ns, true, guard, &mut Vec::new());
        guard.uses.pop();
        step
    }

    /// The module of a `mod` item of the module `m`.
    fn child(&self, m: u32, decl: DefId) -> Step {
        let children = &self.laid.children;
        match children.binary_search_by(|c| (c.0, c.1).cmp(&(m, decl))) {
            Ok(i) => Step::Module(children[i].2),
            Err(_) => Step::Unknown(Reason::ModuleFile),
        }
    }

    /// Whether a name with visibility `vis` in module `owner` can be seen from module `from`.
    /// `None` if that is not known.
    fn visible(&self, vis: Vis, owner: u32, from: u32) -> Option<bool> {
        let same_crate = self.module(owner).krate == self.module(from).krate;
        let within = |top: u32| {
            let mut m = from;
            while m != NONE {
                if m == top {
                    return true;
                }
                m = self.module(m).parent;
            }
            false
        };
        match vis {
            Vis::Pub => Some(true),
            Vis::Crate => Some(same_crate),
            Vis::Private => Some(same_crate && within(owner)),
            Vis::Super => Some(same_crate && within(self.module(owner).parent)),
            Vis::In if same_crate => None,
            Vis::In => Some(false),
        }
    }

    /// The outcome of a method call and the type of its value: exact where the syntax gives
    /// the type of the receiver.
    fn call(&self, module: u32, site: &Site, depth: u32) -> (Outcome, Type) {
        let facts = self.file_of(module);
        let name = facts.name(facts.segs(site.path)[0].name);
        match site.recv {
            Recv::Expr(e) if depth <= MAX_TYPE_DEPTH => {
                let recv = self.eval_expr(module, site.within, e, depth + 1);
                let place = Place {
                    module,
                    scope: site.scope,
                };
                self.method_on(place, recv, name, depth + 1)
            }
            _ => (Outcome::Unknown(Reason::Method), Type::UNKNOWN),
        }
    }

    /// The method `name` of a value of type `t` at `place`: inherent, then of a trait impl,
    /// then of what the type dereferences to.
    fn method_on(&self, place: Place, mut t: Type, name: &str, depth: u32) -> (Outcome, Type) {
        let unknown = (Outcome::Unknown(Reason::Method), Type::UNKNOWN);
        let open = |names: &[String]| names.binary_search_by(|n| n.as_str().cmp(name)).is_ok();
        // How many references the receiver is behind, at most.
        let mut refs = 0;
        for _ in 0..MAX_DEPTH {
            let (id, home) = match (t.peel(), t.core) {
                (Some((Wrap::Ref, inner)), _) => {
                    refs += 1;
                    t = inner;
                    continue;
                }
                (Some((w @ (Wrap::Box | Wrap::Rc | Wrap::Arc | Wrap::Pin), inner)), _) => {
                    // The pointer has the traits of the standard library that the type has,
                    // as `Iterator` for `Box<I>`: found before the type's own methods.
                    let given =
                        matches!(t.core, Core::Def(id, _) if self.given_selves(id, name) != 0);
                    if POINTER_METHODS.contains(&name)
                        || given
                        || self.loose(name, Loose::Boxed, None)
                    {
                        // `Box<T>` is `Clone` only if `T` is: else the clone is of what `T`
                        // dereferences to.
                        let keeps = w != Wrap::Box || self.cloned(t);
                        let same = if name == "clone" && keeps {
                            t
                        } else {
                            Type::UNKNOWN
                        };
                        return (Outcome::Unknown(Reason::Method), same);
                    }
                    t = inner;
                    continue;
                }
                // A method of the standard library, unless a trait of the repository has it.
                (Some(_), _) | (None, Core::Foreign) if open(self.open_methods) => return unknown,
                (Some((w, inner)), _) => return (Outcome::External, std_method(w, inner, t, name)),
                (None, Core::Foreign) => return (Outcome::External, Type::UNKNOWN),
                (None, Core::Unknown) => return unknown,
                (None, Core::Traits { place, within, ty }) => {
                    return self.bound_method(place, within, ty, name, depth);
                }
                (None, Core::Def(id, home)) => (id, home),
            };
            let facts = self.facts(id.file);
            let def = &facts.defs[id.def as usize];
            if def.kind == Kind::Trait {
                // `self.m()` in the trait itself names the method of the trait or of a
                // supertrait.
                return match self.bound_trait_method(vec![(id, home)], Vec::new(), name) {
                    Some((m, home)) => (Outcome::Resolved(m), self.returns(m, home, depth)),
                    None => unknown,
                };
            }
            match self.impl_item(id, name, Ns::Value, Some(true)) {
                Some(Step::Def(m, _))
                    if self.has_twin(m)
                        || self.yields(id, m, name, refs)
                        || self.outrun(id, m, name)
                        || self.unscoped(place, id, m, name)
                        || self.loose(name, Loose::Any, Some(id)) =>
                {
                    return unknown;
                }
                Some(Step::Def(m, at)) => {
                    return (Outcome::Resolved(m), self.returns(m, at, depth));
                }
                Some(Step::Unknown(Reason::Ambiguous)) => {
                    return (Outcome::Unknown(Reason::Ambiguous), Type::UNKNOWN);
                }
                Some(_) => return unknown,
                None => {}
            }
            // No impl has it: a derive, a blanket impl, or the target of `Deref`.
            let same = matches!(name, "clone" | "to_owned");
            match self.deref_target(id, depth) {
                // A type that is not `Clone` has the clone of what it dereferences to.
                _ if same && self.cloned(t) => return (Outcome::Unknown(Reason::Method), t),
                _ if same => return unknown,
                Some(target)
                    if !POINTER_METHODS.contains(&name)
                        && !open(self.open_methods)
                        && self.given_selves(id, name) == 0 =>
                {
                    t = target;
                }
                _ => return unknown,
            }
        }
        unknown
    }

    /// Whether a clone of `t` is of type `t`: it is unless the type may not be `Clone` and
    /// dereferences to another, or has another method `clone` of the repository.
    fn cloned(&self, t: Type) -> bool {
        !matches!(t.core, Core::Def(id, _) if self.deref_impls(id).next().is_some()
            || self.impl_item(id, "clone", Ns::Value, Some(true)).is_some())
    }

    /// The method `name` that the trait itself declares.
    fn trait_method(&self, trait_: DefId, name: &str) -> Option<DefId> {
        let facts = self.facts(trait_.file);
        let def = &facts.defs[trait_.def as usize];
        let found = facts.defs_named(def.link, def.scope, facts.sym(name)?);
        match found {
            [d] if def.kind == Kind::Trait && d.kind == Kind::Fn && d.flags & METHOD != 0 => {
                Some(DefId {
                    file: trait_.file,
                    def: facts.def_index(found),
                })
            }
            _ => None,
        }
    }

    /// A method call on a value of some type with the traits of the row `ty`: a dispatch to
    /// the one trait of them that declares the method.
    fn bound_method(
        &self,
        place: Place,
        within: u32,
        ty: u32,
        name: &str,
        depth: u32,
    ) -> (Outcome, Type) {
        match self.bound_trait_method(Vec::new(), vec![(place, within, ty)], name) {
            Some((m, home)) => (Outcome::Dispatch(m), self.returns(m, home, depth)),
            None => (Outcome::Unknown(Reason::Method), Type::UNKNOWN),
        }
    }

    /// The method `name` of a type that has the repository traits `traits` and those of the
    /// [`TyKind::Traits`] rows `rows`, with their supertraits. `None` unless one trait
    /// declares it and no other trait may: a trait of another crate, or a blanket impl of
    /// the standard library, as `Into::into(self)`, which rustc may find first.
    fn bound_trait_method(
        &self,
        mut traits: Vec<(DefId, u32)>,
        mut rows: Vec<(Place, u32, u32)>,
        name: &str,
    ) -> Option<(DefId, u32)> {
        if std_selves(name, str::is_empty) != 0 {
            return None;
        }
        let mut seen: Vec<DefId> = Vec::new();
        // The method, and the trait that declares it.
        let mut found: Option<((DefId, u32), DefId)> = None;
        loop {
            while let Some((place, within, ty)) = rows.pop() {
                let facts = self.file_of(place.module);
                let row = facts.types.get(ty as usize)?;
                for &kid in facts.kids(row).iter().filter(|&&k| k != NONE) {
                    let path = facts.types[kid as usize].path;
                    let last = facts.segs(path).last().map(|s| facts.name(s.name));
                    match self.type_of(place, within, path) {
                        Step::Def(id, home)
                            if self.facts(id.file).defs[id.def as usize].kind == Kind::Trait =>
                        {
                            traits.push((id, home));
                        }
                        Step::External(Ext::Std | Ext::Other)
                            if last.is_some_and(|t| std_lacks(t, name)) => {}
                        _ => return None,
                    }
                }
            }
            let Some((id, home)) = traits.pop() else {
                // A loose impl may give the type a method of the name, unless it is an impl
                // of the same trait: then it is the same method.
                return found
                    .filter(|&(_, t)| !self.loose_beside(name, Loose::Callable, t))
                    .map(|(m, _)| m);
            };
            if seen.contains(&id) {
                continue;
            }
            if seen.len() > MAX_DEPTH {
                return None;
            }
            seen.push(id);
            if let Some(m) = self.trait_method(id, name) {
                if found.is_some() {
                    return None;
                }
                found = Some(((m, home), id));
            }
            let def = &self.facts(id.file).defs[id.def as usize];
            if def.ty != NONE && home != NONE {
                let at = Place {
                    module: home,
                    scope: def.scope,
                };
                rows.push((at, def.link, def.ty));
            }
        }
    }

    /// The type of a call of the function `f`, which the module `home` holds.
    fn returns(&self, f: DefId, home: u32, depth: u32) -> Type {
        let def = &self.facts(f.file).defs[f.def as usize];
        if home == NONE || def.kind != Kind::Fn {
            return Type::UNKNOWN;
        }
        let at = Place {
            module: home,
            scope: def.scope,
        };
        let ty = self.eval_ty(at, def.owner, def.ty, &[], false, depth + 1);
        match def.flags & ASYNC {
            0 => ty,
            _ => ty.wrap(Wrap::Future),
        }
    }

    /// Whether a method may yield to an impl of a trait for a reference to the type, as
    /// `impl<T: Trait> Trait for &T` of another crate or of the repository, or `Iterator` for
    /// `&mut I`: rustc takes the first type of the receiver's dereferences that has the
    /// method. `refs` is how many references the receiver is behind, at most.
    fn yields(&self, ty: DefId, method: DefId, name: &str, refs: u32) -> bool {
        let facts = self.facts(method.file);
        let def = &facts.defs[method.def as usize];
        let of_trait = self.loose(name, Loose::Ref, Some(ty))
            || self.given_selves(ty, name) != 0
            || facts
                .owners
                .get(def.owner as usize)
                .is_some_and(|o| o.has_trait || o.kind == OwnerKind::Trait);
        let within = match self.receiver(ty, method) {
            SelfKind::Ref | SelfKind::Mut => 1,
            SelfKind::Value | SelfKind::Other => 0,
        };
        of_trait && refs > within
    }

    /// Whether an impl of the repository for a type that is not one of its definitions has
    /// a method `name`, is at least as loose as `least`, and may be for the type `ty`.
    fn loose(&self, name: &str, least: Loose, ty: Option<DefId>) -> bool {
        let from = self
            .loose_methods
            .partition_point(|m| m.name.as_str() < name);
        let named = self.loose_methods[from..]
            .iter()
            .take_while(|m| m.name == name);
        named.into_iter().any(|m| {
            m.loose <= least
                && match (ty, m.needs) {
                    (None, _) | (_, NO_DEF) => true,
                    (Some(ty), needs) => {
                        self.impls_of(ty).any(|r| r.trait_ == needs)
                            || self
                                .loose_methods
                                .iter()
                                .any(|l| l.loose == Loose::Any && l.of == needs)
                    }
                }
        })
    }

    /// Whether [`Resolver::loose`] holds for an impl of a trait other than `trait_`.
    fn loose_beside(&self, name: &str, least: Loose, trait_: DefId) -> bool {
        let from = self
            .loose_methods
            .partition_point(|m| m.name.as_str() < name);
        let named = self.loose_methods[from..].iter();
        named
            .take_while(|m| m.name == name)
            .any(|m| m.loose <= least && m.of != trait_)
    }

    /// Whether a blanket impl's bounds, the row `bounds`, hold only for a closure or a
    /// function, and a trait of the repository that they need, or [`NO_DEF`].
    fn blanket_bounds(&self, place: Place, bounds: u32) -> (bool, DefId) {
        let facts = self.file_of(place.module);
        let Some(row) = facts.types.get(bounds as usize) else {
            return (false, NO_DEF);
        };
        let mut found = (false, NO_DEF);
        for &kid in facts.kids(row).iter().filter(|&&k| k != NONE) {
            let path = facts.types[kid as usize].path;
            let last = facts.segs(path).last().map(|s| facts.name(s.name));
            if matches!(last, Some("Fn" | "FnMut" | "FnOnce")) {
                found.0 = true;
            }
            if let Step::Def(id, _) = self.type_of(place, NONE, path)
                && self.facts(id.file).defs[id.def as usize].kind == Kind::Trait
            {
                found.1 = id;
            }
        }
        found
    }

    /// The ways that a method `name` that the standard library gives the type `ty` takes
    /// `self`: by a blanket impl, a derive, or a trait that the type has an impl of.
    fn given_selves(&self, ty: DefId, name: &str) -> u8 {
        std_selves(name, |t| {
            GIVEN_TRAITS.contains(&t)
                || self
                    .impls_of(ty)
                    .any(|row| self.outer_trait(row) == Some(t))
        })
    }

    /// Whether a method of the standard library may come before the method `m` of the type
    /// `ty`: one of its name that takes `self` in another way, so at another step.
    fn outrun(&self, ty: DefId, m: DefId, name: &str) -> bool {
        let own = 1 << self.receiver(ty, m) as u8;
        self.given_selves(ty, name) & !own != 0
    }

    /// How the method `m` of an impl for `ty`, or the default of its trait, takes `ty`.
    fn receiver(&self, ty: DefId, m: DefId) -> SelfKind {
        let facts = self.facts(m.file);
        let def = &facts.defs[m.def as usize];
        let Some(owner) = facts.owners.get(def.owner as usize) else {
            return facts.self_kind(def);
        };
        let by_ref = match owner.kind {
            OwnerKind::Trait => {
                let of = DefId {
                    file: m.file,
                    def: owner.def,
                };
                self.impls_of(ty)
                    .any(|r| r.trait_ == of && self.facts(r.file).owners[r.owner as usize].by_ref)
            }
            _ => owner.by_ref,
        };
        through(by_ref, facts.self_kind(def))
    }

    /// Whether the method `m` of a trait impl for the type `ty` may not be the one at
    /// `place`: its trait may be out of scope there, and the type has another method of the
    /// name, through `Deref` or from the standard library.
    fn unscoped(&self, place: Place, ty: DefId, m: DefId, name: &str) -> bool {
        let facts = self.facts(m.file);
        let owner = facts.defs[m.def as usize].owner;
        let Some(row) = self
            .impls_of(ty)
            .find(|r| r.has_trait && (r.file, r.owner) == (m.file, owner))
        else {
            return false;
        };
        let Some(last) = facts.segs(facts.owners[owner as usize].trait_path).last() else {
            return true;
        };
        let trait_name = facts.name(last.name);
        let mut guard = Guard::default();
        let in_scope = match (
            row.trait_,
            self.in_scopes(place, trait_name, Ns::Type, &mut guard),
        ) {
            (NO_DEF, _) if PRELUDE_TRAITS.contains(&trait_name) => true,
            (NO_DEF, Step::External(Ext::Std | Ext::Dep)) => true,
            (id, Step::Def(found, _)) => id == found,
            _ => false,
        };
        let other = std_selves(name, |t| {
            t != trait_name
                && (GIVEN_TRAITS.contains(&t)
                    || self.impls_of(ty).any(|r| self.outer_trait(r) == Some(t)))
        });
        !in_scope && (other != 0 || self.deref_impls(ty).next().is_some())
    }

    /// Whether a macro call of the function's file may declare a function of its name: in
    /// tokens that are not read, or in braces that are not items for certain.
    fn has_twin(&self, f: DefId) -> bool {
        let facts = self.facts(f.file);
        let name = facts.defs[f.def as usize].name;
        facts.macro_fns.binary_search(&name).is_ok()
            || self.twins.binary_search(&(f.file, name)).is_ok()
    }

    /// The impls whose self type is the definition `ty`.
    fn impls_of(&self, ty: DefId) -> impl Iterator<Item = &'w ImplRow> {
        let from = self.impls.partition_point(|i| i.ty < ty);
        self.impls[from..].iter().take_while(move |i| i.ty == ty)
    }

    /// The name of the trait of an impl of a trait of another crate.
    fn outer_trait(&self, row: &ImplRow) -> Option<&'w str> {
        let facts = self.facts(row.file);
        let path = facts.owners[row.owner as usize].trait_path;
        let last = facts.segs(path).last()?;
        (row.has_trait && row.trait_ == NO_DEF).then(|| facts.name(last.name))
    }

    /// The impls of `Deref` for a type.
    fn deref_impls(&self, ty: DefId) -> impl Iterator<Item = &'w ImplRow> {
        self.impls_of(ty)
            .filter(|row| self.outer_trait(row) == Some("Deref"))
    }

    /// The type that `Deref` gives a struct, enum or union, if it has one impl of it.
    fn deref_target(&self, ty: DefId, depth: u32) -> Option<Type> {
        let mut targets = self.deref_impls(ty).filter_map(|row| {
            let facts = self.facts(row.file);
            let owner = &facts.owners[row.owner as usize];
            let target = facts.defs_named(row.owner, owner.scope, facts.sym("Target")?);
            let at = Place {
                module: row.module,
                scope: owner.scope,
            };
            match target {
                [d] if d.kind == Kind::Type => {
                    Some(self.eval_ty(at, row.owner, d.ty, &[], false, depth + 1))
                }
                _ => None,
            }
        });
        match (targets.next(), targets.next()) {
            (Some(t), None) => Some(t),
            _ => None,
        }
    }

    /// The type of the field `name` of a value of type `t`.
    fn field_of(&self, mut t: Type, name: &str, depth: u32) -> Type {
        for _ in 0..MAX_DEPTH {
            let (id, home) = match (t.peel(), t.core) {
                (Some((Wrap::Ref | Wrap::Box | Wrap::Rc | Wrap::Arc | Wrap::Pin, inner)), _) => {
                    t = inner;
                    continue;
                }
                (None, Core::Def(id, home)) => (id, home),
                _ => break,
            };
            let facts = self.facts(id.file);
            let def = &facts.defs[id.def as usize];
            let fields = match (def.kind, facts.sym(name)) {
                (Kind::Struct | Kind::Union, Some(sym)) => {
                    facts.defs_named(def.link, def.scope, sym)
                }
                _ => &[],
            };
            let at = Place {
                module: home,
                scope: def.scope,
            };
            match (fields, self.deref_target(id, depth)) {
                ([field], _) => {
                    return self.eval_ty(at, def.link, field.ty, &[], false, depth + 1);
                }
                ([], Some(target)) => t = target,
                _ => break,
            }
        }
        Type::UNKNOWN
    }

    /// The type of `*value` for a value of type `t`.
    fn deref(&self, t: Type, depth: u32) -> Type {
        match (t.peel(), t.core) {
            (Some((Wrap::Ref | Wrap::Ptr | Wrap::Box | Wrap::Rc | Wrap::Arc, inner)), _) => inner,
            (Some((Wrap::Pin, inner)), _) => inner.peel().map_or(Type::UNKNOWN, |p| p.1),
            (Some(_), _) => Type::UNKNOWN,
            // A reference that the syntax does not show: a binding of a pattern.
            (None, Core::Def(id, _)) if self.deref_target(id, depth).is_none() => t,
            (None, Core::Foreign) => t,
            (None, _) => Type::UNKNOWN,
        }
    }

    /// The struct, enum, union or trait that a step names, as a type. A variant gives its
    /// enum.
    fn nominal(&self, step: Step) -> Type {
        let Step::Def(id, home) = self.unalias(step, &mut Guard::default()) else {
            return Type::UNKNOWN;
        };
        let facts = self.facts(id.file);
        let def = &facts.defs[id.def as usize];
        match def.kind {
            Kind::Struct | Kind::Enum | Kind::Union | Kind::Trait => Type::of(Core::Def(id, home)),
            Kind::Variant => {
                let of = DefId {
                    file: id.file,
                    def: facts.owners[def.owner as usize].def,
                };
                Type::of(Core::Def(of, home))
            }
            _ => Type::UNKNOWN,
        }
    }

    /// The type that the row `ty` of the file of `place` names there. `env` gives the types
    /// of the parameters of the alias that the row is the target of. With `own`, the row is
    /// read inside the item that declares its generic parameters, where a parameter is a type
    /// with its bounds; else the row is of a definition that is used elsewhere, and a
    /// parameter is a type of that use.
    fn eval_ty(
        &self,
        place: Place,
        within: u32,
        ty: u32,
        env: &[(u32, Type)],
        own: bool,
        depth: u32,
    ) -> Type {
        let facts = self.file_of(place.module);
        let Some(row) = facts
            .types
            .get(ty as usize)
            .filter(|_| depth <= MAX_TYPE_DEPTH)
        else {
            return Type::UNKNOWN;
        };
        let kids = facts.kids(row);
        let kid = |k: Option<&u32>| match k {
            Some(&k) => self.eval_ty(place, within, k, env, own, depth + 1),
            None => Type::UNKNOWN,
        };
        let segs = facts.segs(row.path);
        match row.kind {
            TyKind::Ref => kid(kids.first()).wrap(Wrap::Ref),
            TyKind::Ptr => kid(kids.first()).wrap(Wrap::Ptr),
            TyKind::Seq => kid(kids.first()).wrap(Wrap::Slice),
            TyKind::Traits => Type::of(Core::Traits { place, within, ty }),
            TyKind::Param if own => Type::of(Core::Traits { place, within, ty }),
            TyKind::Param | TyKind::Lambda => Type::UNKNOWN,
            TyKind::Path if row.path.flags & HEAD_BOUND != 0 => match segs {
                [s] => env
                    .iter()
                    .find(|e| e.0 == s.name)
                    .map_or(Type::UNKNOWN, |e| e.1),
                _ => Type::UNKNOWN,
            },
            TyKind::Path => {
                let mut guard = Guard::default();
                let mut steps = Vec::new();
                let last = self.walk(
                    place,
                    within,
                    facts,
                    row.path,
                    Ns::Type,
                    false,
                    &mut guard,
                    &mut steps,
                );
                let (id, home) = match last {
                    Some(Step::Def(id, home)) => (id, home),
                    Some(Step::External(Ext::Wrap(w))) => return kid(kids.first()).wrap(w),
                    Some(Step::External(_)) if kids.is_empty() => return Type::of(Core::Foreign),
                    _ => return Type::UNKNOWN,
                };
                let f = self.facts(id.file);
                let def = &f.defs[id.def as usize];
                let own = matches!(segs, [s] if facts.name(s.name) == "Self");
                match (def.kind, f.types.get(def.ty as usize)) {
                    (Kind::Struct | Kind::Enum | Kind::Union, _) => Type::of(Core::Def(id, home)),
                    (Kind::Trait, _) if own => Type::of(Core::Def(id, home)),
                    (Kind::Type, Some(target)) if def.owner == NONE && home != NONE => {
                        let (params, body) = match target.kind {
                            TyKind::Lambda => (f.segs(target.path), f.kids(target)[0]),
                            _ => (&[][..], def.ty),
                        };
                        // An alias used with other arguments than it has parameters keeps
                        // its parameters unknown.
                        let given: Vec<(u32, Type)> = params
                            .iter()
                            .zip(kids)
                            .filter(|_| params.len() == kids.len())
                            .map(|(p, k)| (p.name, kid(Some(k))))
                            .collect();
                        let at = Place {
                            module: home,
                            scope: def.scope,
                        };
                        self.eval_ty(at, NONE, body, &given, own, depth + 1)
                    }
                    _ => Type::UNKNOWN,
                }
            }
        }
    }

    /// The type of the value that the row `expr` of the module's file stands for.
    fn eval_expr(&self, module: u32, within: u32, expr: u32, depth: u32) -> Type {
        let facts = self.file_of(module);
        let Some(&e) = facts
            .exprs
            .get(expr as usize)
            .filter(|_| depth <= MAX_TYPE_DEPTH)
        else {
            return Type::UNKNOWN;
        };
        let sub = |x: u32| self.eval_expr(module, within, x, depth + 1);
        match e.kind {
            ExprKind::SelfType => self.nominal(self.self_type(Place { module, scope: 0 }, within)),
            // `self` of `&self` is a reference to `Self`, and `Self` of an impl for `&Type` is
            // a reference too.
            ExprKind::SelfValue => {
                let mut t = self.nominal(self.self_type(Place { module, scope: 0 }, within));
                let of_ref = (facts.owners.get(within as usize))
                    .is_some_and(|o| o.kind == OwnerKind::Impl && o.by_ref);
                for _ in 0..e.a + u32::from(of_ref) {
                    t = t.wrap(Wrap::Ref);
                }
                t
            }
            ExprKind::Literal => Type::of(Core::Foreign),
            ExprKind::Typed => {
                let at = Place { module, scope: e.b };
                self.eval_ty(at, within, e.a, &[], true, depth + 1)
            }
            ExprKind::Path | ExprKind::Call | ExprKind::Record => self.path_type(module, e, depth),
            ExprKind::Method => self.call(module, &facts.sites[e.a as usize], depth + 1).1,
            ExprKind::Field => self.field_of(sub(e.a), facts.name(e.b), depth),
            ExprKind::Ref => sub(e.a).wrap(Wrap::Ref),
            ExprKind::Deref => self.deref(sub(e.a), depth),
            ExprKind::Try => match sub(e.a).peel() {
                Some((Wrap::Option | Wrap::Result, t)) => t,
                _ => Type::UNKNOWN,
            },
            ExprKind::Await => match sub(e.a).peel() {
                Some((Wrap::Future, t)) => t,
                _ => Type::UNKNOWN,
            },
            ExprKind::Elem => {
                let list = sub(e.a);
                // An element of a reference to a list is a reference.
                let by_ref = matches!(list.peel(), Some((Wrap::Ref, _)));
                match list.unref().peel() {
                    Some((Wrap::Vec | Wrap::Slice | Wrap::Iter | Wrap::Option, t)) if by_ref => {
                        t.wrap(Wrap::Ref)
                    }
                    Some((Wrap::Vec | Wrap::Slice | Wrap::Iter | Wrap::Option, t)) => t,
                    _ => Type::UNKNOWN,
                }
            }
            ExprKind::Payload => {
                let (last, _) = self.site_steps(module, &facts.sites[e.b as usize], Ns::Value);
                // The binding is a reference if the pattern matches through one, or has
                // `ref`: the type has that reference.
                let field = match (last, sub(e.a).unref().peel()) {
                    (Some(Step::External(Ext::Some)), Some((Wrap::Option, t)))
                    | (Some(Step::External(Ext::Ok)), Some((Wrap::Result, t))) => t,
                    // `Variant(x)` and `Struct(x)` of the repository: the type of the field.
                    (Some(Step::Def(id, home)), _) if home != NONE => {
                        let f = self.facts(id.file);
                        let def = &f.defs[id.def as usize];
                        let at = Place {
                            module: home,
                            scope: def.scope,
                        };
                        match def.kind {
                            Kind::Variant if def.ty != NONE => {
                                self.eval_ty(at, def.owner, def.ty, &[], false, depth + 1)
                            }
                            Kind::Struct => {
                                self.field_of(Type::of(Core::Def(id, home)), "0", depth)
                            }
                            _ => Type::UNKNOWN,
                        }
                    }
                    _ => Type::UNKNOWN,
                };
                field.wrap(Wrap::Ref)
            }
        }
    }

    /// The steps of a site's path in `ns`, and the last of them.
    fn site_steps(&self, module: u32, site: &Site, ns: Ns) -> (Option<Step>, Vec<Step>) {
        let place = Place {
            module,
            scope: site.scope,
        };
        let mut steps = Vec::new();
        let facts = self.file_of(module);
        let mut guard = Guard::default();
        let last = self.walk(
            place,
            site.within,
            facts,
            site.path,
            ns,
            false,
            &mut guard,
            &mut steps,
        );
        (last, steps)
    }

    /// The type of the value of a path, of a call of it, or of a struct literal of it.
    fn path_type(&self, module: u32, e: Expr, depth: u32) -> Type {
        let facts = self.file_of(module);
        let site = &facts.sites[e.a as usize];
        let ns = match e.kind {
            ExprKind::Record => Ns::Type,
            _ => Ns::Value,
        };
        let (last, steps) = self.site_steps(module, site, ns);
        let arg = || self.eval_expr(module, site.within, e.b, depth + 1);
        let name = facts.segs(site.path).last().map(|s| facts.name(s.name));
        let before = steps.len().checked_sub(2).map(|i| steps[i]);
        match (e.kind, last) {
            (ExprKind::Record, Some(step)) => self.nominal(step),
            (ExprKind::Call, Some(Step::External(Ext::Some))) => arg().wrap(Wrap::Option),
            (ExprKind::Call, Some(Step::External(Ext::Ok))) => arg().wrap(Wrap::Result),
            // `Box::new(x)`, `Arc::new(x)`, `Box::pin(x)`.
            (ExprKind::Call, Some(Step::External(_))) => match (before, name) {
                (Some(Step::External(Ext::Wrap(w))), Some("new"))
                    if matches!(w, Wrap::Box | Wrap::Rc | Wrap::Arc) =>
                {
                    arg().wrap(w)
                }
                (Some(Step::External(Ext::Wrap(w))), Some("pin"))
                    if matches!(w, Wrap::Box | Wrap::Rc | Wrap::Arc) =>
                {
                    arg().wrap(w).wrap(Wrap::Pin)
                }
                _ => Type::UNKNOWN,
            },
            (_, Some(Step::Def(id, home))) => {
                let f = self.facts(id.file);
                let def = &f.defs[id.def as usize];
                let at = Place {
                    module: home,
                    scope: def.scope,
                };
                match (e.kind, def.kind) {
                    (ExprKind::Call, Kind::Fn) => self.returns(id, home, depth),
                    (ExprKind::Path, Kind::Const | Kind::Static) if home != NONE => {
                        self.eval_ty(at, def.owner, def.ty, &[], false, depth + 1)
                    }
                    (_, Kind::Struct | Kind::Variant) => self.nominal(Step::Def(id, home)),
                    _ => Type::UNKNOWN,
                }
            }
            _ => Type::UNKNOWN,
        }
    }
}

/// How a method of an impl takes the type of the impl, `Type`: `self` of an impl for `&Type`
/// takes it by reference, and `&self` of it takes `&&Type`, which is [`SelfKind::Other`].
fn through(by_ref: bool, kind: SelfKind) -> SelfKind {
    match (by_ref, kind) {
        (false, kind) => kind,
        (true, SelfKind::Value) => SelfKind::Ref,
        (true, _) => SelfKind::Other,
    }
}

/// The names of the methods of an owner: an impl or a trait.
fn fn_names(facts: &Facts, owner: u32) -> Vec<&str> {
    let key = |o: u32| o.wrapping_add(1);
    let from = facts.defs.partition_point(|d| key(d.owner) < key(owner));
    let owned = facts.defs[from..].iter().take_while(|d| d.owner == owner);
    owned
        .filter(|d| d.kind == Kind::Fn && d.flags & METHOD != 0)
        .map(|d| facts.name(d.name))
        .collect()
}

/// Adds a binding of one name: two bindings that differ leave the name ambiguous.
fn merge(bound: &mut Option<Step>, step: Step) {
    *bound = Some(match *bound {
        None => step,
        Some(b) if b == step => b,
        Some(_) => Step::Unknown(Reason::Ambiguous),
    })
}

/// A site's kind as text.
pub fn kind_str(kind: SiteKind) -> &'static str {
    match kind {
        SiteKind::Call => "call",
        SiteKind::Value => "value",
        SiteKind::Type => "type",
        SiteKind::Method => "method",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tables_of_names_are_sorted() {
        assert!(
            STD_METHODS
                .windows(2)
                .all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1))
        );
        assert!(std_selves("into", |t| t.is_empty()) == 1 << SelfKind::Value as u8);
    }
}
