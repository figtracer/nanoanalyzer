//! `defs` and `refs` queries: coverage, ranking and cost.

use std::{fs, path::Path, process::Command};

use nanoanalyzer::{
    query::{self, DefHit},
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

impl Repo {
    fn new(files: &[(&str, &str)]) -> Repo {
        let repo = Repo {
            dir: TempDir::new().unwrap(),
            store: TempDir::new().unwrap(),
        };
        repo.git(&["init", "-q", "-b", "main"]);
        for (path, text) in files {
            let p = repo.dir.path().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-q", "--allow-empty", "-m", "c"]);
        repo
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(self.dir.path())
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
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

    fn tree(&self) -> String {
        self.git(&["rev-parse", "HEAD^{tree}"])
    }

    fn index(&self) -> Index<GitSource> {
        let mut ix = Index::new(
            GitSource::open(self.dir.path()).unwrap(),
            Store::open(self.store.path()),
        );
        ix.derive(&self.tree()).unwrap();
        ix
    }

    fn defs(&self, name: &str, from: Option<&str>) -> Vec<DefHit> {
        query::defs(&mut self.index(), &self.tree(), name, from).unwrap()
    }

    /// `path:line kind qualified_name` for each hit, best first.
    fn defs_text(&self, name: &str, from: Option<&str>) -> Vec<String> {
        self.defs(name, from).iter().map(hit_text).collect()
    }

    #[allow(dead_code)]
    fn path(&self) -> &Path {
        self.dir.path()
    }
}

fn hit_text(h: &DefHit) -> String {
    format!(
        "{}:{} {} {}",
        h.path,
        h.item.line,
        h.item.kind.as_str(),
        h.item.qualified_name()
    )
}

#[test]
fn defs_finds_named_fields() {
    let repo = Repo::new(&[(
        "src/lib.rs",
        "pub struct Config {\n    /// Port.\n    #[allow(dead_code)]\n    pub port: u16,\n    r#type: u8,\n}\n\
         pub union Bits { word: u32, bytes: [u8; 4] }\n\
         pub struct Pair(u8, u8);\n",
    )]);
    assert_eq!(
        repo.defs_text("port", None),
        ["src/lib.rs:4 field Config::port"]
    );
    assert_eq!(repo.defs("port", None)[0].item.signature, "pub port: u16");
    assert_eq!(
        repo.defs_text("type", None),
        ["src/lib.rs:5 field Config::r#type"]
    );
    assert_eq!(
        repo.defs_text("word", None),
        ["src/lib.rs:7 field Bits::word"]
    );
    // Tuple fields have no names.
    assert_eq!(repo.defs_text("0", None), Vec::<String>::new());
}

#[test]
fn defs_ranks_fields_after_methods_for_a_path() {
    let repo = Repo::new(&[(
        "src/lib.rs",
        "pub struct Trie {\n    hash: u64,\n}\n\nimpl Trie {\n    pub fn hash(&self) -> u64 { self.hash }\n}\n",
    )]);
    // A path cannot name a field, so the method comes first.
    assert_eq!(
        repo.defs_text("Trie::hash", None),
        [
            "src/lib.rs:6 fn Trie::hash",
            "src/lib.rs:2 field Trie::hash"
        ]
    );
    // Without a path, file order.
    assert_eq!(
        repo.defs_text("hash", None),
        [
            "src/lib.rs:2 field Trie::hash",
            "src/lib.rs:6 fn Trie::hash"
        ]
    );
}

#[test]
fn defs_finds_enum_variants_and_their_fields() {
    let repo = Repo::new(&[(
        "src/lib.rs",
        "pub enum Fork {\n    /// Old.\n    Prague,\n    Amsterdam(u8),\n    Later { id: u32 },\n    Code = 3,\n}\n",
    )]);
    assert_eq!(
        repo.defs_text("Prague", None),
        ["src/lib.rs:3 variant Fork::Prague"]
    );
    assert_eq!(
        repo.defs_text("Fork::Amsterdam", None),
        ["src/lib.rs:4 variant Fork::Amsterdam"]
    );
    assert_eq!(
        repo.defs("Amsterdam", None)[0].item.signature,
        "Amsterdam(u8)"
    );
    assert_eq!(repo.defs("Later", None)[0].item.signature, "Later");
    assert_eq!(repo.defs("Code", None)[0].item.signature, "Code = 3");
    assert_eq!(
        repo.defs_text("id", None),
        ["src/lib.rs:5 field Fork::Later::id"]
    );
}

#[test]
fn defs_finds_items_inside_bodies() {
    let repo = Repo::new(&[
        (
            "src/lib.rs",
            "pub mod z;\npub struct Msg;\nimpl Msg {\n    pub fn decode() {\n        macro_rules! variant { () => {} }\n        \
             struct Local { depth: u8 }\n        fn helper() { fn deeper() {} }\n        \
             let f = || { const LIMIT: u8 = 1; };\n    }\n}\n\
             const _: () = { impl Msg { fn hidden() {} } };\n",
        ),
        ("src/z.rs", "pub fn helper() {}\n"),
    ]);
    assert_eq!(
        repo.defs_text("variant", None),
        ["src/lib.rs:5 macro_rules Msg::decode::variant"]
    );
    assert_eq!(
        repo.defs_text("depth", None),
        ["src/lib.rs:6 field Msg::decode::Local::depth"]
    );
    assert_eq!(
        repo.defs_text("deeper", None),
        ["src/lib.rs:7 fn Msg::decode::helper::deeper"]
    );
    assert_eq!(
        repo.defs_text("LIMIT", None),
        ["src/lib.rs:8 const Msg::decode::LIMIT"]
    );
    assert_eq!(
        repo.defs_text("hidden", None),
        ["src/lib.rs:11 fn _::Msg::hidden"]
    );
    // An item inside a body ranks after a module-level item of the same rank.
    assert_eq!(
        repo.defs_text("helper", None),
        [
            "src/z.rs:1 fn helper",
            "src/lib.rs:7 fn Msg::decode::helper"
        ]
    );
}

#[test]
fn defs_finds_associated_consts_and_types() {
    let repo = Repo::new(&[(
        "src/lib.rs",
        "pub trait Codec {\n    const ID: u8;\n    type Out;\n}\n\
         impl Codec for u8 {\n    const ID: u8 = 1;\n    type Out = u16;\n}\n",
    )]);
    assert_eq!(
        repo.defs_text("ID", None),
        [
            "src/lib.rs:2 const Codec::ID",
            "src/lib.rs:6 const <u8 as Codec>::ID"
        ]
    );
    assert_eq!(
        repo.defs_text("Out", None),
        [
            "src/lib.rs:3 type Codec::Out",
            "src/lib.rs:7 type <u8 as Codec>::Out"
        ]
    );
}

#[test]
fn item_diff_does_not_list_fields_or_body_items() {
    let repo = Repo::new(&[(
        "src/lib.rs",
        "pub struct A { x: u8 }\nfn f() { struct B; }\n",
    )]);
    let tree = repo.tree();
    repo.git(&["rm", "-q", "src/lib.rs"]);
    repo.git(&["commit", "-q", "-m", "rm"]);
    let mut ix = repo.index();
    let after = repo.tree();
    ix.derive(&after).unwrap();
    let diff = query::item_diff(&mut ix, &tree, &after).unwrap();
    let names: Vec<String> = diff.files[0]
        .changes
        .iter()
        .map(|c| match c {
            query::Change::Removed(it) => it.qualified_name(),
            _ => panic!("unexpected change"),
        })
        .collect();
    assert_eq!(names, ["A", "f"]);
}

/// Five crates of three files each. `Rare` is defined in crate `c` and used in crate `d`.
fn workspace() -> Repo {
    let mut files = Vec::new();
    for c in ["a", "b", "c", "d", "e"] {
        files.push((
            format!("crates/{c}/src/lib.rs"),
            format!("pub mod x;\npub mod y;\npub fn {c}_root() {{}}\n"),
        ));
        files.push((
            format!("crates/{c}/src/x.rs"),
            format!("pub struct {c}X;\n"),
        ));
        files.push((
            format!("crates/{c}/src/y.rs"),
            format!("pub struct {c}Y;\n"),
        ));
    }
    files[7].1 = "pub struct Rare { pub depth: u8 }\n".to_string();
    files[9].1 =
        "pub mod x;\npub mod y;\nfn d_root() { let _ = c::x::Rare { depth: 1 }; }\n".to_string();
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    Repo::new(&files)
}

#[test]
fn defs_reads_only_subtrees_that_define_the_name() {
    let repo = workspace();
    let tree = repo.tree();
    let mut ix = repo.index();
    let hits = query::defs(&mut ix, &tree, "Rare", None).unwrap();
    assert_eq!(
        hits.iter().map(hit_text).collect::<Vec<_>>(),
        ["crates/c/src/x.rs:1 struct Rare"]
    );
    // The root, `crates`, `crates/c` and `crates/c/src`; one outline.
    assert_eq!((ix.reads.nodes, ix.reads.outlines), (4, 1));

    // A field counts as a definition.
    let mut ix = repo.index();
    assert_eq!(query::defs(&mut ix, &tree, "depth", None).unwrap().len(), 1);
    assert_eq!((ix.reads.nodes, ix.reads.outlines), (4, 1));

    // A name that is nowhere reads the root only.
    let mut ix = repo.index();
    assert!(
        query::defs(&mut ix, &tree, "Nowhere", None)
            .unwrap()
            .is_empty()
    );
    assert_eq!((ix.reads.nodes, ix.reads.outlines), (1, 0));
}

#[test]
fn refs_reads_only_subtrees_that_mention_the_ident() {
    let repo = workspace();
    let tree = repo.tree();
    let mut ix = repo.index();
    let hits = query::refs(&mut ix, &tree, "Rare").unwrap();
    let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
    assert_eq!(paths, ["crates/c/src/x.rs", "crates/d/src/lib.rs"]);
    // The root, `crates`, and the two crates with their `src`.
    assert_eq!(
        (ix.reads.nodes, ix.reads.outlines, ix.reads.blobs),
        (6, 2, 2)
    );
}

#[test]
fn defs_prefers_an_import_over_a_same_file_module_of_that_name() {
    let repo = Repo::new(&[
        ("src/lib.rs", "mod recover;\npub use recover::recover;\n"),
        ("src/recover.rs", "pub fn recover() {}\n"),
    ]);
    assert_eq!(
        repo.defs_text("recover", Some("src/lib.rs")),
        ["src/recover.rs:1 fn recover", "src/lib.rs:1 mod recover"]
    );
}

#[test]
fn defs_follows_a_use_path_into_a_crate_whose_dir_has_another_name() {
    // The package `my_fixtures` lives in `crates/fixtures-dir`; only Cargo.toml says so.
    let repo = Repo::new(&[
        ("aaa/src/lib.rs", "pub fn load() {}\n"),
        ("crates/fixtures-dir/src/lib.rs", "pub mod fixture;\n"),
        ("crates/fixtures-dir/src/fixture.rs", "pub fn load() {}\n"),
        ("crates/fixtures-dir/src/other.rs", "pub fn load() {}\n"),
        (
            "runner/tests/run.rs",
            "use my_fixtures::fixture::load;\nfn main() { load(); }\n",
        ),
    ]);
    let hits = repo.defs("load", Some("runner/tests/run.rs"));
    assert_eq!(
        hit_text(&hits[0]),
        "crates/fixtures-dir/src/fixture.rs:1 fn load"
    );
    assert_eq!(hits[0].reason, "use path in a crate of another name");
    assert_eq!(hits.len(), 3);
}

#[test]
fn defs_prefers_members_of_types_the_from_file_imports() {
    let repo = Repo::new(&[
        (
            "src/a.rs",
            "pub struct Alpha;\nimpl Alpha {\n    pub fn len(&self) -> usize { 0 }\n}\n",
        ),
        (
            "src/b.rs",
            "pub struct Beta;\nimpl Beta {\n    pub fn len(&self) -> usize { 0 }\n}\n",
        ),
        (
            "src/main.rs",
            "use crate::b::Beta;\nfn main() { Beta.len(); }\n",
        ),
    ]);
    let hits = repo.defs("len", Some("src/main.rs"));
    assert_eq!(hit_text(&hits[0]), "src/b.rs:3 fn Beta::len");
    assert_eq!(hits[0].reason, "member of an imported name");
    assert_eq!(hit_text(&hits[1]), "src/a.rs:3 fn Alpha::len");
}

#[test]
fn defs_puts_trait_impl_items_after_the_trait_item() {
    let repo = Repo::new(&[
        (
            "src/a.rs",
            "pub struct Mem;\nimpl crate::b::Store for Mem {\n    fn get(&self) {}\n}\n",
        ),
        ("src/b.rs", "pub trait Store {\n    fn get(&self);\n}\n"),
    ]);
    assert_eq!(
        repo.defs_text("get", None),
        [
            "src/b.rs:2 fn Store::get",
            "src/a.rs:3 fn <Mem as crate::b::Store>::get"
        ]
    );
}

#[test]
fn defs_resolves_self_paths() {
    let repo = Repo::new(&[
        (
            "src/a.rs",
            "pub struct A;\nimpl A {\n    pub fn new() -> Self { A }\n    fn make() -> Self { Self::new() }\n}\n",
        ),
        (
            "src/b.rs",
            "pub struct B;\nimpl B {\n    pub fn new() -> Self { B }\n}\npub fn new() {}\n",
        ),
    ]);
    // Without a from file, `Self::new` is any associated `new`, not a free function.
    assert_eq!(
        repo.defs_text("Self::new", None),
        ["src/a.rs:3 fn A::new", "src/b.rs:3 fn B::new"]
    );
    // From b.rs, `Self` is a type that b.rs implements.
    assert_eq!(
        repo.defs_text("Self::new", Some("src/b.rs")),
        ["src/b.rs:3 fn B::new", "src/a.rs:3 fn A::new"]
    );
}

#[test]
fn defs_follows_a_renaming_import() {
    let repo = Repo::new(&[
        ("src/a.rs", "pub struct Config;\n"),
        ("src/b.rs", "pub struct Config;\n"),
        (
            "src/main.rs",
            "use crate::b::Config as DiskConfig;\nfn main() { let _ = DiskConfig; }\n",
        ),
    ]);
    let hits = repo.defs("DiskConfig", Some("src/main.rs"));
    assert_eq!(
        hits.iter().map(hit_text).collect::<Vec<_>>(),
        ["src/b.rs:1 struct Config"]
    );
    assert_eq!(hits[0].reason, "use in from file");
}

fn ref_lines(repo: &Repo, ident: &str) -> Vec<String> {
    let mut ix = repo.index();
    query::refs(&mut ix, &repo.tree(), ident)
        .unwrap()
        .iter()
        .flat_map(|h| h.lines.iter().map(move |(l, _)| format!("{}:{l}", h.path)))
        .collect()
}

#[test]
fn refs_of_a_qualified_name_keep_only_matching_paths() {
    let repo = Repo::new(&[
        (
            "src/a.rs",
            "pub struct Stage;\nimpl Stage {\n    pub fn new() -> Self { Stage }\n    \
             fn again() -> Self { Self::new() }\n}\n",
        ),
        (
            "src/b.rs",
            "pub struct Other;\nimpl Other {\n    pub fn new() -> Self { Self::new() }\n}\n\
             fn f() {\n    let a = crate::a::Stage::new();\n    let b = Other::new();\n    \
             let v = Vec::<u8>::new();\n    let s = <Stage as Default>::default();\n    \
             a.new();\n    new();\n}\nfn new() {}\n",
        ),
    ]);
    // Unqualified: every `new` token.
    assert_eq!(ref_lines(&repo, "new").len(), 9);
    // `Stage::new`: its definition, `Self::new` inside `impl Stage`, `Stage::new` paths and
    // method calls, which cannot be resolved. Not `Other::new`, `Vec::<u8>::new`, `Self::new`
    // inside `impl Other`, the free function or a bare call.
    assert_eq!(
        ref_lines(&repo, "Stage::new"),
        ["src/a.rs:3", "src/a.rs:4", "src/b.rs:6", "src/b.rs:10"]
    );
}

#[test]
fn refs_of_a_qualified_field_or_variant_keep_bare_uses() {
    let repo = Repo::new(&[(
        "src/lib.rs",
        "pub struct Ping { pub from: u8 }\n\
         fn f(p: Ping) -> u8 {\n    let q = Ping { from: 1 };\n    p.from + q.from\n}\n\
         fn from() {}\nfn g() { Other::from(); }\n",
    )]);
    assert_eq!(
        ref_lines(&repo, "Ping::from"),
        ["src/lib.rs:1", "src/lib.rs:3", "src/lib.rs:4"]
    );
}

#[test]
fn refs_of_a_qualified_trait_item_keep_generic_paths() {
    let repo = Repo::new(&[(
        "src/lib.rs",
        "pub trait Make {\n    fn make() -> Self;\n}\n\
         fn build<T: Make>() -> T {\n    T::make()\n}\n\
         fn other() { Factory::make(); }\n",
    )]);
    // `T::make` may be `Make::make`; a path cannot tell a type parameter from a type.
    assert_eq!(
        ref_lines(&repo, "Make::make"),
        ["src/lib.rs:2", "src/lib.rs:5", "src/lib.rs:7"]
    );
}

#[test]
fn defs_resolves_a_use_path_that_starts_with_a_local_module() {
    // Since edition 2018, `use net::Config` in a file that declares `mod net` is that module,
    // not a crate named `net`.
    let repo = Repo::new(&[
        ("crates/net/src/lib.rs", "pub struct Config;\n"),
        (
            "src/lib.rs",
            "mod net;\nmod app {\n    mod net {}\n}\nuse net::Config;\n",
        ),
        ("src/net.rs", "pub struct Config;\n"),
    ]);
    let hits = repo.defs("Config", Some("src/lib.rs"));
    assert_eq!(hit_text(&hits[0]), "src/net.rs:1 struct Config");
    assert_eq!(hits[0].reason, "use in from file");
}

#[test]
fn defs_finds_trait_impl_items_by_the_trait_path() {
    let repo = Repo::new(&[(
        "src/lib.rs",
        "pub struct Wrap;\nimpl Default for Wrap {\n    fn default() -> Self { Wrap }\n}\n",
    )]);
    assert_eq!(
        repo.defs_text("Default::default", None),
        ["src/lib.rs:3 fn <Wrap as Default>::default"]
    );
    assert_eq!(
        repo.defs_text("Wrap::default", None),
        ["src/lib.rs:3 fn <Wrap as Default>::default"]
    );
}

#[test]
fn refs_of_a_module_qualified_name_keep_bare_uses() {
    let repo = Repo::new(&[
        ("src/lib.rs", "pub mod net;\n"),
        ("src/net.rs", "pub fn connect() {}\n"),
        (
            "src/main.rs",
            "use crate::net::connect;\nfn main() {\n    connect();\n    crate::net::connect();\n}\n",
        ),
    ]);
    let all = [
        "src/main.rs:1",
        "src/main.rs:3",
        "src/main.rs:4",
        "src/net.rs:1",
    ];
    assert_eq!(ref_lines(&repo, "net::connect"), all);
    assert_eq!(ref_lines(&repo, "crate::net::connect"), all);
    assert_eq!(ref_lines(&repo, "crate::connect"), all);
}

#[test]
fn defs_accepts_the_qualified_names_it_prints() {
    let repo = Repo::new(&[(
        "src/lib.rs",
        "pub struct Wrap<T>(T);\nimpl<T: Clone> Wrap<T> {\n    pub fn get(&self) -> T { self.0.clone() }\n}\n\
         impl<T> Default for Wrap<Vec<T>> {\n    fn default() -> Self { Wrap(Vec::new()) }\n}\n",
    )]);
    for hit in repo
        .defs("get", None)
        .into_iter()
        .chain(repo.defs("default", None))
    {
        let name = hit.item.qualified_name();
        assert_eq!(repo.defs_text(&name, None), [hit_text(&hit)], "{name}");
    }
}

#[test]
fn summaries_stay_complete_across_incremental_derivation() {
    let repo = workspace();
    let first = repo.tree();
    repo.index();
    // Change one crate; the others are reused from the store.
    fs::write(
        repo.dir.path().join("crates/a/src/x.rs"),
        "pub struct aX;\npub fn fresh() {}\n",
    )
    .unwrap();
    repo.git(&["commit", "-q", "-am", "edit"]);
    let second = repo.tree();
    assert_ne!(first, second);
    let mut ix = repo.index();
    for (tree, fresh) in [(&second, 1), (&first, 0)] {
        assert_eq!(
            query::defs(&mut ix, tree, "fresh", None).unwrap().len(),
            fresh
        );
        assert_eq!(query::defs(&mut ix, tree, "Rare", None).unwrap().len(), 1);
        assert_eq!(query::refs(&mut ix, tree, "Rare").unwrap().len(), 2);
    }

    // Without name records, a new node rebuilds them from its children.
    fs::remove_dir_all(
        fs::read_dir(repo.store.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("names"),
    )
    .unwrap();
    fs::write(
        repo.dir.path().join("crates/b/src/y.rs"),
        "pub fn later() {}\n",
    )
    .unwrap();
    repo.git(&["commit", "-q", "-am", "edit"]);
    let third = repo.tree();
    let mut ix = repo.index();
    for name in ["later", "fresh", "Rare", "depth", "e_root"] {
        assert_eq!(
            query::defs(&mut ix, &third, name, None).unwrap().len(),
            1,
            "{name}"
        );
    }
}

#[test]
fn refs_of_a_self_path_keep_self_paths() {
    let repo = Repo::new(&[(
        "src/lib.rs",
        "pub struct A;\nimpl A {\n    pub fn new() -> Self { A }\n    fn b() -> Self { Self::new() }\n}\nfn new() {}\n",
    )]);
    assert_eq!(
        ref_lines(&repo, "Self::new"),
        ["src/lib.rs:3", "src/lib.rs:4"]
    );
}

#[test]
fn refs_of_an_inline_module_item_keep_bare_uses() {
    // An item of an inline module is imported and used bare, like one of a file module.
    let repo = Repo::new(&[(
        "src/lib.rs",
        "mod net {\n    pub fn connect() {}\n}\nuse net::connect;\nfn main() {\n    connect();\n    net::connect();\n}\n",
    )]);
    assert_eq!(
        ref_lines(&repo, "net::connect"),
        [
            "src/lib.rs:2",
            "src/lib.rs:4",
            "src/lib.rs:6",
            "src/lib.rs:7"
        ]
    );
}

#[test]
fn refs_of_a_body_item_keep_bare_uses() {
    // An item inside a function body can only be used bare. The use is more than two lines
    // below the definition, so the definition-site rule does not keep it.
    let repo = Repo::new(&[(
        "src/lib.rs",
        "fn outer() {\n    fn helper() {}\n    let _ = 1;\n    let _ = 2;\n    helper();\n}\n",
    )]);
    assert_eq!(
        ref_lines(&repo, "outer::helper"),
        ["src/lib.rs:2", "src/lib.rs:5"]
    );
}

#[test]
fn defs_of_a_self_path_skip_items_of_inline_modules() {
    // `Self::new` names an associated item. A `fn new` of `mod inner` is not one, though its
    // container looks like a type's.
    let repo = Repo::new(&[(
        "src/lib.rs",
        "pub struct A;\nimpl A {\n    pub fn new() -> Self { A }\n}\nmod inner {\n    pub fn new() {}\n}\nfn outer() {\n    fn new() {}\n}\n",
    )]);
    assert_eq!(
        repo.defs_text("Self::new", None),
        ["src/lib.rs:3 fn A::new"]
    );
}

/// A qualified `refs` reads the segment before each `::name`. A turbofish with no segment
/// before it, `::<T>::name`, at the very start of a file made the walk back read the token
/// before the first one: an index underflow and a panic.
#[test]
fn refs_of_a_qualified_name_survive_a_turbofish_at_the_start_of_a_file() {
    let repo = Repo::new(&[
        ("src/odd.rs", "::<T>::target\n"),
        (
            "src/lib.rs",
            "pub fn target() {}\nfn f() { A::target(); }\n",
        ),
    ]);
    // The crate root's `fn target` is not `A::target`, and `::<T>::target` names no `A`.
    assert_eq!(ref_lines(&repo, "A::target"), ["src/lib.rs:2"]);
}

/// For `refs Type::name`, a use after `>::` takes its segment from before the `<` that the
/// `>` closes. Each use walked back to that `<`, and a `>` that closes nothing, as in broken
/// code or `a > ::t`, sent the walk to the start of the file. A file of 100000 `a>::t;` took
/// 15 s in a release build, and the time grew with the square of the file.
#[test]
fn uses_after_a_closing_angle_are_read_in_linear_time() {
    let n = 50_000;
    let text = format!("fn f() {{ {}}}\n", "a>::t; ".repeat(n));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let uses = nanoanalyzer::outline::ident_uses(text.as_bytes(), "t");
        tx.send(uses).unwrap();
    });
    let uses = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("ident_uses took over 20 s");
    assert_eq!(uses.len(), n);
    // No `<` before any of them: no segment.
    assert!(
        uses.iter()
            .all(|(_, _, how)| *how == nanoanalyzer::outline::IdentUse::Path(String::new()))
    );
}
