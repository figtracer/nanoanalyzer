//! Resolved edges through calls of the repository's `macro_rules!` that expand: each rule of
//! textual scope, each case that does not expand, and what an expansion declares.

use std::{fs, process::Command};

use nanoanalyzer::{
    edges,
    macros::Macros,
    resolve::{Outcome, World},
    source::GitSource,
    store::Store,
    symtree::Index,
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

    /// An index that expands macro calls, as `--macros` asks.
    fn index(&self) -> Index<GitSource> {
        let mut ix = self.index_with(Macros::Off);
        ix.macros = Macros::On;
        ix
    }

    fn index_with(&self, macros: Macros) -> Index<GitSource> {
        let mut ix = Index::new(
            GitSource::open(self.dir.path()).unwrap(),
            Store::open(self.store.path()),
        );
        ix.macros = macros;
        ix
    }

    /// The CLI's output for `args`, on this repository and store.
    fn cli(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
            .arg("-C")
            .arg(self.dir.path())
            .args(args)
            .env("NANOANALYZER_STORE", self.store.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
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
fn a_module_tree_that_a_macro_of_another_file_declares() {
    let w = Repo::krate(&[
        (
            "lib.rs",
            "#[macro_use]\nmod root;\n\ncrate_root!();\n\nfn f() { de::in_de(); lib::in_lib(); }\n",
        ),
        (
            "root.rs",
            "macro_rules! crate_root {\n    () => {\n        mod lib { pub fn in_lib() {} }\n        pub mod de;\n    };\n}\n",
        ),
        ("de.rs", "pub fn in_de() { crate::f(); }\n"),
    ])
    .world();
    // serde's `crate_root!`: the module `de` that it declares is a file of the crate.
    assert_eq!(one(&w, "src/lib.rs", "in_de"), "k::de::in_de");
    assert_eq!(one(&w, "src/de.rs", "f"), "k::f");
    // `fn in_lib` is written by the macro: it has no place in a file.
    assert_eq!(
        one(&w, "src/lib.rs", "in_lib"),
        "unknown: item written by a macro"
    );
}

#[test]
fn an_item_named_by_the_call_is_at_its_name_in_the_call() {
    // rustc: `mk!(made)` declares `fn made`, whose name is the token of the call.
    let w = Repo::krate(&[(
        "lib.rs",
        "macro_rules! mk { ($n:ident) => { pub fn $n() {} }; }
         mk!(made);
fn f() { made(); }
",
    )])
    .world();
    assert_eq!(one(&w, "src/lib.rs", "made"), "k::made");
}

#[test]
fn a_macro_is_in_scope_after_its_definition_only() {
    // rustc: a `macro_rules!` is in scope from its definition on, in the file and in the
    // modules declared after it; a `#[macro_use]` module keeps its macros after it.
    let w = Repo::krate(&[
        (
            "lib.rs",
            "early!();
             macro_rules! early { () => { pub fn e() {} }; }
             #[macro_use]
mod defs;
mod after;
late!(l);
             fn f() { e(); l(); after::a(); }
",
        ),
        (
            "defs.rs",
            "macro_rules! late { ($n:ident) => { pub fn $n() {} }; }
",
        ),
        (
            "after.rs",
            "late!(a);
",
        ),
    ])
    .world();
    // `early!()` comes before the definition: rustc fails, and it is not expanded.
    assert_eq!(one(&w, "src/lib.rs", "e"), "unknown: macro in scope");
    assert_eq!(one(&w, "src/lib.rs", "l"), "k::l");
    assert_eq!(one(&w, "src/lib.rs", "a"), "k::after::a");
}

#[test]
fn a_macro_without_macro_use_is_not_in_scope_after_its_module() {
    // rustc: `hidden!` is defined in `m` without `#[macro_use]`: not in scope after it.
    let w = Repo::krate(&[(
        "lib.rs",
        "mod m { macro_rules! hidden { ($n:ident) => { pub fn $n() {} }; } }
         macro_rules! hidden { ($n:ident) => { pub fn other() {} }; }
         hidden!(made);
fn f() { other(); }
",
    )])
    .world();
    assert_eq!(
        one(&w, "src/lib.rs", "other"),
        "unknown: item written by a macro"
    );
}

#[test]
fn a_macro_with_cfg_twins_is_not_expanded() {
    // Two definitions under two `cfg`s: which one rustc expands depends on the build.
    let w = Repo::krate(&[(
        "lib.rs",
        "#[cfg(unix)]
macro_rules! pick { ($n:ident) => { pub fn $n() {} }; }
         #[cfg(not(unix))]
macro_rules! pick { ($n:ident) => { pub fn other() {} }; }
         pick!(made);
fn f() { made(); }
",
    )])
    .world();
    assert_eq!(
        named(&w, "src/lib.rs", "made"),
        ["unknown: macro arguments", "unknown: macro in scope"]
    );
}

#[test]
fn a_module_that_no_file_backs_keeps_any_macro_unsure() {
    // rustc: `#[macro_use] mod gone;` without a file fails; it might define `mk!` too.
    let w = Repo::krate(&[(
        "lib.rs",
        "macro_rules! mk { ($n:ident) => { pub fn $n() {} }; }
         #[macro_use]
mod gone;
mk!(made);
fn f() { made(); }
",
    )])
    .world();
    assert_eq!(
        named(&w, "src/lib.rs", "made"),
        ["unknown: macro arguments", "unknown: macro in scope"]
    );
}

#[test]
fn a_local_of_the_macro_does_not_capture_a_name_of_the_call() {
    // rustc: the macro's `let x` is hygienic: `$e` sees the `x` of the call, an `A`. The
    // expansion is not spliced where a binding of the macro could look like a capture; the
    // argument, written in place, is read in the scope of the call.
    let w = Repo::krate(&[(
        "lib.rs",
        "pub struct A;
impl A { pub fn go(&self) {} }
pub struct B;
         impl B { pub fn go(&self) {} }
         macro_rules! wrap { ($e:expr) => {{ let x = B; $e }}; }
         fn f() { let x = A; wrap!(x.go()); }
",
    )])
    .world();
    assert_eq!(one(&w, "src/lib.rs", "go"), "k::A::go");
}

#[test]
fn an_expression_call_is_read_with_its_arguments_in_place() {
    // rustc: `twice!(a.go())` is an expression; the macro writes the argument twice, so it
    // is one occurrence, called on `A`.
    let w = Repo::krate(&[(
        "lib.rs",
        "pub struct A;
impl A { pub fn go(&self) -> u8 { 0 } }
         macro_rules! twice { ($e:expr) => { $e + $e }; }
         fn f(a: A) -> u8 { twice!(a.go()) * 2 }
",
    )])
    .world();
    assert_eq!(one(&w, "src/lib.rs", "go"), "k::A::go");
}

#[test]
fn a_meta_fragment_matches_an_attribute_body() {
    // tokio's `feature! { #![unix] .. }` form, with an item that `$i:ident` names.
    let w = Repo::krate(&[(
        "lib.rs",
        "macro_rules! gated { (#![$m:meta] $n:ident) => { #[cfg($m)] pub fn $n() {} }; }
         gated! { #![any(unix, windows)] made }
fn f() { made(); }
",
    )])
    .world();
    assert_eq!(one(&w, "src/lib.rs", "made"), "k::made");
}

#[test]
fn a_call_that_does_not_expand_is_not_tried_again_in_later_rounds() {
    // `outer!` writes a call of `inner!`, which the next round expands. `bad!` does not parse
    // where it is called: it is tried once, so the file takes as many rounds, and records, as
    // without it.
    let defs = "macro_rules! inner { () => { pub fn made() {} }; }\n\
                macro_rules! outer { () => { inner!(); }; }\n\
                macro_rules! bad { () => { fn ( }; }\n";
    let writes = |calls: &str| {
        let repo = Repo::krate(&[("lib.rs", &format!("{defs}{calls}fn f() {{ made(); }}\n"))]);
        let mut ix = repo.index();
        let w = repo.world_of(&mut ix);
        assert_eq!(
            one(&w, "src/lib.rs", "made"),
            "unknown: item written by a macro"
        );
        ix.store.io().writes
    };
    assert_eq!(writes("outer!();\nbad!();\n"), writes("outer!();\n"));
}

#[test]
fn a_call_that_an_expansion_writes_of_another_macro_expands_in_the_same_round() {
    // `outer!` writes a call of `inner!`, in scope where `outer!` is called: one round.
    // `opaque!` also defines a macro, which may name `inner!` after it: a second round.
    let defs = "macro_rules! inner { ($n:ident) => { pub fn $n() {} }; }\n\
                macro_rules! outer { () => { inner!(made); }; }\n\
                macro_rules! opaque { () => { macro_rules! other { () => {} } inner!(later); }; }\n";
    let rounds = |calls: &str, name: &str| {
        let repo = Repo::krate(&[("lib.rs", &format!("{defs}{calls}fn f() {{ {name}(); }}\n"))]);
        let mut ix = repo.index();
        let w = repo.world_of(&mut ix);
        assert_eq!(
            one(&w, "src/lib.rs", name),
            "unknown: item written by a macro"
        );
        ix.macro_stats.rounds
    };
    assert_eq!(rounds("outer!();\n", "made"), 1);
    assert_eq!(rounds("opaque!();\n", "later"), 2);
}

#[test]
fn macros_expand_only_when_asked_and_each_way_keeps_its_own_records() {
    let repo = Repo::krate(&[(
        "lib.rs",
        "macro_rules! mk { () => { pub fn made() {} }; }\nmk!();\nfn f() { made(); }\n",
    )]);
    let world = |macros| {
        let mut ix = repo.index_with(macros);
        let w = repo.world_of(&mut ix);
        // Only expansion reads marks: the default facts have none.
        let marks = (0..w.files().len() as u32).any(|f| !w.facts(f).marks.is_empty());
        assert_eq!(marks, macros == Macros::On);
        (one(&w, "src/lib.rs", "made"), w.laid.loaded.expanded.len())
    };
    // Off, the default: nothing expands, as before macros were read.
    let off = world(Macros::Off);
    assert_ne!(off.0, "unknown: item written by a macro");
    assert_eq!(off.1, 0);
    // On, with the same store: the call expands.
    assert_eq!(
        world(Macros::On),
        ("unknown: item written by a macro".to_string(), 1)
    );
    // Off again: the store's expanded records are not read.
    assert_eq!(world(Macros::Off), off);
    // The CLI: `--macros` asks for it, its absence does not.
    let plain = repo.cli(&["callees", "HEAD", "f"]);
    let expanded = repo.cli(&["--macros", "callees", "HEAD", "f"]);
    assert!(expanded.contains("item written by a macro"), "{expanded}");
    assert!(!plain.contains("item written by a macro"), "{plain}");
    assert_eq!(repo.cli(&["callees", "HEAD", "f"]), plain);
}
