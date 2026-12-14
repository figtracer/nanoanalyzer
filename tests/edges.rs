//! Resolved edges: each resolution rule, each `unknown` case, the queries, and the cost of an
//! edit.

use std::{fs, process::Command};

use nanoanalyzer::{
    edges,
    facts::{self, Facts},
    macros::Macros,
    resolve::{Outcome, World},
    source::GitSource,
    store::Store,
    symtree::Index,
    worker::Worker,
};
use tempfile::TempDir;

/// A throwaway git repository with its own store.
struct Repo {
    dir: TempDir,
    store: TempDir,
}

const MANIFEST: &str = "[package]\nname = \"k\"\nedition = \"2021\"\n";

impl Repo {
    fn new(files: &[(&str, &str)]) -> Repo {
        let repo = Repo {
            dir: TempDir::new().unwrap(),
            store: TempDir::new().unwrap(),
        };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.commit(files);
        repo
    }

    /// One crate `k` with these files under `src/`.
    fn krate(files: &[(&str, &str)]) -> Repo {
        let mut all = vec![("Cargo.toml".to_string(), MANIFEST)];
        all.extend(files.iter().map(|(p, t)| (format!("src/{p}"), *t)));
        let all: Vec<(&str, &str)> = all.iter().map(|(p, t)| (p.as_str(), *t)).collect();
        Repo::new(&all)
    }

    fn commit(&self, files: &[(&str, &str)]) {
        for (path, text) in files {
            let p = self.dir.path().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", "c"]);
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(self.dir.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn index(&self) -> Index<GitSource> {
        Index::new(
            GitSource::open(self.dir.path()).unwrap(),
            Store::open(self.store.path()),
        )
    }

    fn world_of(&self, ix: &mut Index<GitSource>) -> World {
        World::build(ix, &self.git(&["rev-parse", "HEAD^{tree}"])).unwrap()
    }

    fn world(&self) -> World {
        self.world_of(&mut self.index())
    }
}

fn outcome_text(world: &World, outcome: Outcome) -> String {
    match outcome {
        Outcome::Resolved(id) => world.path_of(id),
        Outcome::Dispatch(id) => format!("dispatch {}", world.path_of(id)),
        Outcome::Root(k) => format!("crate {}", world.laid.loaded.layout.crates[k as usize].name),
        Outcome::External => "external".to_string(),
        Outcome::Unknown(r) => format!("unknown: {}", r.as_str()),
    }
}

/// What each occurrence of `name` in `path` names, in file order: sites, then `use` leaves.
fn named(world: &World, path: &str, name: &str) -> Vec<String> {
    let file = world
        .files()
        .iter()
        .position(|f| f.path == path)
        .unwrap_or_else(|| panic!("no file {path}")) as u32;
    let mut out = Vec::new();
    edges::occurrences(world, file..file + 1, Some(&[name.to_string()]), |o| {
        out.push(outcome_text(world, o.outcome));
    });
    assert!(!out.is_empty(), "no occurrence of {name} in {path}");
    out
}

/// What the one occurrence of `name` in `path` names.
fn one(world: &World, path: &str, name: &str) -> String {
    let all = named(world, path, name);
    assert_eq!(all.len(), 1, "{name} in {path}: {all:?}");
    all.into_iter().next().unwrap()
}

#[test]
fn a_module_with_a_cfg_attr_path_is_where_its_one_file_is() {
    // serde_core: `#[cfg_attr(docsrs, path = "core/de.rs")] pub mod de;`, where only
    // `de.rs` exists: rustc reads it in either build. With two `cfg_attr` paths, the file
    // depends on the build.
    let w = Repo::krate(&[
        (
            "lib.rs",
            "#[cfg_attr(docsrs, path = \"core/de.rs\")]\npub mod de;\n\
             #[cfg_attr(a, path = \"x.rs\")]\n#[cfg_attr(not(a), path = \"y.rs\")]\nmod two;\n\
             fn f() { de::in_de(); two::y(); }\n",
        ),
        ("de.rs", "pub fn in_de() {}\n"),
        ("y.rs", "pub fn y() {}\n"),
    ])
    .world();
    assert_eq!(one(&w, "src/lib.rs", "in_de"), "k::de::in_de");
    assert_ne!(one(&w, "src/lib.rs", "y"), "k::two::y");
}

#[test]
fn module_tree_from_mod_declarations() {
    let w = Repo::krate(&[
        (
            "lib.rs",
            "mod flat; mod nested; mod inline { pub mod deep; pub fn in_inline() {} }\n\
             #[path = \"odd/place.rs\"] mod moved;\n\
             mod both; mod gone;\n\
             fn calls() { flat::in_flat(); nested::in_nested(); nested::child::in_child();\n\
             inline::in_inline(); inline::deep::in_deep(); moved::in_moved();\n\
             moved::beside::in_beside(); both::in_both(); gone::in_gone(); }\n",
        ),
        ("flat.rs", "pub fn in_flat() {}\n"),
        ("nested/mod.rs", "pub mod child; pub fn in_nested() {}\n"),
        ("nested/child.rs", "pub fn in_child() {}\n"),
        ("inline/deep.rs", "pub fn in_deep() {}\n"),
        ("odd/place.rs", "pub mod beside; pub fn in_moved() {}\n"),
        ("odd/beside.rs", "pub fn in_beside() {}\n"),
        ("both.rs", "pub fn in_both() {}\n"),
        ("both/mod.rs", "pub fn in_both() {}\n"),
    ])
    .world();
    let at = |name| one(&w, "src/lib.rs", name);
    assert_eq!(at("in_flat"), "k::flat::in_flat");
    assert_eq!(at("in_nested"), "k::nested::in_nested");
    assert_eq!(at("in_child"), "k::nested::child::in_child");
    assert_eq!(at("in_inline"), "k::inline::in_inline");
    assert_eq!(at("in_deep"), "k::inline::deep::in_deep");
    assert_eq!(at("in_moved"), "k::moved::in_moved");
    // A file loaded by `#[path]` owns its directory.
    assert_eq!(at("in_beside"), "k::moved::beside::in_beside");
    // Two files for one module, and no file: the module is unknown.
    assert_eq!(at("in_both"), "unknown: module file not found");
    assert_eq!(at("in_gone"), "unknown: module file not found");
}

#[test]
fn mod_declarations_in_the_braces_of_a_macro_call() {
    let w = Repo::krate(&[
        (
            "lib.rs",
            "cfg_a! { pub mod gated; mod twin; }\ncfg_b! { pub(crate) mod twin; mod inline { } }\n\
             cfg_c! { #[path = \"elsewhere.rs\"] mod moved; }\n\
             fn f() { gated::in_gated(); twin::in_twin(); moved::in_moved(); other(); }\n",
        ),
        ("gated.rs", "pub fn in_gated() { crate::f(); }\n"),
        ("twin.rs", "pub fn in_twin() { super::f(); }\n"),
        ("moved.rs", "pub fn in_moved() { crate::f(); }\n"),
    ])
    .world();
    let at = |name| one(&w, "src/lib.rs", name);
    assert_eq!(at("in_gated"), "k::gated::in_gated");
    // Declared twice for one file: one module.
    assert_eq!(at("in_twin"), "k::twin::in_twin");
    // An attribute may put the file elsewhere: the module is unknown, and so is its file.
    assert_eq!(at("in_moved"), "unknown: module file not found");
    assert_eq!(one(&w, "src/moved.rs", "f"), "unknown: file in no crate");
    // The macro may declare any other name.
    assert_eq!(at("other"), "unknown: macro in scope");
    assert_eq!(one(&w, "src/gated.rs", "f"), "k::f");
    assert_eq!(one(&w, "src/twin.rs", "f"), "k::f");
}

#[test]
fn a_file_that_is_not_mod_rs_owns_a_directory_of_its_name() {
    let w = Repo::krate(&[
        ("lib.rs", "mod a; fn f() { a::b::in_b(); }\n"),
        ("a.rs", "pub mod b;\n"),
        ("a/b.rs", "pub fn in_b() { super::super::f(); self::local(); crate::a::b::local(); }\nfn local() {}\n"),
    ])
    .world();
    assert_eq!(one(&w, "src/lib.rs", "in_b"), "k::a::b::in_b");
    assert_eq!(one(&w, "src/a/b.rs", "f"), "k::f");
    assert_eq!(named(&w, "src/a/b.rs", "local"), ["k::a::b::local"; 2]);
}

#[test]
fn use_trees_renames_and_reexports() {
    let w = Repo::krate(&[
        (
            "lib.rs",
            "mod a; mod b;\n\
             use a::{one, inner::{self, two as second}};\n\
             use b::{reexported, chained, Globbed};\n\
             fn f() { one(); second(); inner::two(); reexported(); chained(); Globbed::make(); }\n",
        ),
        (
            "a.rs",
            "pub fn one() {}\npub mod inner { pub fn two() {} }\npub fn origin() {}\n\
             pub struct Globbed;\nimpl Globbed { pub fn make() {} }\n",
        ),
        (
            "b.rs",
            "pub use crate::a::origin as reexported;\npub use self::reexported as chained;\n\
             pub use super::a::*;\n",
        ),
    ])
    .world();
    let at = |name| named(&w, "src/lib.rs", name);
    assert_eq!(at("one"), ["k::a::one"; 2]);
    assert_eq!(at("second"), ["k::a::inner::two"]);
    // The call, then the `use` leaf, which names the function too.
    assert_eq!(at("two"), ["k::a::inner::two"; 2]);
    assert_eq!(at("reexported"), ["k::a::origin"; 2]);
    assert_eq!(at("chained"), ["k::a::origin"; 2]);
    assert_eq!(at("make"), ["k::a::Globbed::make"]);
    assert_eq!(at("Globbed"), ["k::a::Globbed"; 2]);
}

#[test]
fn globs_see_only_what_is_visible_and_yield_to_items() {
    let w = Repo::krate(&[
        (
            "lib.rs",
            "mod a; mod b; mod c;\n\
             use a::*; use b::*;\n\
             fn shadowed() {}\n\
             fn f() { open(); hidden(); shadowed(); twice(); same(); }\n",
        ),
        (
            "a.rs",
            "pub fn open() {}\nfn hidden() {}\npub fn shadowed() {}\npub fn twice() {}\n\
             pub use crate::c::same;\n",
        ),
        ("b.rs", "pub fn twice() {}\npub use crate::c::same;\n"),
        ("c.rs", "pub fn same() {}\n"),
    ])
    .world();
    let at = |name| one(&w, "src/lib.rs", name);
    assert_eq!(at("open"), "k::a::open");
    // A private function is not imported by the glob: the name is not of this crate.
    assert_eq!(at("hidden"), "external");
    assert_eq!(at("shadowed"), "k::shadowed");
    assert_eq!(at("twice"), "unknown: several definitions");
    assert_eq!(at("same"), "k::c::same");
}

#[test]
fn a_child_module_globs_the_private_items_of_its_parent() {
    let w = Repo::krate(&[(
        "lib.rs",
        "fn private() {}\nenum E { Var, Other(u8) }\n\
         mod tests { use super::*; use super::E::*; fn t() { private(); Var; Other(1); } }\n",
    )])
    .world();
    assert_eq!(one(&w, "src/lib.rs", "private"), "k::private");
    assert_eq!(one(&w, "src/lib.rs", "Var"), "k::E::Var");
    assert_eq!(one(&w, "src/lib.rs", "Other"), "k::E::Other");
}

#[test]
fn block_scopes_shadow_the_module() {
    let w = Repo::krate(&[(
        "lib.rs",
        "mod a { pub fn target() {} pub fn other() {} }\n\
         fn target() {}\n\
         fn by_use() { use a::target; target(); }\n\
         fn by_item() { fn target() {} target(); }\n\
         fn by_module() { target(); { use a::other; other(); } }\n",
    )])
    .world();
    // The line of the definition that each occurrence names: the calls in `by_use`, `by_item`
    // and `by_module`, then the `use` leaf.
    let mut lines = Vec::new();
    edges::occurrences(&w, 0..1, Some(&["target".to_string()]), |o| {
        let Outcome::Resolved(id) = o.outcome else {
            panic!("{:?}", o.outcome)
        };
        lines.push(w.def(id).line);
    });
    assert_eq!(lines, [1, 4, 2, 1]);
    assert_eq!(named(&w, "src/lib.rs", "other"), ["k::a::other"; 2]);
}

const WORKSPACE: &[(&str, &str)] = &[
    (
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"lib-one\", \"two\"]\n\
         [workspace.package]\nedition = \"2021\"\n\
         [workspace.dependencies]\nlib-one = { path = \"lib-one\" }\nregistry = \"1\"\n",
    ),
    (
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nedition.workspace = true\n\
         [dependencies]\nlib-one.workspace = true\nregistry.workspace = true\n\
         renamed = { path = \"../two\", package = \"two\" }\n",
    ),
    (
        "lib-one/Cargo.toml",
        "[package]\nname = \"lib-one\"\nedition = \"2021\"\n[lib]\nname = \"one\"\n",
    ),
    (
        "two/Cargo.toml",
        "[package]\nname = \"two\"\nedition = \"2021\"\n",
    ),
    (
        "lib-one/src/lib.rs",
        "pub fn in_one() {}\npub(crate) fn crate_only() {}\n",
    ),
    ("two/src/lib.rs", "pub fn in_two() {}\n"),
    ("app/src/lib.rs", "pub fn in_app() {}\n"),
    (
        "app/src/main.rs",
        "extern crate one as uno;\nuse one::*;\n\
         fn main() { one::in_one(); ::one::in_one(); uno::in_one(); renamed::in_two();\n\
         app::in_app(); registry::in_registry(); std::mem::drop(1); crate_only(); two::in_two(); }\n",
    ),
];

#[test]
fn paths_into_the_crates_of_the_repository() {
    let w = Repo::new(WORKSPACE).world();
    let at = |name| named(&w, "app/src/main.rs", name);
    // By the library's name, by `::`, and by an `extern crate` rename.
    assert_eq!(at("in_one"), ["one::in_one"; 3]);
    assert_eq!(at("uno"), ["crate one"]);
    assert_eq!(at("in_two")[0], "two::in_two");
    // A binary names its package's library.
    assert_eq!(at("in_app"), ["app::in_app"]);
    assert_eq!(at("in_registry"), ["external"]);
    assert_eq!(at("drop"), ["external"]);
    // `pub(crate)` does not cross the crate boundary through a glob.
    assert_eq!(at("crate_only"), ["external"]);
    // `two` is a dependency only under the name `renamed`.
    assert_eq!(at("in_two")[1], "external");
}

#[test]
fn associated_items_variants_and_aliases() {
    let w = Repo::krate(&[(
        "lib.rs",
        "pub struct S;\nimpl S { pub const LIMIT: u8 = 1; pub fn make() -> S { Self::helper(); S }\n\
         fn helper() {} }\n\
         pub enum E { Unit, Tuple(u8), Rec { x: u8 } }\n\
         impl E { fn build() -> Self { Self::Unit } }\n\
         type Alias = S;\ntype Tup = (S, S);\n\
         fn f() { S::make(); S::LIMIT; E::Tuple(1); E::Rec { x: 1 }; E::build(); Alias::make();\n\
         Tup::nothing(); }\n",
    )])
    .world();
    let at = |name| named(&w, "src/lib.rs", name);
    assert_eq!(at("make"), ["k::S::make"; 2]);
    assert_eq!(at("helper"), ["k::S::helper"]);
    assert_eq!(at("LIMIT"), ["k::S::LIMIT"]);
    assert_eq!(at("Unit"), ["k::E::Unit"]);
    assert_eq!(at("Tuple"), ["k::E::Tuple"]);
    assert_eq!(at("Rec"), ["k::E::Rec"]);
    assert_eq!(at("build"), ["k::E::build"]);
    assert_eq!(at("nothing"), ["unknown: type alias"]);
}

#[test]
fn trait_items() {
    let w = Repo::krate(&[(
        "lib.rs",
        "pub trait Shape { type Unit; fn area(&self) -> u8; fn name() -> u8 { Self::helper() }\n\
         fn helper() -> u8 { 0 } }\n\
         #[derive(Default)]\npub struct Sq;\n\
         impl Shape for Sq { type Unit = u8; fn area(&self) -> Self::Unit { 1 } }\n\
         impl From<u8> for Sq { fn from(_: u8) -> Sq { Sq } }\n\
         impl PartialEq for Sq { fn eq(&self, _: &Sq) -> bool { true } }\n\
         impl From<Sq> for String { fn from(_: Sq) -> String { String::new() } }\n\
         fn f(s: &Sq) { Shape::area(s); Sq::name(); Sq::default(); Sq::from(1); Sq::eq(s, s); }\n\
         fn g() { String::from(Sq); Into::into(Sq); String::with_capacity(1); }\n",
    )])
    .world();
    let at = |name| named(&w, "src/lib.rs", name);
    // Through the trait's path, the trait's function: which impl runs is not in the path.
    assert_eq!(at("area"), ["dispatch k::Shape::area"]);
    assert_eq!(at("helper"), ["dispatch k::Shape::helper"]);
    // `Self::Unit` in a trait impl is the trait's associated type.
    assert_eq!(at("Unit"), ["k::Shape::Unit"]);
    // A default function that the impl does not write is the trait's; a derived one is
    // unknown.
    assert_eq!(at("name"), ["k::Shape::name"]);
    assert_eq!(at("default"), ["unknown: trait or derived item"]);
    // An impl of a trait with generic arguments: a macro can write another one.
    // `String::from` may be the impl of the repository for the type of another crate.
    assert_eq!(at("from"), ["unknown: trait or derived item"; 2]);
    assert_eq!(at("into"), ["external"]);
    assert_eq!(at("with_capacity"), ["external"]);
    // The one impl of a trait without arguments that has the function.
    assert_eq!(at("eq"), ["k::Sq::eq"]);
}

#[test]
fn unknown_is_never_a_guess() {
    let w = Repo::krate(&[
        (
            "lib.rs",
            "mod macros; mod cfgs; mod orphan_user;\n\
             pub fn target() {}\npub struct S;\n\
             fn local() { let target = || (); target(); }\n\
             fn generic<T: Default>() { T::default(); }\n\
             fn qualified() { <S as Clone>::clone(&S); }\n\
             fn method(x: Vec<S>, y: impl Fn() -> S) { x.len(); y().size(); }\n",
        ),
        (
            "macros.rs",
            "use super::*;\nmake_items!();\nfn explicit() {}\n\
             fn f() { target(); explicit(); Vec::new(); }\n",
        ),
        (
            "cfgs.rs",
            "#[cfg(unix)] fn twin() {}\n#[cfg(windows)] fn twin() {}\nfn f() { twin(); }\n",
        ),
        ("orphan_user.rs", "fn f() { crate::target(); }\n"),
        ("orphan.rs", "fn f() { crate::target(); }\n"),
    ])
    .world();
    let lib = |name| named(&w, "src/lib.rs", name);
    assert_eq!(lib("target"), ["unknown: generic parameter or local"]);
    assert_eq!(lib("default"), ["unknown: generic parameter or local"]);
    assert_eq!(lib("clone"), ["unknown: qualified path"]);
    // `Vec` is of another crate, and no trait of this one gives it a method.
    assert_eq!(lib("len"), ["external"]);
    assert_eq!(lib("size"), ["unknown: method call"]);
    // A macro call in the module may declare `target` or `Vec`; `explicit` is written.
    assert_eq!(
        one(&w, "src/macros.rs", "target"),
        "unknown: macro in scope"
    );
    assert_eq!(one(&w, "src/macros.rs", "Vec"), "unknown: macro in scope");
    assert_eq!(one(&w, "src/macros.rs", "explicit"), "k::macros::explicit");
    assert_eq!(
        one(&w, "src/cfgs.rs", "twin"),
        "unknown: several definitions"
    );
    assert_eq!(one(&w, "src/orphan_user.rs", "target"), "k::target");
    assert_eq!(
        one(&w, "src/orphan.rs", "target"),
        "unknown: file in no crate"
    );
}

#[test]
fn calls_in_macro_arguments() {
    let w = Repo::krate(&[(
        "lib.rs",
        "pub struct S;\nimpl S { pub fn step(&self) -> u8 { 1 } }\n\
         fn helper(x: u8) -> u8 { x }\nfn name() -> u8 { 1 }\n\
         fn std_macros(s: &S) {\n\
           assert_eq!(helper(1), 1, \"{}\", helper(2));\n\
           println!(\"{name}\", name = helper(3));\n\
           let v = vec![helper(4), s.step()];\n\
           assert!(v.iter().all(|helper| helper(5) == 1));\n\
           let w = vec![helper(6); 2];\n\
           debug_assert!(format!(\"{}\", helper(7)).is_empty());\n\
         }\n\
         fn other_macros() { custom!(helper(8), x.step()); matches!(1, helper(9)); }\n\
         custom! { fn made() { helper(10) } }\n",
    )])
    .world();
    let at = |name| named(&w, "src/lib.rs", name);
    assert_eq!(
        at("helper"),
        [
            "k::helper",                           // assert_eq!(helper(1), ..)
            "k::helper",                           // .., helper(2))
            "k::helper",                           // name = helper(3)
            "k::helper",                           // vec![helper(4), ..]
            "unknown: generic parameter or local", // |helper| helper(5)
            "unknown: macro arguments",            // vec![helper(6); 2] is not a list
            "k::helper",                           // format!(.., helper(7)) in debug_assert!
            "unknown: macro arguments",            // custom!(helper(8), ..)
            "unknown: macro arguments",            // matches!(1, helper(9))
            "unknown: macro arguments",            // custom! { .. helper(10) .. }
        ]
    );
    // `name =` names a format argument, not the function.
    assert!(!w.facts(0).sites.iter().any(|s| {
        let segs = w.facts(0).segs(s.path);
        w.facts(0).name(segs[0].name) == "name"
    }));
    // A receiver with a declared type, inside `vec!`; a method call in another macro.
    assert_eq!(at("step"), ["k::S::step", "unknown: macro arguments"]);
    // Lines, and columns from 0, are those of the file.
    let callers = &edges::refs(&w, "helper", true).targets[0].1;
    let places: Vec<(u32, u32)> = callers.iter().map(|(at, _)| (at.line, at.col)).collect();
    assert_eq!(places, [(6, 11), (6, 31), (7, 26), (8, 13), (11, 28)]);
}

#[test]
fn an_argument_that_a_macro_writes_in_place_is_code() {
    let (w, m) = typed_both(
        "macro_rules! same { ($a:expr, $b:expr $(,)?) => { if $a != $b { panic!() } }; }\n\
         macro_rules! each { ($($x:expr),*) => { [$($x),*] }; }\n\
         macro_rules! made { ($name:ident, $body:expr) => { fn $name() { $body; } }; }\n\
         macro_rules! text { ($a:expr) => { stringify!($a) }; }\n\
         macro_rules! held { ($a:expr) => { { use other::free; $a } }; }\n\
         macro_rules! moved { ($a:expr) => { mod m { fn f() { $a; } } }; }\n\
         macro_rules! dropped { ($a:expr) => { 1 }; }\n\
         macro_rules! rules { (@x $a:expr) => { $a }; ($a:expr) => { $a }; }\n\
         macro_rules! tokens { ($($t:tt)*) => { $($t)* }; }\n\
         macro_rules! two { ($a:expr) => { $a }; }\n\
         mod inner { macro_rules! two { ($a:expr) => { stringify!($a) }; } }\n\
         made!(built, free().go());\n\
         fn f(x: A) {\n  same!(x.go(), free().go());\n  same!(x.me(), each!(x.me(), x.me()),);\n\
           text!(x.b()); held!(x.b()); moved!(x.b()); dropped!(x.b()); rules!(x.b());\n\
           tokens!(x.b()); two!(x.b()); nowhere!(x.b()); same!(x.b());\n}\n",
    );
    assert_eq!(calls(&w, "go"), vec!["k::A::go"; 3]);
    assert_eq!(calls(&w, "free"), vec!["k::free"; 2]);
    assert_eq!(calls(&w, "me"), vec!["k::A::me"; 3]);
    // Not written, not in place, not for certain an expression, or two macros of the name.
    assert_eq!(calls(&w, "b"), vec!["unknown: macro arguments"; 9]);
    // With --macros, expanded where the expansion is certain: `held!`, `rules!`, `tokens!` and the outer
    // `two!` (the one of `inner` is not in scope) call `A::b`; `moved!` puts it where `x` is
    // not; `dropped!` drops it. `text!` gives it to `stringify!`, and `nowhere!` and the
    // `same!` that matches no rule are not expanded.
    assert_eq!(
        calls(&m, "b"),
        [
            "unknown: macro arguments",
            "k::A::b",
            "unknown: method call",
            "k::A::b",
            "k::A::b",
            "k::A::b",
            "unknown: macro arguments",
            "unknown: macro arguments"
        ]
    );
}

#[test]
fn items_in_the_braces_of_a_macro_that_gives_them_back() {
    let w = Repo::krate(&[(
        "lib.rs",
        "macro_rules! cfg_a { ($($item:item)*) => { $( #[cfg(feature = \"a\")] $item )* } }\n\
         macro_rules! odd { ($($item:item)*) => { mod hidden { $($item)* } } }\n\
         cfg_a! {\n  pub fn made() {}\n  pub struct S;\n\
           impl S { pub fn go(&self) { made(); helper(); } }\n\
           pub mod inner { pub fn deep() { super::made(); } }\n  use crate::other::far;\n\
           cfg_a! { fn nested() {} }\n}\n\
         odd! { pub fn lost() { made(); } }\n\
         mod other { pub fn far() {} }\nfn helper() {}\n\
         fn f(s: S) { made(); s.go(); inner::deep(); far(); nested(); lost(); absent(); }\n",
    )])
    .world();
    let at = |name| named(&w, "src/lib.rs", name);
    // In `go`, in `deep`, in the braces of `odd!`, in `f`.
    assert_eq!(
        at("made"),
        ["k::made", "k::made", "unknown: macro arguments", "k::made"]
    );
    assert_eq!(at("helper"), ["k::helper"]);
    assert_eq!(at("go"), ["k::S::go"]);
    assert_eq!(at("deep"), ["k::inner::deep"]);
    assert_eq!(at("far"), ["k::other::far", "k::other::far"]);
    assert_eq!(at("nested"), ["k::nested"]);
    // `odd!` may declare any name.
    assert_eq!(at("lost"), ["unknown: macro in scope"]);
    assert_eq!(at("absent"), ["unknown: macro in scope"]);
}

#[test]
fn a_twin_in_the_braces_of_another_macro_call_makes_the_name_unknown() {
    let w = Repo::krate(&[(
        "lib.rs",
        "macro_rules! cfg_a { ($($item:item)*) => { $( #[cfg(feature = \"a\")] $item )* } }\n\
         macro_rules! cfg_b { ($($item:item)*) => { $( #[cfg(not(feature = \"a\"))] $item )* } }\n\
         macro_rules! via { ($($item:item)*) => { cfg_b! { $($item)* } } }\n\
         mod real { pub struct S; pub fn f() {} }\nmod mock { pub struct S; pub fn f() {} }\n\
         cfg_a! { use real::S; pub fn one() {} pub fn two() {} use real::f; }\n\
         cfg_b! { use mock::S; use mock::f as two; }\n\
         via! { pub fn one() {} }\n\
         fn g(s: S) { one(); two(); f(); }\n",
    )])
    .world();
    // The sites come before the `use` leaves.
    let site = |name| named(&w, "src/lib.rs", name).remove(0);
    // Imported in the braces of two calls.
    assert_eq!(site("S"), "unknown: several definitions");
    // An item in one, an import in the other.
    assert_eq!(site("two"), "unknown: several definitions");
    // `via!` does not give its items back in place, and its braces declare `one` too.
    assert_eq!(site("one"), "unknown: macro in scope");
    assert_eq!(site("f"), "k::real::f");
}

#[test]
fn a_method_with_a_twin_in_the_braces_of_another_macro_call_is_unknown() {
    // tokio's `OpenOptions::custom_flags`: one in `feature! { #![unix] .. }`, one in
    // `cfg_windows! { .. }`.
    let w = typed(
        "macro_rules! cfg_w { ($($item:item)*) => { $( #[cfg(windows)] $item )* } }\n\
         macro_rules! feature {\n\
           (#![$meta:meta] $($item:item)*) => { $( #[cfg($meta)] $item )* }\n}\n\
         pub struct O;\n\
         feature! { #![unix] impl O { pub fn flags(&self) {} } }\n\
         cfg_w! { impl O { pub fn flags(&self) {} pub fn only(&self) {} } }\n\
         fn f(o: O) { o.flags(); o.only(); }\n",
    );
    assert_eq!(calls(&w, "flags"), ["unknown: method call"]);
    assert_eq!(calls(&w, "only"), ["k::O::only"]);
}

#[test]
fn a_trait_method_on_a_reference_to_a_reference_is_unknown() {
    // stateless: `NodeRef::Cached(rlp_node) => rlp_node.encode(out)` with a field `&RlpNode`
    // matched through `&self` calls `<&RlpNode as Encodable>::encode`, an impl of another
    // crate for `&T`, not the impl for `RlpNode`.
    let w = typed(
        "pub trait Enc { fn enc(&self); fn take(self); }\n\
         impl Enc for A { fn enc(&self) {} fn take(self) {} }\n\
         pub enum N<'a> { Cached(&'a A), Own(A) }\n\
         fn f(n: &N, a: A, r: &A, rr: &&A, v: Vec<&A>) {\n\
           match n { N::Cached(x) => x.enc(), N::Own(y) => y.enc() }\n\
           a.enc(); r.enc(); rr.enc(); r.take(); a.take();\n\
           for z in &v { z.enc(); z.go(); }\n  v.first().unwrap().enc();\n}\n",
    );
    let unknown = "unknown: method call".to_string();
    let enc = calls(&w, "enc");
    let hit = enc[2].clone();
    assert!(hit.starts_with("k::A::enc"), "{hit}");
    // `x`, `rr`, `z` and the first of `v` are `&&A`.
    assert_eq!(
        enc,
        [&unknown, &hit, &hit, &hit, &unknown, &unknown, &unknown].map(String::clone)
    );
    // A method that takes `self` is the one of `&A`, if a trait of another crate has it.
    let take = calls(&w, "take");
    assert_eq!(take[0], unknown);
    assert!(take[1].starts_with("k::A::take"), "{}", take[1]);
    // An inherent method is found through any number of references.
    assert_eq!(calls(&w, "go").last().expect("a call"), "k::A::go");
}

#[test]
fn a_module_and_its_function_of_the_same_name_in_the_braces_of_a_macro_call() {
    // tokio: `cfg_io_std! { mod stdin; pub use stdin::{stdin, Stdin}; }`.
    let w = Repo::krate(&[
        (
            "lib.rs",
            "macro_rules! cfg_a { ($($item:item)*) => { $( #[cfg(feature = \"a\")] $item )* } }\n\
             pub mod io { cfg_a! { mod stdin; pub use stdin::{stdin, Stdin}; } }\n\
             use io::{stdin, Stdin};\nfn f() -> Stdin { stdin() }\n",
        ),
        (
            "io/stdin.rs",
            "pub struct Stdin;\npub fn stdin() -> Stdin { Stdin }\n",
        ),
    ])
    .world();
    let found = named(&w, "src/lib.rs", "stdin");
    assert_eq!(found[0], "k::io::stdin::stdin");
    // The module or the function, in the call and in every `use`.
    assert!(
        found.iter().all(|o| o.starts_with("k::io::stdin")),
        "{found:?}"
    );
    assert_eq!(named(&w, "src/lib.rs", "Stdin")[0], "k::io::stdin::Stdin");
}

#[test]
fn a_use_leaf_of_a_name_with_two_types_is_unknown() {
    // tokio's `IoStack`: an enum under one `cfg`, a tuple struct under the other. The leaf
    // names the struct only under that one.
    let w = Repo::krate(&[(
        "lib.rs",
        "mod d {\n  #[cfg(a)] pub enum T { A }\n  #[cfg(not(a))] pub struct T(pub u8);\n}\n\
         use d::T;\n",
    )])
    .world();
    assert_eq!(one(&w, "src/lib.rs", "T"), "unknown: several definitions");
}

#[test]
fn callers_lists_a_function_that_is_named_as_a_value() {
    let w = Repo::krate(&[(
        "lib.rs",
        "fn helper(x: &u8) -> u8 { *x }\n\
         fn run(v: Vec<u8>) { let f = helper; v.iter().map(helper); helper(&1); }\n\
         fn local() { let helper = 1; let _ = helper; }\n",
    )])
    .world();
    let refs = edges::refs(&w, "helper", true);
    let callers: Vec<u32> = refs.targets[0].1.iter().map(|(at, _)| at.col).collect();
    assert_eq!(callers, [59]);
    let unknown: Vec<(u32, u32, &str)> = refs
        .unknown
        .iter()
        .map(|(at, r)| (at.line, at.col, r.as_str()))
        .collect();
    assert_eq!(
        unknown,
        [
            (2, 29, "named as a value, not called"),
            (2, 50, "named as a value, not called")
        ]
    );
    // Every path that names it, called or not.
    assert_eq!(edges::refs(&w, "helper", false).targets[0].1.len(), 3);
}

#[test]
fn callers_lists_an_operator_that_may_call_the_function() {
    // syn: `self.generics == other.generics` calls `eq` of an impl of `PartialEq`.
    let w = Repo::krate(&[(
        "lib.rs",
        "pub struct A(u8);\n\
         impl PartialEq for A { fn eq(&self, o: &A) -> bool { self.0 == o.0 } }\n\
         impl std::ops::Neg for A { type Output = A; fn neg(self) -> A { A(0) } }\n\
         fn f(a: A, b: A) -> bool { let c = -a; c != b }\n",
    )])
    .world();
    let unknown = |name| -> Vec<(u32, u32, &str)> {
        let refs = edges::refs(&w, name, true);
        let all = refs.unknown.iter();
        all.map(|(at, r)| (at.line, at.col, r.as_str())).collect()
    };
    let reason = "operator";
    assert_eq!(unknown("eq"), [(2, 60, reason)]);
    assert_eq!(unknown("neg"), [(4, 35, reason)]);
    assert_eq!(unknown("ne"), [(4, 41, reason)]);
}

#[test]
fn macros_nested_past_the_bound_are_read_as_tokens() {
    let nest = |n: usize| format!("{}helper(){}", "vec![".repeat(n), "]".repeat(n));
    let text = format!(
        "fn helper() -> u8 {{ 1 }}\nfn f() {{ {}; }}\nfn g() {{ {}; }}\n",
        nest(8),
        nest(9)
    );
    let w = Repo::krate(&[("lib.rs", &text)]).world();
    assert_eq!(
        named(&w, "src/lib.rs", "helper"),
        ["k::helper", "unknown: macro arguments"]
    );
}

#[test]
fn a_const_generic_argument_names_the_const() {
    let w = Repo::krate(&[(
        "lib.rs",
        "const LEN: usize = 4;\npub struct Buf<const N: usize>([u8; N]);\n\
         pub struct Holder(Buf<LEN>, Vec<String>);\n",
    )])
    .world();
    // `LEN` is written where a type can be: it is a type first, then a const.
    assert_eq!(one(&w, "src/lib.rs", "LEN"), "k::LEN");
    assert_eq!(one(&w, "src/lib.rs", "String"), "external");
}

#[test]
fn a_trait_function_is_called_through_its_impls() {
    let w = Repo::krate(&[(
        "lib.rs",
        "pub struct S;\npub trait Shape { fn area(&self) -> u8; }\n\
         impl Shape for S { fn area(&self) -> u8 { 1 } }\n\
         fn f(s: &S, d: &dyn Shape) { s.area(); d.area(); S::area(s); }\n",
    )])
    .world();
    let via = |spec| -> Vec<&str> {
        let refs = edges::refs(&w, spec, true);
        assert_eq!(refs.targets.len(), 1);
        refs.targets[0].1.iter().map(|(_, v)| v.as_str()).collect()
    };
    assert_eq!(via("Shape::area"), ["impl", "method", "impl"]);
    // References that are not calls.
    let refs = edges::refs(&w, "Shape", false);
    let paths: Vec<&str> = refs.targets[0].1.iter().map(|(_, v)| v.as_str()).collect();
    assert_eq!(paths, ["path"; 2]);
    assert_eq!(via("S::area"), ["method", "dispatch", "call"]);
}

#[test]
fn a_glob_of_another_crate_may_shadow_a_crate_name() {
    let mut files = WORKSPACE.to_vec();
    files.push((
        "app/src/bin/tool.rs",
        "fn main() { one::in_one(); }\nmod m { use registry::*; fn f() { one::in_one(); Thing::new(); } }\n",
    ));
    let w = Repo::new(&files).world();
    assert_eq!(
        named(&w, "app/src/bin/tool.rs", "in_one"),
        ["one::in_one", "unknown: external glob import"]
    );
    assert_eq!(one(&w, "app/src/bin/tool.rs", "new"), "external");
}

#[test]
fn edition_2015_and_unread_manifests_resolve_nothing() {
    let w = Repo::new(&[
        ("old/Cargo.toml", "[package]\nname = \"old\"\n"),
        ("old/src/lib.rs", "fn target() {}\nfn f() { target(); }\n"),
        (
            "odd/Cargo.toml",
            "[package]\nname = \"odd\"\nedition = \"2021\"\nworkspace = \"..\"\n",
        ),
        (
            "odd/src/lib.rs",
            "fn target() {}\nfn f() { target(); other::g(); }\n",
        ),
    ])
    .world();
    assert_eq!(one(&w, "old/src/lib.rs", "target"), "unknown: edition 2015");
    // What the file itself declares still resolves; a crate name does not.
    assert_eq!(one(&w, "odd/src/lib.rs", "target"), "odd::target");
    assert_eq!(one(&w, "odd/src/lib.rs", "g"), "unknown: manifest not read");
}

#[test]
fn a_use_leaf_takes_only_what_the_importer_can_see() {
    let mut files = WORKSPACE.to_vec();
    files.push((
        "lib-one/src/lib.rs",
        "mod thing { pub fn thing() {} }\npub use thing::thing;\npub fn in_one() {}\n",
    ));
    files.push(("two/src/lib.rs", "use lib_x::thing;\n"));
    files.push((
        "app/src/bin/tool.rs",
        "use one::thing;\nfn main() { thing(); }\n",
    ));
    let w = Repo::new(&files).world();
    // `one::thing` is a private module and a public function: only the function is imported.
    assert_eq!(
        named(&w, "app/src/bin/tool.rs", "thing"),
        ["one::thing::thing"; 2]
    );
}

#[test]
fn method_calls_on_declared_receivers() {
    let w = Repo::krate(&[(
        "lib.rs",
        "pub struct Inner;\nimpl Inner { pub fn poke(&self) {} }\n\
         pub struct S { inner: Inner, boxed: Box<Inner>, shape: Box<dyn Shape> }\n\
         pub trait Shape { fn area(&self) -> u8; }\n\
         impl Shape for S { fn area(&self) -> u8 { 1 } }\n\
         impl Shape for Inner { fn area(&self) -> u8 { 2 } }\n\
         impl S {\n  pub fn run(&self) { self.step(); self.inner.poke(); self.boxed.poke(); self.area(); }\n\
           fn step(&self) {}\n}\n\
         fn by_param(s: &S, d: &dyn Shape, i: impl Shape) { s.step(); d.area(); i.area(); }\n\
         fn by_let() { let s: S = todo!(); s.step(); let t = other(); t.step(); }\n\
         fn twice(s: &S) { s.step(); let s = 1; }\n\
         impl S { fn pinned(self: std::pin::Pin<&mut Self>) { self.step(); } }\n\
         fn other() -> S { todo!() }\n",
    )])
    .world();
    let at = |name| named(&w, "src/lib.rs", name);
    assert_eq!(
        at("step"),
        [
            "k::S::step", // self.step()
            "k::S::step", // s.step() on a parameter
            "k::S::step", // s.step() on a `let` with a type
            "k::S::step", // t.step(): `other` returns `S`
            "k::S::step", // s.step() before another `let s`
            "k::S::step", // self.step() where `self` is `Pin<&mut Self>`
        ]
    );
    // `self.inner` has the declared type `Inner`, and `Box<Inner>` dereferences to it.
    assert_eq!(at("poke"), ["k::Inner::poke", "k::Inner::poke"]);
    assert_eq!(
        at("area"),
        [
            "k::S::area",              // self.area(): the trait impl of `S`
            "dispatch k::Shape::area", // d.area()
            "dispatch k::Shape::area", // i.area()
        ]
    );
    let area = edges::find_defs(&w, "Shape::area")[0];
    let impls: Vec<String> = w.dispatch(area).into_iter().map(|d| w.path_of(d)).collect();
    assert_eq!(impls, ["k::S::area", "k::Inner::area"]);
}

/// A crate whose `lib.rs` is the common types of the receiver tests, then `body`.
fn typed(body: &str) -> World {
    let common = typed_common();
    Repo::krate(&[("lib.rs", &format!("{common}{body}"))]).world()
}

/// The items that [`typed`] puts before its body.
fn typed_common() -> &'static str {
    "pub struct A;\npub struct B { pub a: A }\npub struct T(pub A);\n\
                  impl A {\n  pub fn new() -> Self { A }\n  pub fn go(&self) {}\n\
                    pub fn b(&self) -> B { B { a: A } }\n  pub fn me(&self) -> &A { self }\n}\n\
                  impl B { pub fn make() -> B { B { a: A } } pub fn hit(&self) {} }\n\
                  fn free() -> A { A }\nfn opt() -> Option<A> { None }\n\
                  fn res() -> Result<A, ()> { Err(()) }\nfn list() -> Vec<A> { Vec::new() }\n"
}

/// The world of [`typed`], and the one that `--macros` gives.
fn typed_both(body: &str) -> (World, World) {
    let w = typed(body);
    let common = typed_common();
    let repo = Repo::krate(&[("lib.rs", &format!("{common}{body}"))]);
    let mut ix = repo.index();
    ix.macros = Macros::On;
    (w, repo.world_of(&mut ix))
}

/// The outcomes of the method calls `name` in the body of [`typed`].
fn calls(w: &World, name: &str) -> Vec<String> {
    named(w, "src/lib.rs", name)
}

#[test]
fn a_receiver_has_the_type_of_its_constructor_or_call() {
    let w = typed(
        "fn f(t: T) {\n  let x = A::new(); x.go();\n  let y = B { a: A }; y.hit();\n\
           let z = T(A); z.0.go();\n  free().go();\n  x.b().hit();\n  x.b().a.go();\n\
           x.me().me().go();\n  let w = &x; w.go(); (*w).go();\n  t.0.go();\n  A.go();\n\
           let u = x; u.go();\n  B::make().a.go();\n  (x as A).go();\n}\n",
    );
    assert_eq!(calls(&w, "go"), vec!["k::A::go"; 12]);
    assert_eq!(calls(&w, "hit"), vec!["k::B::hit"; 2]);
    assert_eq!(calls(&w, "me"), vec!["k::A::me"; 2]);
}

#[test]
fn a_receiver_is_seen_through_the_wrappers_of_the_standard_library() {
    let w = typed(
        "use std::{rc::Rc, sync::Arc};\n\
         struct S { a: Arc<A>, b: Box<A>, o: Option<A>, v: Vec<A>, s: [A; 2] }\n\
         fn io() -> std::io::Result<A> { todo!() }\n\
         fn f(s: &S, r: Rc<A>) -> Option<()> {\n  s.a.go(); s.b.go(); r.go();\n\
           opt()?.go(); res().unwrap().go(); io().ok()?.go();\n\
           if let Some(x) = &s.o { x.go(); }\n\
           match res() { Ok(x) => x.go(), Err(e) => e.go() }\n\
           for x in &s.v { x.go(); }\n  for x in s.s.iter().rev() { x.go(); }\n\
           s.v.first().unwrap().go();\n  let _ = |q: &A| q.go();\n\
           let p = Arc::new(A); p.go(); s.a.clone().go();\n\
           while let Some(x) = list().pop() { x.go(); }\n\
           Box::pin(A).go(); Some(A).unwrap().go();\n  s.v.len(); s.a.clone();\n  None\n}\n",
    );
    let mut want = vec!["k::A::go"; 18];
    // The error of a `Result` is not followed.
    want[8] = "unknown: method call";
    assert_eq!(calls(&w, "go"), want);
    assert_eq!(calls(&w, "len"), ["external"]);
    // `Arc` has `clone`, and so may `A`: which one runs is not read from the syntax.
    assert_eq!(calls(&w, "clone"), vec!["unknown: method call"; 2]);
    assert_eq!(calls(&w, "unwrap"), vec!["external"; 3]);
}

#[test]
fn a_pattern_of_a_variant_binds_its_field_and_an_index_gives_an_element() {
    let w = typed(
        "pub enum E { One(A), Two(A, B), Named { a: A }, Gen(Vec<A>) }\n\
         fn f(e: &E, t: T, v: Vec<A>, s: &[B], n: [A; 2]) {\n\
           match e { E::One(x) => x.go(), E::Two(y, _) => y.go(), E::Gen(l) => l[0].go(), _ => {} }\n\
           if let E::One(ref z) = *e { z.go(); }\n  let T(u) = t; u.go();\n\
           v[0].go(); s[1].hit(); n[0].go(); v[..1].go();\n}\n",
    );
    assert_eq!(
        calls(&w, "go"),
        [
            "k::A::go",
            "unknown: method call", // two fields
            "k::A::go",
            "k::A::go",
            "k::A::go",
            "k::A::go",
            "k::A::go",
            "unknown: method call", // a range gives a slice
        ]
    );
    assert_eq!(calls(&w, "hit"), ["k::B::hit"]);
}

#[test]
fn a_bounded_receiver_dispatches_to_the_trait() {
    let w = typed(
        "pub trait Tr { fn m(&self); }\npub trait Other { fn o(&self); }\n\
         impl Tr for A { fn m(&self) {} }\n\
         fn a<X: Tr>(x: X) { x.m(); }\n\
         fn b<X>(x: &X) where X: Tr + Other { x.m(); x.o(); }\n\
         fn c(x: impl Tr + Send, y: &(dyn Tr + Sync), z: Box<dyn Tr>) { x.m(); y.m(); z.m(); }\n\
         fn d<X: Tr>() -> X { todo!() }\nfn e() { d::<A>().m(); }\n\
         struct W<X: Tr> { x: X }\nimpl<X: Tr> W<X> { fn f(&self) { self.x.m(); } }\n\
         impl<X> W<X> where X: Tr { fn g(&self, y: X) where X: Other { y.o(); y.m(); } }\n\
         fn free_param<X>(x: X) { x.m(); }\nfn two<X: Tr + Twin>(x: X) { x.m(); }\n\
         pub trait Twin { fn m(&self); }\n",
    );
    let mut want = vec!["dispatch k::Tr::m"; 8];
    // A return type and a field with a parameter of their definition: the type is the one
    // of the use, `A` in `d::<A>()`.
    want[5] = "unknown: method call";
    want[6] = "unknown: method call";
    // No bound, and two bounds with the method.
    want.extend(["unknown: method call"; 2]);
    assert_eq!(calls(&w, "m"), want);
    assert_eq!(calls(&w, "o"), vec!["dispatch k::Other::o"; 2]);
}

#[test]
fn a_binding_is_the_one_in_scope() {
    let w = typed(
        "fn f(a: A, b: B) {\n  let x = a; x.go();\n  { let x = b; x.hit(); }\n  x.go();\n\
           let x = B::make(); x.hit();\n\
           if let Some(x) = opt() { x.go(); } else { x.hit(); }\n\
           for x in list() { x.go(); }\n  let _ = |x: A| x.go();\n  x.hit();\n\
           match opt() { Some(x) => x.go(), None => x.hit() }\n\
           let x = x.a; x.go();\n  let y = y_later(); fn y_later() -> A { A }\n\
           fn inner() { x.go(); }\n}\n",
    );
    let mut want = vec!["k::A::go"; 7];
    // The bindings of `f` are not in scope in the function inside it.
    want.push("unknown: method call");
    assert_eq!(calls(&w, "go"), want);
    assert_eq!(calls(&w, "hit"), vec!["k::B::hit"; 5]);
}

#[test]
fn deref_aliases_async_and_what_stays_unknown() {
    let w = typed(
        "use std::{ops::Deref, pin::Pin, sync::Arc};\n\
         pub struct P(A);\nimpl Deref for P { type Target = A; fn deref(&self) -> &A { &self.0 } }\n\
         pub trait Ext { fn ext(&self); }\nimpl<X> Ext for X { fn ext(&self) {} }\n\
         impl A { fn ext(&self) {} fn pinned(self: Pin<&mut Self>) { self.go(); }\n\
           fn shared(self: Arc<Self>) { self.go(); } }\n\
         type R<X> = Result<X, ()>;\ntype AA = A;\nfn r() -> R<AA> { todo!() }\n\
         async fn later() -> A { A }\nasync fn g() { later().await.go(); later().go(); }\n\
         fn f(p: P, s: String, n: u8, x: AA) {\n  p.go(); p.b().hit(); p.ext(); p.clone();\n\
           r().unwrap().go(); x.go();\n  s.len(); n.pow(2); \"x\".len(); s.ext();\n\
           let t = (A, A); t.0.go();\n  let c = |q| q; c(A).go();\n}\n",
    );
    let mut want = vec!["k::A::go"; 7];
    // A future has the methods of the traits of other crates only.
    want[3] = "external";
    // A tuple and the value of a closure are not followed.
    want.extend(["unknown: method call"; 2]);
    assert_eq!(calls(&w, "go"), want);
    assert_eq!(calls(&w, "hit"), ["k::B::hit"]);
    // `P` may have `ext` from the blanket impl, and `clone` from a derive: neither is taken
    // from `A`. A `String` may have `ext` too.
    assert_eq!(calls(&w, "ext"), vec!["unknown: method call"; 2]);
    assert_eq!(calls(&w, "clone"), ["unknown: method call"]);
    assert_eq!(calls(&w, "len"), vec!["external"; 2]);
    assert_eq!(calls(&w, "pow"), ["external"]);
}

#[test]
fn a_method_that_a_macro_may_declare_is_not_external() {
    // tokio declares `AsyncBufReadExt` in the braces of `cfg_io_util!`: `rd.lines()` on a
    // `&[u8]` is its method.
    let (w, m) = typed_both(
        "macro_rules! cfg_x { ($($i:item)*) => { $($i)* } }\n\
         cfg_x! { pub trait Ext { fn lines(self); } impl Ext for &[u8] { fn lines(self) {} } }\n\
         macro_rules! any { ($($t:tt)*) => { $($t)* } }\n\
         any! { impl P { fn go(&self) {} } }\n\
         pub struct P(A);\n\
         impl std::ops::Deref for P { type Target = A; fn deref(&self) -> &A { &self.0 } }\n\
         fn f(rd: &[u8], p: P) { rd.lines(); rd.len(); p.go(); p.me(); }\n",
    );
    assert_eq!(calls(&w, "lines"), ["unknown: method call"]);
    assert_eq!(calls(&w, "len"), ["external"]);
    // `P` may have `go` from the macro's impl: it is not taken from `A`.
    assert_eq!(calls(&w, "go"), ["unknown: method call"]);
    // With --macros, `any!` gives its impl back in place: `P` has `go`.
    assert_eq!(calls(&m, "go"), ["k::P::go"]);
    assert_eq!(calls(&w, "me"), ["k::A::me"]);
}

#[test]
fn callers_and_callees() {
    let w = Repo::krate(&[(
        "lib.rs",
        "pub struct S;\npub trait Shape { fn area(&self) -> u8; }\n\
         impl Shape for S { fn area(&self) -> u8 { helper() } }\n\
         fn helper() -> u8 { 1 }\n\
         fn run(d: &dyn Shape, v: Vec<u8>) { helper(); d.area(); v.len(); Vec::<u8>::new(); }\n\
         fn idle() { let helper = 1; }\n",
    )])
    .world();
    let refs = edges::refs(&w, "helper", true);
    let callers: Vec<(u32, String)> = refs.targets[0]
        .1
        .iter()
        .map(|(at, _)| {
            let id = nanoanalyzer::resolve::DefId {
                file: at.file,
                def: at.owner,
            };
            (at.line, w.path_of(id))
        })
        .collect();
    assert_eq!(
        callers,
        [(3, "k::S::area".to_string()), (5, "k::run".to_string())]
    );
    // The impl's function is called through the trait object.
    let area = edges::refs(&w, "S::area", true);
    assert_eq!(area.targets.len(), 1);
    assert_eq!(area.targets[0].1.len(), 1);
    assert_eq!(area.targets[0].1[0].1, edges::Via::Dispatch);
    let callees = edges::callees(&w, "run");
    let got: Vec<(String, String)> = callees[0]
        .1
        .iter()
        .map(|c| (c.text.clone(), outcome_text(&w, c.outcome)))
        .collect();
    let want = [
        ("helper", "k::helper"),
        (".area", "dispatch k::Shape::area"),
        (".len", "external"),
        ("Vec::new", "external"),
    ];
    let want: Vec<(String, String)> = want
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    assert_eq!(got, want);
}

#[test]
fn item_specs_match_the_end_of_a_path() {
    let w = Repo::krate(&[(
        "lib.rs",
        "mod a { pub fn new() {} pub struct T; impl T { pub fn new() {} } }\nfn new() {}\n",
    )])
    .world();
    let paths = |spec| -> Vec<String> {
        edges::find_defs(&w, spec)
            .into_iter()
            .map(|d| w.path_of(d))
            .collect()
    };
    assert_eq!(paths("new"), ["k::new", "k::a::new", "k::a::T::new"]);
    assert_eq!(paths("T::new"), ["k::a::T::new"]);
    assert_eq!(paths("a::new"), ["k::a::new"]);
    assert_eq!(paths("k::new"), ["k::new"]);
    assert!(paths("missing").is_empty());
}

/// Runs the binary in the repository with its store.
fn cli(repo: &Repo, args: &[&str]) -> (String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.dir.path())
        .args(args)
        .env("NANOANALYZER_STORE", repo.store.path())
        .env("NANOANALYZER_COUNTERS", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    (
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn commands_print_text_and_json() {
    let repo = Repo::krate(&[(
        "lib.rs",
        "pub fn helper() {}\npub fn run(v: impl Sized) {\n    helper();\n    v.helper();\n}\n",
    )]);
    let (text, _) = cli(&repo, &["callers", "HEAD", "helper"]);
    assert_eq!(
        text,
        "# exact: calls resolved through mod, use, pub use and declared receiver types\n\
         k::helper  (fn, src/lib.rs:1)\n  src/lib.rs:3:5  k::run\n\
         # unknown: 1 calls of that name have no exact answer\n  src/lib.rs:4:7  method call\n"
    );
    let (json, _) = cli(&repo, &["--format", "json", "callers", "HEAD", "helper"]);
    assert_eq!(
        json,
        "{\"version\":2,\"command\":\"callers\",\"rev\":\"HEAD\",\"item\":\"helper\",\"exact\":true,\
         \"targets\":[{\"item\":\"k::helper\",\"trait\":null,\"kind\":\"fn\",\"path\":\"src/lib.rs\",\
         \"line\":1,\"col\":8,\"callers\":[{\"path\":\"src/lib.rs\",\"line\":3,\"col\":5,\
         \"from\":\"k::run\",\"via\":\"call\"}]}],\"unknown\":[{\"path\":\"src/lib.rs\",\"line\":4,\
         \"col\":7,\"reason\":\"method call\"}],\"external\":0,\
         \"stats\":{\"facts_parsed\":0,\"facts_reused\":1}}\n"
    );
    let (text, _) = cli(&repo, &["callees", "HEAD", "run"]);
    assert_eq!(
        text,
        "# exact: each call is resolved, external, or unknown with the reason\n\
         k::run  (fn, src/lib.rs:2)\n  3:5  helper  -> k::helper  (fn, src/lib.rs:1)\n\
         \x20 4:7  .helper  unknown: method call\n"
    );
    let (json, _) = cli(&repo, &["--format", "json", "callees", "HEAD", "run"]);
    assert!(json.contains(
        "\"callees\":[{\"path\":\"src/lib.rs\",\"line\":3,\"col\":5,\"text\":\"helper\",\
         \"outcome\":\"resolved\",\"target\":{\"item\":\"k::helper\""
    ));
    assert!(json.contains("\"outcome\":\"unknown\",\"reason\":\"method call\""));
    let (text, _) = cli(&repo, &["refs", "HEAD", "helper", "--resolved"]);
    assert_eq!(
        text,
        "# exact: references resolved through mod, use, pub use and declared receiver types\n\
         k::helper  (fn, src/lib.rs:1)\n  src/lib.rs:3:5  k::run\n\
         # unknown: 1 references of that name have no exact answer\n  src/lib.rs:4:7  method call\n"
    );
    let (text, _) = cli(&repo, &["defs", "HEAD", "helper", "--at", "src/lib.rs:3"]);
    assert_eq!(
        text,
        "# exact: what `helper` names at src/lib.rs:3\n\
         src/lib.rs:3:5  -> k::helper  (fn, src/lib.rs:1)\n"
    );
    let (json, _) = cli(
        &repo,
        &[
            "--format",
            "json",
            "defs",
            "HEAD",
            "helper",
            "--at",
            "src/lib.rs:4:7",
        ],
    );
    assert!(json.contains("\"at\":\"src/lib.rs:4:7\",\"exact\":true,\"hits\":[{\"path\":\"src/lib.rs\",\"line\":4,\"col\":7,\"kind\":\"method\",\"outcome\":\"unknown\",\"reason\":\"method call\"}]"));
    let (text, _) = cli(&repo, &["edges", "HEAD"]);
    assert_eq!(
        text,
        "src/lib.rs:2:20\ttype\tSized\texternal\t\t\n\
         src/lib.rs:3:5\tcall\thelper\tresolved\tsrc/lib.rs:1:8\tk::helper\n\
         src/lib.rs:4:7\tmethod\thelper\tunknown\t\tmethod call\n"
    );
}

/// The store writes that a command reports under `NANOANALYZER_COUNTERS`.
fn writes(stderr: &str) -> u64 {
    let at = stderr.find("writes ").expect("counters") + "writes ".len();
    stderr[at..].split(' ').next().unwrap().parse().unwrap()
}

#[test]
fn a_body_edit_rebuilds_exactly_one_facts_record() {
    let files = [
        ("Cargo.toml", MANIFEST),
        ("src/lib.rs", "mod a; mod b;\npub fn helper() {}\n"),
        ("src/a.rs", "pub fn in_a() { crate::helper(); }\n"),
        ("src/b.rs", "pub fn in_b() { crate::a::in_a(); }\n"),
    ];
    let repo = Repo::new(&files);
    let mut ix = repo.index();
    repo.world_of(&mut ix);
    assert_eq!((ix.fact_stats.parsed, ix.fact_stats.reused), (3, 0));
    // Three facts records, and no other record: no outline, no symbol tree node.
    assert_eq!(ix.store.io().writes, 3);

    // A body-only edit of one file.
    repo.commit(&[(
        "src/a.rs",
        "pub fn in_a() { crate::helper(); crate::helper(); }\n",
    )]);
    let mut ix = repo.index();
    let w = repo.world_of(&mut ix);
    assert_eq!((ix.fact_stats.parsed, ix.fact_stats.reused), (1, 2));
    assert_eq!(ix.store.io().writes, 1);
    assert_eq!(edges::refs(&w, "helper", true).targets[0].1.len(), 2);

    // The same through the CLI, whose parse runs in a child process.
    repo.commit(&[(
        "src/b.rs",
        "pub fn in_b() { crate::a::in_a(); crate::helper(); }\n",
    )]);
    let (text, stderr) = cli(&repo, &["--stats", "callers", "HEAD", "helper"]);
    assert_eq!(text.lines().count(), 5, "{text}");
    assert!(stderr.contains("facts: parsed 1, reused 2"), "{stderr}");
    assert_eq!(writes(&stderr), 1, "{stderr}");
    let (_, stderr) = cli(&repo, &["--stats", "callers", "HEAD", "helper"]);
    assert!(stderr.contains("facts: parsed 0, reused 3"), "{stderr}");
    assert_eq!(writes(&stderr), 0, "{stderr}");
}

#[test]
fn facts_are_the_same_from_a_child_process_and_round_trip() {
    let text = "use a::{b, c as d, e::*};\nmod m { pub fn f<T>(x: T) { g::<T>(x); x.h(); } }\n\
                impl<T> S<T> { fn n(&self) -> Self::Out { Self::n(self); self.n() } }\n";
    let facts = facts::parse(text.as_bytes()).unwrap();
    let bytes = facts.encode();
    assert_eq!(Facts::decode(&bytes).unwrap(), facts);
    // A damaged record is refused, not read.
    assert!(Facts::decode(&bytes[..bytes.len() - 1]).is_err());
    let _ = Worker::new();
    let repo = Repo::krate(&[("lib.rs", text)]);
    cli(&repo, &["edges", "HEAD"]);
    let store = Store::open(repo.store.path());
    let blob = repo.git(&["rev-parse", "HEAD:src/lib.rs"]);
    let stored = store
        .get(nanoanalyzer::store::Space::Facts, &blob)
        .unwrap()
        .unwrap();
    assert_eq!(stored, bytes);
}

#[test]
fn a_file_in_two_crates_is_resolved_in_both() {
    let w = Repo::new(&[
        ("Cargo.toml", MANIFEST),
        (
            "src/lib.rs",
            "mod shared; fn only_lib() {}\nfn common() {}\n",
        ),
        ("src/main.rs", "mod shared; fn common() {}\nfn main() {}\n"),
        (
            "src/shared.rs",
            "fn f() { crate::common(); crate::only_lib(); local(); }\nfn local() {}\n",
        ),
    ])
    .world();
    // `crate::common` is one function in the library and another in the binary.
    assert_eq!(
        one(&w, "src/shared.rs", "common"),
        "unknown: differs between crates"
    );
    assert_eq!(
        one(&w, "src/shared.rs", "only_lib"),
        "unknown: differs between crates"
    );
    assert_eq!(one(&w, "src/shared.rs", "local"), "k::shared::local");
}

#[test]
fn a_raw_pointer_is_no_reference() {
    // rustc: `p.is_null()` and `p.add(1)` are the methods of the pointer, and a pointer does
    // not dereference by itself.
    let w = typed(
        "impl A { pub fn is_null(&self) -> bool { false } pub fn add(&self, n: usize) {} }\n\
         fn f(p: *const A, q: *mut A, a: &A) {\n  p.is_null(); q.is_null(); a.is_null();\n\
           unsafe { p.add(1); (*p).go(); }\n}\n",
    );
    assert_eq!(
        calls(&w, "is_null"),
        ["external", "external", "k::A::is_null"]
    );
    assert_eq!(calls(&w, "add"), ["external"]);
    assert_eq!(calls(&w, "go"), ["k::A::go"]);
}

#[test]
fn an_index_that_may_be_a_range_gives_no_element() {
    // rustc: `v[r]` with `let r = 0..1` is a slice, and `len` is the slice's.
    let w = typed(
        "impl A { pub fn len(&self) -> usize { 0 } }\nfn at() -> std::ops::Range<usize> { 0..1 }\n\
         fn f(v: Vec<A>, i: usize) {\n  let r = 0..1;\n  v[r].len(); v[(0..1)].len(); v[at()].len();\n\
           let k = at(); v[k].len();\n\
           v[0].len(); v[i + 1].len(); v[k.start as usize].len(); v[i].len();\n\
           for j in 0..2 { v[j].len(); }\n  let n = i - 1; v[n].len();\n}\n",
    );
    let mut want = vec!["unknown: method call"; 4];
    want.extend(["k::A::len"; 6]);
    assert_eq!(calls(&w, "len"), want);
}

#[test]
fn a_generic_parameter_of_a_definition_is_not_the_callers() {
    // rustc: `W<A>` has a field of type `A`, and `A` has an inherent `m`, which comes before
    // the one of `Tr`. The bound of the definition says nothing of the type at the use.
    let w = typed(
        "pub trait Tr { fn m(&self); }\nimpl Tr for A { fn m(&self) {} }\n\
         impl A { pub fn m(&self) {} }\n\
         pub struct W<X: Tr> { x: X }\npub enum E<X: Tr> { V(X) }\n\
         fn id<X: Tr>(x: X) -> X { x }\n\
         fn f(w: W<A>, e: E<A>, a: A) { w.x.m(); id(a).m(); match e { E::V(x) => x.m() } }\n\
         fn g<X: Tr>(x: X, v: Vec<X>) { x.m(); v[0].m(); }\n",
    );
    let mut want = vec!["unknown: method call"; 3];
    want.extend(["dispatch k::Tr::m"; 2]);
    assert_eq!(calls(&w, "m"), want);
}

#[test]
fn a_trait_method_with_another_self_may_come_before_the_inherent_one() {
    // rustc looks at the receiver by value, then by `&`, then by `&mut`, and at each step at
    // the inherent methods first. `a.m()` on a value is `Tr::m(self)`, not `A::m(&self)`;
    // `b.n()` is `Tr::n(&self)`, not `A::n(&mut self)`; `r.r()` on a `&R` is the method of
    // the impl for `&R`, not `R::r(self)`.
    let w = typed(
        "pub trait Tr { fn m(self); fn n(&self); fn same(&self); }\n\
         impl Tr for A { fn m(self) {} fn n(&self) {} fn same(&self) {} }\n\
         impl A { pub fn m(&self) {} pub fn n(&mut self) {} pub fn same(&self) {} }\n\
         pub struct R;\npub trait ByRef { fn r(self); }\nimpl ByRef for &R { fn r(self) {} }\n\
         impl R { pub fn r(self) {} }\n\
         fn f(a: A, mut b: A, c: A, r: &R) { a.m(); b.n(); c.same(); r.r(); }\n",
    );
    let unknown = "unknown: several definitions";
    assert_eq!(calls(&w, "m"), [unknown]);
    assert_eq!(calls(&w, "n"), [unknown]);
    assert_eq!(calls(&w, "r"), [unknown]);
    // The same `self`: the two are found at the same step, and the inherent one is taken.
    assert_eq!(calls(&w, "same"), ["k::A::same"]);
}

#[test]
fn an_impl_for_some_arguments_of_a_type_does_not_speak_for_the_others() {
    // rustc: `C<u16>` has no inherent `m`; the impl is for `C<u8>`. It has `Tc::m`, and
    // `only` through `Deref`.
    let w = typed(
        "pub struct C<X>(X);\npub trait Tc { fn m(&self); fn f(); }\n\
         impl Tc for C<u16> { fn m(&self) {} fn f() {} }\n\
         impl C<u8> { pub fn m(&self) {} pub fn f() {} pub fn only(&self) {} pub fn one(&self) {} }\n\
         impl std::ops::Deref for C<u16> { type Target = D; fn deref(&self) -> &D { &D } }\n\
         pub struct D;\nimpl D { pub fn only(&self) {} }\n\
         pub struct G<X>(X);\nimpl<X> G<X> { pub fn all(&self) {} }\nimpl G<u8> { pub fn some(&self) {} }\n\
         fn f(c: C<u16>, g: G<u8>) { c.m(); C::<u16>::f(); c.only(); g.all(); g.some(); }\n",
    );
    let unknown = "unknown: several definitions";
    assert_eq!(calls(&w, "m"), [unknown]);
    assert_eq!(calls(&w, "f"), [unknown]);
    assert_eq!(calls(&w, "only"), [unknown]);
    // No other impl and no `Deref`: the code compiles only if the type is `G<u8>`.
    assert_eq!(calls(&w, "all"), ["k::G::all"]);
    assert_eq!(calls(&w, "some"), ["k::G::some"]);
}

#[test]
fn a_method_of_the_standard_library_may_come_before_one_of_the_repository() {
    // rustc: `a.into()` on a value is `Into::into(self)` of the blanket impl, not
    // `A::into(&self)`; `a.count()` is `Iterator::count(self)`, which the impl of `Iterator`
    // gives; `max` and `clone` may be those of a derive.
    let w = typed(
        "impl A {\n  pub fn into(&self) -> u8 { 0 }\n  pub fn max(&self, o: u8) {}\n\
           pub fn clone(&mut self) {}\n  pub fn count(&self) {}\n  pub fn nth(&self, n: usize) {}\n\
}\nimpl B { pub fn eq(&self, o: &B) -> bool { true } }\n\
         impl Iterator for A { type Item = u8; fn next(&mut self) -> Option<u8> { None } }\n\
         pub trait Q { fn try_into(&self); }\nimpl Q for B { fn try_into(&self) {} }\n\
         fn f(mut a: A, b: B) {\n  a.into(); a.max(1); a.clone(); a.count(); a.nth(0);\n\
           b.eq(&b); a.next(); b.try_into(); a.go();\n}\n",
    );
    for name in ["into", "max", "clone", "count", "nth", "try_into"] {
        assert_eq!(calls(&w, name), ["unknown: method call"], "{name}");
    }
    // `PartialEq::eq` and `Iterator::next` take `self` as these do: the same step.
    assert_eq!(calls(&w, "eq"), ["k::B::eq"]);
    assert_eq!(calls(&w, "next"), ["k::A::next"]);
    assert_eq!(calls(&w, "go"), ["k::A::go"]);
}

#[test]
fn a_bound_has_the_methods_of_its_supertraits_and_of_the_standard_library() {
    // rustc: `t.m()` on `T: Sub` is `Sup::m(self)`, found by value before `Sub::m(&self)`;
    // `t.count()` on `T: Iter` is `Iterator::count(self)`; `t.into()` is `Into::into(self)`;
    // `self.size()` in a trait with `Iterator` as supertrait is `Iterator::count`.
    let w = typed(
        "pub trait Sup { fn m(self) where Self: Sized {} fn k(&self) {} }\n\
         pub trait Sub: Sup { fn m(&self) {} }\n\
         pub trait Iter: Iterator { fn count(&self) -> usize { 0 } }\n\
         pub trait Own { fn count(&self) -> usize { 0 } fn into(&self) {} fn one(&self) {} }\n\
         pub trait Me: Iterator + Sized { fn count(&self) -> usize { 0 } fn f(self) { self.count(); } }\n\
         fn f<T: Sub, U: Iter, V: Own + Iterator, X: Own>(t: T, u: U, v: V, x: X, d: &dyn Sub) {\n\
           t.m(); u.count(); v.count(); x.into(); x.one(); t.k(); d.k();\n}\n",
    );
    assert_eq!(calls(&w, "m"), ["unknown: method call"]);
    assert_eq!(calls(&w, "count"), vec!["unknown: method call"; 3]);
    assert_eq!(calls(&w, "into"), ["unknown: method call"]);
    assert_eq!(calls(&w, "one"), ["dispatch k::Own::one"]);
    assert_eq!(calls(&w, "k"), vec!["dispatch k::Sup::k"; 2]);
}

#[test]
fn a_blanket_impl_of_the_repository_may_come_first() {
    // rustc: `a.go()` on a value is `Blanket::go(self)` of `impl<T> Blanket for T`, found
    // before `A::go(&self)`; `w.w()` on `&W` is the method of `impl<T> Tw for &T`; `b.hit()`
    // on `Box<B>` is the one of `impl Th for Box<B>`; `t.go()` on `T: Local` is
    // `Blanket::go`.
    let w = typed(
        "pub trait Blanket { fn go(self) where Self: Sized {} }\nimpl<T> Blanket for T {}\n\
         pub struct W;\nimpl W { pub fn w(self) {} }\n\
         pub trait Tw { fn w(&self); }\nimpl<T: ?Sized> Tw for &T { fn w(&self) {} }\n\
         pub trait Th { fn hit(self); }\nimpl Th for Box<B> { fn hit(self) {} }\n\
         pub trait Local { fn go(&self) {} }\n\
         fn f<T: Local>(a: A, w: &W, b: Box<B>, t: T) { a.go(); w.w(); b.hit(); t.go(); }\n",
    );
    assert_eq!(calls(&w, "go"), vec!["unknown: method call"; 2]);
    assert_eq!(calls(&w, "w"), ["unknown: method call"]);
    assert_eq!(calls(&w, "hit"), ["unknown: method call"]);
}

#[test]
fn a_box_has_the_standard_traits_of_what_it_holds() {
    // rustc: `b.next()` on `Box<J>` is `Iterator::next` of the impl for `Box<I>`, found at
    // `&mut Box<J>` before the inherent `J::next` at `J`; `r.into()` is `Into::into` of
    // `Rc<J>`.
    let w = typed(
        "pub struct J;\nimpl J { pub fn next(&mut self) -> Option<u8> { None } pub fn into(&self) {} }\n\
         impl Iterator for J { type Item = u8; fn next(&mut self) -> Option<u8> { None } }\n\
         fn f(mut b: Box<J>, r: std::rc::Rc<J>, a: Box<A>) { b.next(); r.into(); a.go(); }\n",
    );
    assert_eq!(calls(&w, "next"), ["unknown: method call"]);
    assert_eq!(calls(&w, "into"), ["unknown: method call"]);
    assert_eq!(calls(&w, "go"), ["k::A::go"]);
}

#[test]
fn a_trait_out_of_scope_gives_no_method() {
    // rustc: `o.m()` takes `Inner::m` through `Deref`: the trait `Te` of `Outer::m` is not in
    // scope at the call. With `use t::Te`, it is `Te::m`.
    let w = typed(
        "pub struct Inner;\nimpl Inner { pub fn m(&self) {} }\npub struct Outer;\n\
         impl std::ops::Deref for Outer { type Target = Inner; fn deref(&self) -> &Inner { &Inner } }\n\
         pub mod t { pub trait Te { fn m(&self); } impl Te for super::Outer { fn m(&self) {} } }\n\
         fn f(o: Outer) { o.m(); }\n\
         mod inside { use super::t::Te; fn g(o: super::Outer) { o.m(); } }\n",
    );
    assert_eq!(calls(&w, "m"), ["unknown: method call", "k::t::Outer::m"]);
}

#[test]
fn a_blanket_impl_with_bounds_that_the_type_lacks_leaves_its_method() {
    // rustc: the blanket impls need `Fn()` or `Need`, which `A` does not have; `B` has
    // `Need`, so `b.n()` may be `Tn::n(self)`.
    let w = typed(
        "pub trait Tc { fn c(self); }\nimpl<F: Fn()> Tc for F { fn c(self) {} }\n\
         pub trait Need {}\npub trait Tn { fn n(self); }\nimpl<T: Need> Tn for T { fn n(self) {} }\n\
         impl Need for B {}\nimpl A { pub fn c(&self) {} pub fn n(&self) {} }\n\
         impl B { pub fn n(&self) {} }\n\
         fn f(a: A, b: B) { a.c(); a.n(); b.n(); }\n",
    );
    assert_eq!(calls(&w, "c"), ["k::A::c"]);
    assert_eq!(calls(&w, "n"), ["k::A::n", "unknown: method call"]);
}

#[test]
fn a_macro_statement_may_bind_the_names_that_it_is_given() {
    // rustc: `mk!(free)` expands to `let free = || A;`, so `free()` calls the closure;
    // `rebind!(x)` to `let x = B { .. };`, so `x.go()` has no method of `A`. A name that
    // the macro is not given stays: the macro's own `let` is hygienic.
    let (w, m) = typed_both(
        "macro_rules! mk { ($n:ident) => { let $n = || A; } }\n\
         macro_rules! rebind { ($n:ident) => { let $n = B { a: A }; } }\n\
         fn f() { mk!(free); free(); let x = A; rebind!(x); x.go(); let y = A; y.go(); }\n",
    );
    assert_eq!(
        calls(&w, "free"),
        [
            "unknown: macro arguments",
            "unknown: generic parameter or local"
        ]
    );
    // With --macros, `mk!(free)` binds `free`: no call.
    assert_eq!(calls(&m, "free"), ["unknown: generic parameter or local"]);
    assert_eq!(calls(&w, "go"), ["unknown: method call", "k::A::go"]);
}

#[test]
fn an_item_of_a_macro_statement_is_in_the_block_of_the_call() {
    // rustc: `beside!(free())` in a body declares `fn free` in the block of the call, and
    // the argument calls it. At the top of a module, the same call is code of the module.
    let (w, m) = typed_both(
        "macro_rules! beside { ($x:expr) => { fn free() -> A { A } let _ = $x; }; }\n\
         macro_rules! at_top { ($x:expr) => { fn made() -> A { $x } }; }\n\
         macro_rules! twice { ($x:expr) => { fn other() -> A { A } fn made2() -> A { $x } }; }\n\
         fn f() { beside!(free()); }\nat_top!(free());\ntwice!(free());\n",
    );
    assert_eq!(
        calls(&w, "free"),
        ["unknown: macro arguments", "k::free", "k::free"]
    );
    // With --macros: the `fn free` that the macro writes has no place in the file.
    assert_eq!(
        calls(&m, "free"),
        ["unknown: item written by a macro", "k::free", "k::free"]
    );
}

#[test]
fn a_macro_of_the_repository_named_like_a_standard_one_is_not_read_as_it() {
    // rustc: the `assert!` of the crate declares `fn free` beside its argument, which calls
    // that one.
    let (w, m) = typed_both(
        "macro_rules! assert { ($x:expr) => { { fn free() -> A { A } $x } }; }\n\
         fn f() { assert!(free()); println!(\"{:?}\", free()); }\n",
    );
    assert_eq!(calls(&w, "free"), ["unknown: macro arguments", "k::free"]);
    assert_eq!(
        calls(&m, "free"),
        ["unknown: item written by a macro", "k::free"]
    );
}

#[test]
fn a_default_method_of_a_trait_impl_is_a_method_of_the_type() {
    // rustc: `impl Tr for A {}` gives `A` the default `Tr::go(self)`, found by value before
    // the inherent `A::go(&self)`; `b.tap()` runs the default `Tr::tap`, and `b.hit()` the
    // inherent `B::hit`, found at the same step.
    let w = typed(
        "pub trait Tr { fn go(self) where Self: Sized {} fn tap(&self) {} fn hit(&self) {} }\n\
         impl Tr for A {}\nimpl Tr for B {}\n\
         fn f(a: A, b: B) { a.go(); b.tap(); b.hit(); }\n",
    );
    assert_eq!(calls(&w, "go"), ["unknown: several definitions"]);
    assert_eq!(calls(&w, "tap"), ["k::Tr::tap"]);
    assert_eq!(calls(&w, "hit"), ["k::B::hit"]);
}

#[test]
fn a_self_call_in_a_trait_with_an_impl_for_references_is_the_trait_method() {
    // rustc: in the default method `find`, `self.find_at()` is `Tr::find_at` of `Self`. The
    // impl of `Tr` for `&M` has a method of that name, but of the same trait.
    let w = typed(
        "pub trait Tr { fn find_at(&self) -> u8; fn find(&self) -> u8 { self.find_at() } }\n\
         impl<'a, M: Tr> Tr for &'a M { fn find_at(&self) -> u8 { 0 } }\n",
    );
    assert_eq!(calls(&w, "find_at"), ["k::Tr::find_at"]);
}

#[test]
fn a_reference_has_the_standard_traits_of_what_it_points_to() {
    // rustc: on `&mut J`, `y.count()` is `Iterator::count(self)` of the impl for `&mut I`,
    // found by value before the inherent `J::count(self)` at `J`.
    let w = typed(
        "pub struct J;\nimpl J { pub fn count(self) -> usize { 0 } }\n\
         impl Iterator for J { type Item = u8; fn next(&mut self) -> Option<u8> { None } }\n\
         fn f(c: &mut J, j: J) { let y = c; y.count(); j.count(); }\n",
    );
    assert_eq!(calls(&w, "count"), ["unknown: method call", "k::J::count"]);
}

#[test]
fn an_impl_for_a_reference_is_not_one_for_the_type() {
    // rustc: `A.get()` finds no `get` at `A`, `&A` or `&mut A`: `Tr::get(&self)` of the
    // impl for `&A` takes `&&A`. It takes `T::get` through `Deref`. `A.put()` is the method
    // of the impl for `&A`, which takes `&A`.
    let w = typed(
        "pub trait Tr { fn get(&self) -> u8 { 0 } fn put(self) where Self: Sized {} }\n\
         impl Tr for &A {}\nimpl T { pub fn get(&self) -> u8 { 0 } }\n\
         impl std::ops::Deref for A { type Target = T; fn deref(&self) -> &T { &T(A) } }\n\
         fn f() { A.get(); A.put(); }\n",
    );
    assert_eq!(calls(&w, "get"), ["unknown: several definitions"]);
    assert_eq!(calls(&w, "put"), ["k::Tr::put"]);
}

#[test]
fn an_item_of_a_macro_statement_is_in_the_whole_block() {
    // rustc: `mk!();` declares `fn lone` in the block of `f`, so the call before it, and
    // the one after it, call that function, not the imported one. `g` has no such call.
    let (w, m) = typed_both(
        "macro_rules! mk { () => { fn lone() {} }; }\n\
         mod m { pub fn lone() {} }\nuse m::lone;\n\
         fn f() { lone(); mk!(); lone(); }\nfn g() { lone(); }\n",
    );
    assert_eq!(
        calls(&w, "lone"),
        [
            "unknown: macro in scope",
            "unknown: macro in scope",
            "k::m::lone",
            "k::m::lone"
        ]
    );
    assert_eq!(
        calls(&m, "lone"),
        [
            "unknown: item written by a macro",
            "unknown: item written by a macro",
            "k::m::lone",
            "k::m::lone"
        ]
    );
}

#[test]
fn a_standard_method_by_value_comes_before_one_of_an_impl_for_a_reference() {
    // rustc: `j.count()` on `J` is `Iterator::count(self)`, found by value before
    // `Tr::count(self)` of the impl for `&J`, which takes `&J`.
    let w = typed(
        "pub struct J;\npub trait Tr { fn count(self) -> usize where Self: Sized { 0 } }\n\
         impl Tr for &J {}\n\
         impl Iterator for J { type Item = u8; fn next(&mut self) -> Option<u8> { None } }\n\
         fn f(j: J) { j.count(); }\n",
    );
    assert_eq!(calls(&w, "count"), ["unknown: method call"]);
}

#[test]
fn a_clone_of_a_type_that_is_not_clone_is_one_of_its_deref_target() {
    // rustc: `H` is not `Clone`, so `h.clone()` and `b.clone()` clone the `A` that `H`
    // dereferences to, and `.m()` is `A::m`.
    let w = typed(
        "pub struct H(pub A);\n\
         impl std::ops::Deref for H { type Target = A; fn deref(&self) -> &A { &self.0 } }\n\
         impl A { pub fn m(&self) {} }\nimpl H { pub fn m(&self) {} }\n\
         fn f(b: Box<H>, h: H) { b.clone().m(); h.clone().m(); }\n",
    );
    assert_eq!(calls(&w, "m"), ["unknown: method call"; 2]);
}

#[test]
fn a_macro_statement_with_attributes_is_one_of_the_block() {
    // rustc: `#[cfg(all())] mk!();` declares `fn lone` in the block of `f`.
    let (w, m) = typed_both(
        "macro_rules! mk { () => { fn lone() {} }; }\n\
         mod m { pub fn lone() {} }\nuse m::lone;\n\
         fn f() { lone(); #[cfg(all())] mk!(); }\n",
    );
    assert_eq!(calls(&w, "lone"), ["unknown: macro in scope", "k::m::lone"]);
    assert_eq!(
        calls(&m, "lone"),
        ["unknown: item written by a macro", "k::m::lone"]
    );
}

#[test]
fn self_has_the_references_of_its_parameter() {
    // rustc: in `&mut self`, `self` is `&mut J`, and `self.count()` is `Iterator::count` of
    // the impl for `&mut J`, before `J::count(self)`. In `impl Tr for &K`, `self` of
    // `&self` is `&&K`: `self.clone()` clones the `&K`, before `K::clone(&self)`.
    let w = typed(
        "pub struct J;\npub struct K;\nimpl J { pub fn count(self) -> usize { 0 } }\n\
         impl K { pub fn clone(&self) -> K { K } }\n\
         impl Iterator for J { type Item = u8; fn next(&mut self) -> Option<u8> { self.count(); None } }\n\
         pub trait Tr { fn t(&self); }\n\
         impl Tr for &K { fn t(&self) { self.clone(); } }\n",
    );
    assert_eq!(calls(&w, "count"), ["unknown: method call"]);
    assert_eq!(calls(&w, "clone"), ["unknown: method call"]);
}

#[test]
fn a_clone_of_a_box_may_be_one_of_a_method_of_what_it_holds() {
    // rustc: `K` is not `Clone`, so `b.clone()` is `K::clone`, which gives an `A`.
    let w = typed(
        "pub struct K;\nimpl K { pub fn clone(&self) -> A { A } pub fn m(&self) {} }\n\
         impl A { pub fn m(&self) {} }\n\
         fn f(b: Box<K>) { b.clone().m(); }\n",
    );
    assert_eq!(calls(&w, "m"), ["unknown: method call"]);
}
